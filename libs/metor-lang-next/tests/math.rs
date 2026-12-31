//! Arithmetic on arrays, the matrix functions, and `Quat`, against nox.

mod common;

use common::{Host, Program, compile, errors, is_marked_right};
#[cfg(feature = "verify")]
use common::{library, provide};
use metor_lang_next::Compiler;
use nox::{Matrix, Quaternion, Vector};
use wasmi::Val;

/// Runs functions on arrays of `f64`, in WASM and in the interpreter.
struct Math {
    host: Host,
    #[cfg_attr(not(feature = "verify"), expect(dead_code, reason = "nothing runs it"))]
    compiler: Compiler,
}

fn bytes(values: &[f64]) -> Vec<u8> {
    values.iter().flat_map(|x| x.to_le_bytes()).collect()
}

impl Math {
    fn new(source: &str) -> Math {
        let source = source.replace("\ndef ", "\n@export\ndef ");
        let mut compiler = Compiler::default();
        compiler.set_file("test", &*source);
        let host = compile(&source);
        Math { host, compiler }
    }

    /// The bytes of the result, of which there are `size`.
    fn bytes(&mut self, name: &str, args: &[&[f64]], size: usize) -> Vec<u8> {
        let out = self.host.put(&vec![0; size]);
        let mut all = vec![Val::I32(out as i32)];
        for arg in args {
            all.push(Val::I32(self.host.put(&bytes(arg)) as i32));
        }
        self.host.call(name, &all).expect("no trap");
        let result = self.host.read(out, size);
        #[cfg(feature = "verify")]
        {
            use metor_lang_next::verify::{Arg, call_provided};
            let args: Vec<_> = args.iter().map(|arg| Arg::Value(bytes(arg))).collect();
            let provide = &|name: &str, args: &mut [Arg]| provide(library, name, args);
            let again = call_provided(&self.compiler, name, &args, 1_000_000, provide);
            let again = again.expect("no trap");
            for (ours, again) in result.iter().zip(again.value) {
                assert!(again.is_none_or(|again| again == *ours), "{name}");
            }
        }
        result
    }

    /// The `len` numbers that this returns.
    fn call(&mut self, name: &str, args: &[&[f64]], len: usize) -> Vec<f64> {
        floats(&self.bytes(name, args, len * 8))
    }

    /// The same for a result that can be `None`.
    fn maybe(&mut self, name: &str, args: &[&[f64]], len: usize) -> Option<Vec<f64>> {
        let result = self.bytes(name, args, len * 8 + 8);
        (result[len * 8] == 1).then(|| floats(&result[..len * 8]))
    }
}

fn floats(bytes: &[u8]) -> Vec<f64> {
    let (all, _) = bytes.as_chunks();
    all.iter().map(|x| f64::from_le_bytes(*x)).collect()
}

#[track_caller]
fn assert_near(ours: &[f64], nox: &[f64]) {
    let largest = nox.iter().fold(1.0, |max: f64, x| max.max(x.abs()));
    let mut both = ours.iter().zip(nox);
    let is_near = both.all(|(a, b)| (a - b).abs() <= 1e-11 * largest);
    assert!(is_near && ours.len() == nox.len(), "{ours:?} and {nox:?}");
}

type Mat<const R: usize, const C: usize> = [[f64; C]; R];

/// Numbers from -1 to 1.
struct Random(u64);

impl Random {
    fn matrix<const R: usize, const C: usize>(&mut self) -> Mat<R, C> {
        std::array::from_fn(|_| std::array::from_fn(|_| self.next()))
    }

    fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1_u64 << 53) as f64 * 2.0 - 1.0
    }
}

const SOURCE: &str = "
type Wide = Array[f64, Literal[3], Literal[6]]
type Mat4 = Array[f64, Literal[4], Literal[4]]
type Vec6 = Array[f64, Literal[6]]

def mul(m: Wide, n: Mat6) -> Wide:
    return m @ n

def apply(m: Wide, v: Vec6) -> Vec3:
    return m @ v

def flip(m: Wide) -> Array[f64, Literal[6], Literal[3]]:
    return transpose(m)

def inverse_3(m: Mat3) -> Mat3 | None:
    return inverse(m)

def inverse_6(m: Mat6) -> Mat6 | None:
    return inverse(m)

def factor(m: Mat4) -> Mat4 | None:
    return cholesky(m)

def scale(m: Mat6, v: Vec3) -> Mat6:
    return -m / v[0] - 2.0 * m * v[1]

def by_parts(m: Wide, n: Wide) -> Wide:
    return (m + n) * (m - n) / (2.0 - m) + 1.0 / (3.0 + n)

def spread(v: Vec3) -> Mat3:
    return outer(v, v) + diag(v) + skew(v) + eye()

def turn(v: Vec3, w: Vec3) -> Array[f64, Literal[2]]:
    return [cross(v, w) @ v + dot(v, w), norm(v - w)]

def kalman(p: Mat6, h: Array[f64, Literal[2], Literal[6]], r: Array[f64, Literal[2], Literal[2]]) -> Mat6 | None:
    s = inverse(h @ p @ transpose(h) + r)
    if s is None:
        return None
    k = p @ (transpose(h) @ s)
    a: Mat6 = eye() - k @ h
    new = a @ p @ transpose(a) + k @ r @ transpose(k)
    return (new + transpose(new)) * 0.5
";

fn mul<const M: usize, const K: usize, const N: usize>(a: &Mat<M, K>, b: &Mat<K, N>) -> Mat<M, N> {
    Matrix::from(*a).dot(&Matrix::from(*b)).into_buf()
}

fn flip<const R: usize, const C: usize>(m: &Mat<R, C>) -> Mat<C, R> {
    std::array::from_fn(|i| std::array::from_fn(|j| m[j][i]))
}

fn inverse<const N: usize>(m: &Mat<N, N>) -> Mat<N, N> {
    let inverse = Matrix::<f64, N, N>::from(*m).try_inverse();
    inverse.expect("there is one").into_buf()
}

#[test]
fn matrices_match_nox() {
    let mut math = Math::new(SOURCE);
    let random = &mut Random(42);
    for _ in 0..12 {
        let (m, n) = (random.matrix::<3, 6>(), random.matrix::<6, 6>());
        let v = random.matrix::<6, 1>();
        let args = [m.as_flattened(), n.as_flattened()];
        assert_near(&math.call("mul", &args, 18), mul(&m, &n).as_flattened());
        let args = [m.as_flattened(), v.as_flattened()];
        assert_near(&math.call("apply", &args, 3), mul(&m, &v).as_flattened());
        let ours = math.call("flip", &[m.as_flattened()], 18);
        assert_eq!(ours, flip(&m).as_flattened());

        let small = random.matrix::<3, 3>();
        let ours = math.maybe("inverse_3", &[small.as_flattened()], 9);
        assert_near(&ours.expect("there is one"), inverse(&small).as_flattened());
        let ours = math.maybe("inverse_6", &[n.as_flattened()], 36);
        assert_near(&ours.expect("there is one"), inverse(&n).as_flattened());

        let half = random.matrix::<4, 4>();
        let square = mul(&half, &flip(&half));
        let ours = math.maybe("factor", &[square.as_flattened()], 16);
        let nox = Matrix::<f64, 4, 4>::from(square).try_cholesky();
        let nox = nox.expect("it is positive").into_buf();
        assert_near(&ours.expect("it is positive"), nox.as_flattened());
    }
}

#[test]
fn arithmetic_is_for_each_element() {
    let mut math = Math::new(SOURCE);
    let random = &mut Random(7);
    for _ in 0..12 {
        let [[x, y, z]] = random.matrix::<1, 3>();
        let v = [x, y, z];
        let (m, n) = (random.matrix::<6, 6>(), random.matrix::<3, 6>());
        let ours = math.call("scale", &[m.as_flattened(), &v], 36);
        let want = m.map(|row| row.map(|e| -e / x - 2.0 * e * y));
        assert_eq!(ours, want.as_flattened());

        let o = random.matrix::<3, 6>();
        let ours = math.call("by_parts", &[n.as_flattened(), o.as_flattened()], 18);
        let both = n.as_flattened().iter().zip(o.as_flattened());
        let want = both.map(|(a, b)| (a + b) * (a - b) / (2.0 - a) + 1.0 / (3.0 + b));
        assert_eq!(ours, want.collect::<Vec<_>>());

        type M3 = Matrix<f64, 3, 3>;
        let nox = Vector::<f64, 3>::from(v);
        let want = nox.outer(&nox) + M3::from_diag(nox) + nox.skew() + M3::eye();
        assert_near(
            &math.call("spread", &[&v], 9),
            want.into_buf().as_flattened(),
        );

        let [w] = random.matrix::<1, 3>();
        let ours = math.call("turn", &[&v, &w], 2);
        let dot = x * w[0] + y * w[1] + z * w[2];
        let far = [x - w[0], y - w[1], z - w[2]].map(|d| d * d);
        // A cross product is at a right angle to both.
        assert_near(&ours, &[dot, far.iter().sum::<f64>().sqrt()]);
    }
}

#[test]
fn a_covariance_update_matches_nox() {
    let mut math = Math::new(SOURCE);
    let random = &mut Random(0x9E37_79B9_7F4A_7C15);
    for _ in 0..6 {
        let half = random.matrix::<6, 6>();
        let p = mul(&half, &flip(&half));
        let h = random.matrix::<2, 6>();
        let r = [[0.1, 0.0], [0.0, 0.2]];
        let args = [p.as_flattened(), h.as_flattened(), r.as_flattened()];
        let ours = math.maybe("kalman", &args, 36).expect("there is one");

        type M<const R: usize, const C: usize> = Matrix<f64, R, C>;
        let s = M::from(mul(&mul(&h, &p), &flip(&h))) + M::from(r);
        let k = mul(&p, &mul(&flip(&h), &inverse(&s.into_buf())));
        let a = (M::<6, 6>::eye() - M::from(mul(&k, &h))).into_buf();
        let new = M::from(mul(&mul(&a, &p), &flip(&a))) + M::from(mul(&mul(&k, &r), &flip(&k)));
        let new = new.into_buf();
        let nox = (M::from(new) + M::from(flip(&new))) * 0.5;
        assert_near(&ours, nox.into_buf().as_flattened());
    }
}

#[test]
fn a_matrix_without_an_answer_gives_none() {
    let mut math = Math::new(SOURCE);
    for bad in [[0.0; 9], [1.0; 9], [f64::NAN; 9], [f64::INFINITY; 9]] {
        assert_eq!(math.maybe("inverse_3", &[&bad], 9), None, "{bad:?}");
    }
    // Its inverse is too large.
    let tiny = [1e-310, 0.0, 0.0, 0.0, 1e-310, 0.0, 0.0, 0.0, 1e-310];
    assert_eq!(math.maybe("inverse_3", &[&tiny], 9), None);
    // The first pivot is 0, so this needs another row.
    let turned = [0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 1.0, 0.0, 0.0];
    let ours = math.maybe("inverse_3", &[&turned], 9);
    assert_eq!(
        ours.as_deref(),
        Some(&[0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0][..])
    );
    // nox refuses a pivot that rounding could have made.
    for (least, there) in [(1e-12, true), (1e-17, false)] {
        let mut m = [[0.0; 6]; 6];
        for (i, row) in m.iter_mut().enumerate() {
            row[i] = if i == 5 { least } else { 1.0 };
        }
        assert_eq!(Matrix::<f64, 6, 6>::from(m).try_inverse().is_ok(), there);
        let ours = math.maybe("inverse_6", &[m.as_flattened()], 36);
        assert_eq!(ours.is_some(), there);
    }
    let mut m = [0.0; 16];
    for (last, there) in [
        (1.0, true),
        (-1.0, false),
        (0.0, false),
        (f64::NAN, false),
        (f64::INFINITY, false),
    ] {
        for i in 0..4 {
            m[i * 5] = if i == 3 { last } else { 4.0 };
        }
        assert_eq!(math.maybe("factor", &[&m], 16).is_some(), there, "{last}");
    }
}

const QUAT: &str = "
type Q = Quat[f64]

def compose(a: Q, b: Q) -> Q:
    return a * b

def rotate(q: Q, v: Vec3) -> Vec3:
    return q * v

def inverted(q: Q) -> Q:
    return q.inverse()

def conjugated(q: Q) -> Q:
    return q.conjugate()

def unit(q: Q) -> Q:
    return q.normalize()

def matrix(q: Q) -> Mat3:
    return q.to_rot_mat()

def back(q: Q) -> Q:
    return Quat.from_rot_mat(q.to_rot_mat())

def same(q: Q) -> Q:
    return q.inverse() * (Quat.identity() * q) * q

def about(axis: Vec3, angle: Array[f64, Literal[1]]) -> Q:
    return Quat.from_axis_angle(axis, angle[0])

def axis(q: Q) -> Array[f64, Literal[4]]:
    v, angle = q.to_axis_angle()
    return [v[0], v[1], v[2], angle]

def from_euler(angles: Vec3) -> Q:
    return Quat.from_euler(angles)

def to_euler(q: Q) -> Vec3:
    return q.to_euler()
";

#[test]
fn quaternions_match_nox() {
    let mut math = Math::new(QUAT);
    let random = &mut Random(3);
    for _ in 0..12 {
        let [a, b] = random.matrix::<2, 4>();
        let [v] = random.matrix::<1, 3>();
        let [p, q] = [a, b].map(|[x, y, z, w]| Quaternion::new(w, x, y, z));
        assert_near(&math.call("compose", &[&a, &b], 4), &(p * q).parts());
        let nox = p * Vector::<f64, 3>::from(v);
        assert_near(&math.call("rotate", &[&a, &v], 3), &nox.parts());
        assert_near(&math.call("inverted", &[&a], 4), &p.inverse().parts());
        assert_near(&math.call("conjugated", &[&a], 4), &p.conjugate().parts());
        let unit = p.normalize();
        assert_near(&math.call("unit", &[&a], 4), &unit.parts());
        assert_near(&math.call("same", &[&a], 4), &a);

        let m = math.call("matrix", &[&a], 9);
        let rows: Mat<3, 3> = std::array::from_fn(|i| std::array::from_fn(|j| m[i * 3 + j]));
        assert_near(mul(&rows, &v.map(|x| [x])).as_flattened(), &nox.parts());
        let nox = Quaternion::from_rot_mat(Matrix::<f64, 3, 3>::from(rows));
        assert_near(&math.call("back", &[&a], 4), &nox.parts());

        // From -3 to 3, and the angle of an axis is positive.
        let angle = a[0] * 3.0;
        let nox = Quaternion::from_axis_angle(Vector::<f64, 3>::from(v), angle);
        let ours = math.call("about", &[&v, &[angle]], 4);
        assert_near(&ours, &nox.parts());
        let size = v.iter().map(|x| x * x).sum::<f64>().sqrt() * angle.signum();
        let [x, y, z] = v.map(|x| x / size);
        let turned = math.call("axis", &[&ours], 4);
        assert_near(&turned, &[x, y, z, angle.abs()]);
        let negative: Vec<_> = ours.iter().map(|x| -x).collect();
        assert_near(&math.call("axis", &[&negative], 4), &turned);
        let angles = [v[0] * 3.0, v[1] * 1.5, v[2] * 3.0];
        let nox = Quaternion::from_euler(Vector::<f64, 3>::from(angles));
        let ours = math.call("from_euler", &[&angles], 4);
        assert_near(&ours, &nox.parts());
        assert_near(&math.call("to_euler", &[&ours], 3), &angles);
    }
    assert_eq!(
        math.call("axis", &[&[0.0, 0.0, 0.0, 1.0]], 4),
        [1.0, 0.0, 0.0, 0.0]
    );
    // Rounding makes the sine of the pitch more than 1.
    let steep = [0.0, 0.5_f64.sqrt() + 1e-16, 0.0, 0.5_f64.sqrt()];
    assert!(math.call("to_euler", &[&steep], 3)[1] > 1.57);
}

/// A function for an `f64`, and the same for an `f32`.
type OfOne = (&'static str, fn(f64) -> f64, fn(f32) -> f32);
type OfTwo = (&'static str, fn(f64, f64) -> f64, fn(f32, f32) -> f32);

/// `libm` gives the same bits everywhere.
#[test]
fn math_is_that_of_libm() {
    let one: [OfOne; 13] = [
        ("sin", libm::sin, libm::sinf),
        ("cos", libm::cos, libm::cosf),
        ("tan", libm::tan, libm::tanf),
        ("asin", libm::asin, libm::asinf),
        ("acos", libm::acos, libm::acosf),
        ("atan", libm::atan, libm::atanf),
        ("exp", libm::exp, libm::expf),
        ("log", libm::log, libm::logf),
        ("log2", libm::log2, libm::log2f),
        ("log10", libm::log10, libm::log10f),
        ("floor", libm::floor, libm::floorf),
        ("ceil", libm::ceil, libm::ceilf),
        ("trunc", libm::trunc, libm::truncf),
    ];
    let two: [OfTwo; 4] = [
        ("atan2", libm::atan2, libm::atan2f),
        ("pow", libm::pow, libm::powf),
        ("hypot", libm::hypot, libm::hypotf),
        ("copysign", libm::copysign, libm::copysignf),
    ];
    let names: Vec<_> = one.iter().map(|x| x.0).chain(two.map(|x| x.0)).collect();
    let mut source = format!("from math import {}\n", names.join(", "));
    for (name, args) in names.iter().zip([1; 13].into_iter().chain([2; 4])) {
        let args = ["v[0]", "v[1]"][..args].join(", ");
        for ty in ["f64", "f32"] {
            source += &format!(
                "\ndef {name}_{ty}(v: Array[f64, Literal[2]]) -> Array[f64, Literal[1]]:\n    \
                 return [f64({name}({}))]\n",
                args.replace("v[", &format!("{ty}(v[")).replace(']', "])")
            );
        }
    }
    let mut math = Math::new(&source);
    let bits = |x: f64| common::canonical("f64", x.to_bits());
    for [x, y] in [[0.3, 0.7], [2.5, -1.25], [-0.75, 3.0], [f64::INFINITY, 1.0]] {
        for (name, wide, narrow) in one {
            let ours = math.call(&format!("{name}_f64"), &[&[x, y]], 1);
            assert_eq!(bits(ours[0]), bits(wide(x)), "{name}({x})");
            let ours = math.call(&format!("{name}_f32"), &[&[x, y]], 1);
            assert_eq!(bits(ours[0]), bits(narrow(x as f32).into()), "{name}({x})");
        }
        for (name, wide, narrow) in two {
            let ours = math.call(&format!("{name}_f64"), &[&[x, y]], 1);
            assert_eq!(bits(ours[0]), bits(wide(x, y)), "{name}({x}, {y})");
            let ours = math.call(&format!("{name}_f32"), &[&[x, y]], 1);
            let want = narrow(x as f32, y as f32);
            assert_eq!(bits(ours[0]), bits(want.into()), "{name}({x}, {y})");
        }
    }
}

#[test]
fn every_kind_of_number_works() {
    let mut program = Program::new(
        "
from math import degrees, e, isfinite, isinf, isnan, log, pi, radians, sqrt, tau

def wraps() -> bool:
    a: Array[i8, Literal[2]] = [100, -100]
    b: Array[u8, Literal[2]] = [200, 100]
    return a + a == [-56, 56] and a @ a == 32 and b + 100 == [44, 200] and 1 - b == [57, 157]

def literals() -> bool:
    # The other side says what a literal is, and else it is an `i64` or an `f64`.
    v: Array[f32, Literal[2]] = [1, 2]
    whole = [1, 2] + 1
    return v * 2 == [2, 4] and 2 * v == [2, 4] and [1, 1] - v == [0, -1] and whole == [2, 3]

def singles() -> bool:
    m: Array[f32, Literal[2], Literal[2]] = [[2, 1], [0, 4]]
    i = inverse(m)
    if i is None:
        return False
    x: f32 = 2
    q: Quat[f32] = Quat(x=0, y=0, z=x, w=0)
    v: Array[f32, Literal[3]] = [1, 2, 3]
    return i @ m == eye() and q * v == [-1, -2, 3] and norm([3 * x, 8.0]) == 10

def product[T: (i8, i16, i32, i64, u8, u16, u32, u64, f32, f64)](one: T) -> bool:
    m = [[one, one + one], [one + one + one, one]]
    n = [[one + one, one, one], [one, one, one + one]]
    row = [one * 4, one * 3, one * 5]
    return m @ n == [row, [one * 7, one * 4, one * 5]] and n @ row == [one * 16, one * 17]

def products() -> bool:
    small = product(i8(1)) and product(i16(1)) and product(u8(1)) and product(u16(1))
    large = product(i32(1)) and product(i64(1)) and product(u32(1)) and product(u64(1))
    b: Array[u8, Literal[1], Literal[1]] = [[100]]
    return small and large and product(f32(1)) and product(1.0) and b @ b == [[16]]

def large() -> bool:
    # Beyond the sizes that need no memory of their own.
    m: Array[f64, Literal[13], Literal[13]] = eye() * 4.0
    m[0, 12] = 1.0
    i, l = inverse(m), cholesky(m)
    if i is None or l is None:
        return False
    return i @ m == eye() and i[0, 12] == -0.0625 and l[12, 12] == 2.0

def kinds() -> bool:
    nan = sqrt(-1.0)
    inf = 1.0 / 0.0
    finite = isfinite(1.0) and not isfinite(nan) and not isfinite(inf) and not isfinite(-inf)
    x: f32 = 180
    turns = degrees(pi) == 180 and radians(x) == f32(pi) and tau == 2 * pi and log(e) == 1
    return finite and isnan(nan) and not isnan(inf) and isinf(-inf) and not isinf(nan) and turns

def roots() -> bool:
    x: f32 = 2
    nan = sqrt(-1.0)
    return sqrt(x) * sqrt(x) != 2 and sqrt(9.0) == 3 and nan != nan

def grows(n: i32) -> i32:
    v = [n, n + 1]
    v += v
    v[0] *= 3
    v -= 1
    return v[0] * 100 + v[1]

def of[T: (f32, i32), N: u32](a: ref[Array[T, N]], k: T) -> T:
    return (a * k + a) @ a

def generic() -> i32:
    v: Array[f32, Literal[2]] = [1, 2]
    w: Array[i32, Literal[3]] = [1, 2, 3]
    return of(w, 2) * 100 + i32(of(v, 0.5))  # ty: ignore[unsupported-operator]
",
    );
    for name in [
        "wraps", "literals", "singles", "products", "large", "kinds", "roots",
    ] {
        assert_eq!(program.int(name, &[]), 1, "{name}");
    }
    assert_eq!(program.int("grows", &[4]), 2309);
    assert_eq!(program.int("generic", &[]), 4207);
}

#[test]
fn what_has_no_meaning_is_refused() {
    let head = "from math import sqrt

class Named:
    n: i32

def eye6() -> Mat6:
    return eye()

def f(
    v: Vec3, m: Mat3, w: Array[f64, Literal[2]], k: i32, b: Array[bool, Literal[3]],
    u: Array[u8, Literal[2]], q: Quat[f64], cube: Array[f64, Literal[2], Literal[2], Literal[2]],
) -> None:
";
    for source in [
        "    v + w  # ERR `+` does not work on `Array[f64, Literal[3]]` and `Array[f64, Literal[2]]`; the other side of `Array[f64, Literal[3]]` can be `Array[f64, Literal[3]]` or `f64`",
        "    v * k  # ERR `*` does not work on `Array[f64, Literal[3]]` and `i32`",
        "    b + b  # ERR `+` does not work on `Array[bool, Literal[3]]`",
        "    -b  # ERR `-` does not work on `Array[bool, Literal[3]]`",
        "    -u  # ERR `-` does not work on `Array[u8, Literal[2]]`",
        "    u / u  # ERR `/` does not work on `Array[u8, Literal[2]]`",
        "    v % v  # ERR `%` does not work on `Array[f64, Literal[3]]`",
        // For a square matrix, these would be the transpose, or either way round.
        "    v @ m  # ERR `@` does not work on",
        "    m + v  # ERR `+` does not work on",
        "    m @ eye6()  # ERR `@` does not work on",
        "    cube + cube  # ERR `+` does not work on",
        "    q + q  # ERR `+` does not work on `Quat[f64]`",
        "    v * q  # ERR `*` does not work on",
        "    q * w  # ERR `*` does not work on",
        "    q[0]  # ERR `Quat[f64]`",
        "    Quat(0.0, y=0.0, z=0.0, w=1.0)  # ERR write `x=`",
        "    sqrt(k)  # ERR `sqrt` works on `f32` or `f64`, not on `i32`",
        "    inverse(outer(v, w))  # ERR expected",
        "    m @ v + 2 * v / [1, 2, 3]",
    ] {
        let source = format!("{source}\n");
        assert!(is_marked_right(head, &source), "{source}");
    }
}

#[test]
fn only_what_could_be_there_is_suggested() {
    let head = "def f(b: Array[bool, Literal[3]], v: Vec3) -> None:\n    ";
    let same = "`Array[bool, Literal[3]]`";
    assert_eq!(
        errors(&format!("{head}b + b\n")),
        [format!("2: `+` does not work on {same}")]
    );
    assert_eq!(
        errors(&format!("{head}v @ 2.0\n")),
        [
            "2: `@` does not work on `Array[f64, Literal[3]]` and `f64`; the other side of `Array[f64, Literal[3]]` can be `Array[f64, Literal[3]]`"
        ]
    );
}

/// One of a project comes first.
#[test]
fn a_module_can_be_named_math() {
    let mut compiler = Compiler::default();
    let source =
        "from math import double\n@export\ndef f(v: Vec3) -> f64:\n    return double(norm(v))\n";
    compiler.set_file("test", source);
    let messages = |compiler: &Compiler| {
        let errors = compiler.check().into_iter();
        errors.map(|error| error.message).collect::<Vec<_>>()
    };
    assert!(messages(&compiler).contains(&"`math` has no `double`".to_string()));
    compiler.set_file("math", "def double(x: f64) -> f64:\n    return x * 2.0\n");
    // The prelude still has the `sqrt` that comes with the compiler.
    assert_eq!(messages(&compiler), [""; 0]);
    compiler.compile().expect("nothing is wrong");
}
