//! Arrays, against nox computing the same thing.

mod common;

use common::{Host, compile, errors, sample};
use metor_lang::manifest::Type;
use nox::{Matrix, Vector};
use wasmi::Val;

type Mat<const R: usize, const C: usize> = [[f64; C]; R];

struct Random(u64);

impl Random {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64 * 2.0 - 1.0
    }

    fn matrix<const R: usize, const C: usize>(&mut self) -> Mat<R, C> {
        std::array::from_fn(|_| std::array::from_fn(|_| self.next()))
    }
}

fn bytes(values: &[f64]) -> Vec<u8> {
    values.iter().flat_map(|x| x.to_le_bytes()).collect()
}

fn floats(bytes: &[u8]) -> Vec<f64> {
    let (words, _) = bytes.as_chunks();
    words.iter().map(|x| f64::from_le_bytes(*x)).collect()
}

/// Calls `name`, whose result is `len` floats and `extra` bytes.
fn call(host: &mut Host, name: &str, args: &[&[f64]], len: usize, extra: usize) -> Vec<u8> {
    let out = host.alloc(len * 8 + extra);
    let mut all = vec![Val::I32(out as i32)];
    for arg in args {
        all.push(Val::I32(host.put(&bytes(arg)) as i32));
    }
    host.call(name, &all).expect("no trap");
    host.read(out, len * 8 + extra)
}

/// Compares bits, so that the sign of a zero counts too. This is for what does
/// not go through faer.
fn assert_same(ours: &[f64], nox: &[f64], what: &str) {
    let bits = |all: &[f64]| all.iter().map(|x| x.to_bits()).collect::<Vec<_>>();
    assert_eq!(bits(ours), bits(nox), "{what}: {ours:?} and {nox:?}");
}

/// Compares to within rounding, which differs because faer picks its
/// instructions for each machine.
fn assert_near(ours: &[f64], nox: &[f64], what: &str) {
    let largest = nox.iter().fold(1.0, |max: f64, x| max.max(x.abs()));
    let near = |(a, b): (&f64, &f64)| (a - b).abs() <= 1e-11 * largest;
    let all = ours.len() == nox.len() && ours.iter().zip(nox).all(near);
    assert!(all, "{what}: {ours:?} and {nox:?}");
}

/// `left · right`, as nox computes it.
fn mul<const M: usize, const K: usize, const N: usize>(a: &Mat<M, K>, b: &Mat<K, N>) -> Mat<M, N> {
    Matrix::from(*a).dot(&Matrix::from(*b)).into_buf()
}

fn transpose<const R: usize, const C: usize>(a: &Mat<R, C>) -> Mat<C, R> {
    std::array::from_fn(|i| std::array::from_fn(|j| a[j][i]))
}

#[test]
fn a_covariance_update_matches_nox() {
    let mut host = compile(&[("kalman", &sample("kalman"))], "kalman");
    host.rounds();
    let random = &mut Random(0x9E37_79B9_7F4A_7C15);
    for _ in 0..50 {
        let half = random.matrix::<6, 6>();
        let p = mul(&half, &transpose(&half));
        let h = random.matrix::<2, 6>();
        let r = [[0.1, 0.0], [0.0, 0.2]];
        let args = [p.as_flattened(), h.as_flattened(), r.as_flattened()];
        let ours = call(&mut host, "update_pair", &args, 36, 8);
        assert_eq!(ours[288], 1);

        type M<const R: usize, const C: usize> = Matrix<f64, R, C>;
        let h_t = transpose(&h);
        let s = M::from(mul(&mul(&h, &p), &h_t)) + M::from(r);
        let s_inv = s.try_inverse().expect("a closed form").into_buf();
        let k = mul(&p, &mul(&h_t, &s_inv));
        let a = (M::<6, 6>::eye() - M::from(mul(&k, &h))).into_buf();
        let p_new =
            M::from(mul(&mul(&a, &p), &transpose(&a))) + M::from(mul(&mul(&k, &r), &transpose(&k)));
        let p_new = ((p_new + p_new.transpose()) * 0.5).into_buf();
        assert_near(&floats(&ours[..288]), p_new.as_flattened(), "p");
    }
}

const KERNELS: &str = "
type Mat4 = Array[f64, Literal[4], Literal[4]]
type Vec6 = Array[f64, Literal[6]]
type Vec20 = Array[f64, Literal[20]]

def mul(m: Array[f64, Literal[3], Literal[6]], n: Mat6) -> Array[f64, Literal[3], Literal[6]]:
    return m @ n
def apply(m: Array[f64, Literal[3], Literal[6]], v: Vec6) -> Vec3:
    return m @ v
def flip(m: Array[f64, Literal[3], Literal[6]]) -> Array[f64, Literal[6], Literal[3]]:
    return transpose(m)
def inv2(m: Array[f64, Literal[2], Literal[2]]) -> Array[f64, Literal[2], Literal[2]] | None:
    return inverse(m)
def inv3(m: Mat3) -> Mat3 | None:
    return inverse(m)
def inv6(m: Mat6) -> Mat6 | None:
    return inverse(m)
def factor(m: Mat4) -> Mat4 | None:
    return cholesky(m)
def scale(m: Mat6, v: Vec3) -> Mat6:
    return -m / v[0] - 2.0 * m * v[1]
def spread(v: Vec3) -> Mat3:
    return outer(v, v) + diag(v) + skew(v) + eye()
def stack(a: Vec3, b: Vec3) -> Array[f64, Literal[2], Literal[3]]:
    return [a, b]
def long_dot(a: Vec20, b: Vec20) -> Array[f64, Literal[2]]:
    r: Array[f64, Literal[2]] = zeros()
    r[0] = dot(a, b)
    r[1] = norm(a)
    return r
";

#[test]
fn each_operation_matches_nox() {
    let mut host = compile(&[("test", KERNELS)], "test");
    host.rounds();
    let host = &mut host;
    let random = &mut Random(42);
    for _ in 0..50 {
        let (m, n, v) = (
            random.matrix::<3, 6>(),
            random.matrix::<6, 6>(),
            random.matrix::<6, 1>(),
        );
        let (m_, n_, v_) = (m.as_flattened(), n.as_flattened(), v.as_flattened());
        let ours = floats(&call(host, "mul", &[m_, n_], 18, 0));
        assert_near(&ours, mul(&m, &n).as_flattened(), "mul");
        let ours = floats(&call(host, "apply", &[m_, v_], 3, 0));
        assert_near(&ours, mul(&m, &v).as_flattened(), "apply");
        let ours = floats(&call(host, "flip", &[m_], 18, 0));
        assert_same(&ours, transpose(&m).as_flattened(), "flip");

        let a = random.matrix::<2, 2>();
        let ours = call(host, "inv2", &[a.as_flattened()], 4, 8);
        let nox = Matrix::<f64, 2, 2>::from(a).try_inverse().expect("a form");
        assert_eq!(ours[32], 1);
        assert_same(&floats(&ours[..32]), nox.into_buf().as_flattened(), "inv2");
        let a = random.matrix::<3, 3>();
        let ours = call(host, "inv3", &[a.as_flattened()], 9, 8);
        let nox = Matrix::<f64, 3, 3>::from(a).try_inverse().expect("a form");
        assert_eq!(ours[72], 1);
        assert_same(&floats(&ours[..72]), nox.into_buf().as_flattened(), "inv3");

        let ours = call(host, "inv6", &[n_], 36, 8);
        let nox = Matrix::<f64, 6, 6>::from(n).try_inverse().expect("regular");
        assert_eq!(ours[288], 1);
        assert_near(&floats(&ours[..288]), nox.into_buf().as_flattened(), "inv6");

        let half = random.matrix::<4, 4>();
        let square = mul(&half, &transpose(&half));
        let ours = call(host, "factor", &[square.as_flattened()], 16, 8);
        let nox = Matrix::<f64, 4, 4>::from(square)
            .try_cholesky()
            .expect("positive");
        assert_eq!(ours[128], 1);
        assert_near(
            &floats(&ours[..128]),
            nox.into_buf().as_flattened(),
            "factor",
        );

        let [[x, y, z]] = random.matrix::<1, 3>();
        let nox = n.map(|row| row.map(|e| -e / x - 2.0 * e * y));
        let ours = floats(&call(host, "scale", &[n_, &[x, y, z]], 36, 0));
        assert_same(&ours, nox.as_flattened(), "scale");
        let v = Vector::<f64, 3>::from([x, y, z]);
        type M3 = Matrix<f64, 3, 3>;
        let nox: M3 = v.outer(&v) + M3::from_diag(v) + v.skew() + M3::eye();
        let ours = floats(&call(host, "spread", &[&[x, y, z]], 9, 0));
        assert_same(&ours, nox.into_buf().as_flattened(), "spread");
        let ours = floats(&call(host, "stack", &[&[x, y, z], &m_[..3]], 6, 0));
        assert_same(&ours, &[&[x, y, z], &m_[..3]].concat(), "stack");

        let (a, b) = (random.matrix::<20, 1>(), random.matrix::<20, 1>());
        let ours = floats(&call(
            host,
            "long_dot",
            &[a.as_flattened(), b.as_flattened()],
            2,
            0,
        ));
        let nox = [
            mul(&transpose(&a), &b)[0][0],
            mul(&transpose(&a), &a)[0][0].sqrt(),
        ];
        assert_near(&ours, &nox, "long_dot");
    }
}

#[test]
fn a_matrix_without_an_answer_is_none() {
    let mut host = compile(&[("test", KERNELS)], "test");
    let singular = [1.0, 2.0, 2.0, 4.0];
    assert_eq!(call(&mut host, "inv2", &[&singular], 4, 8)[32], 0);
    assert_eq!(call(&mut host, "inv3", &[&[0.0; 9]], 9, 8)[72], 0);
    assert_eq!(call(&mut host, "inv6", &[&[1.0; 36]], 36, 8)[288], 0);
    assert_eq!(call(&mut host, "inv6", &[&[f64::NAN; 36]], 36, 8)[288], 0);
    // nox refuses a pivot that rounding could have made.
    for (least, regular) in [(1e-12, true), (1e-17, false)] {
        let mut m = [[0.0; 6]; 6];
        for (i, row) in m.iter_mut().enumerate() {
            row[i] = if i == 5 { least } else { 1.0 };
        }
        let nox = Matrix::<f64, 6, 6>::from(m).try_inverse();
        assert_eq!(nox.is_ok(), regular);
        let ours = call(&mut host, "inv6", &[m.as_flattened()], 36, 8);
        assert_eq!(ours[288], u8::from(regular));
    }
    let mut indefinite = [0.0; 16];
    for i in 0..4 {
        indefinite[i * 5] = 1.0;
    }
    indefinite[15] = -1.0;
    assert_eq!(call(&mut host, "factor", &[&indefinite], 16, 8)[128], 0);
}

#[test]
fn elements_are_read_and_written() {
    let source = "
type Wide = Array[f64, Literal[2], Literal[3]]

class S(State):
    p: Mat6 = eye()

def at(m: Wide, i: usize, j: usize) -> f64:
    return m[i, j]

def bump(n: mut[Wide]) -> usize:
    n[1, 2] = 50.0
    return 0

def count() -> f64:
    m: Wide = zeros()
    for i in range(2):
        for j in range(3):
            m[i, j] = f64(i) * 10.0 + f64(j)
    m[1, 2] += 100.0
    n = m
    n[0, 0] = 5.0
    # The first read is of the matrix before the call.
    return m[0, 0] * 1000.0 + m[1, 2] + at(m, 1, 0) + (m[1, 2] - f64(bump(m)) - m[1, 2])

def small() -> f32:
    m: Array[f32, Literal[2], Literal[2]] = eye() * 3.0
    m[0, 1] = 1.0
    found = inverse(m)
    if found is None:
        return 0.0
    v = found @ m
    return v[0, 0] + v[1, 1] + found[0, 1]

def same(a: Mat3, b: Mat3) -> bool:
    return a == b
";
    let mut host = compile(&[("test", source)], "test");
    // 1000 * 0 + 112 + 10 + (112 - 0 - 50)
    assert_eq!(host.f64("count", &[]), 184.0);
    let small = host.call("small", &[]).expect("no trap");
    let small: f32 = small.and_then(|v| v.f32()).expect("an f32").into();
    assert!((small - (2.0 - 1.0 / 9.0)).abs() < 1e-6, "{small}");
    let m = host.put(&bytes(&[0.0, 1.0, 2.0, 3.0, 4.0, 5.0]));
    for (i, j, want) in [
        (0, 0, Some(0.0)),
        (1, 1, Some(4.0)),
        (2, 0, None),
        // Within the matrix, but not within the row.
        (0, 3, None),
        (-1, 0, None),
    ] {
        let args = [Val::I32(m as i32), Val::I32(i), Val::I32(j)];
        let got = host.call("at", &args).ok().flatten().and_then(|v| v.f64());
        assert_eq!(got.map(f64::from), want, "m[{i}, {j}]");
    }
}

/// `v @ w` is `dot(v, w)` to the bit: written out, as a kernel, at `f32`, at a
/// size known later, and when an operand changes before the sum is used.
#[test]
fn a_product_of_vectors_is_their_dot() {
    let source = "
type Vec20 = Array[f64, Literal[20]]
type Small = Array[f32, Literal[3]]

def short(a: Vec3, b: Vec3) -> Array[f64, Literal[2]]:
    return [a @ b, dot(a, b)]
def long(a: Vec20, b: Vec20) -> Array[f64, Literal[2]]:
    return [a @ b, dot(a, b)]
def single(a: Vec3, b: Vec3) -> Array[f64, Literal[2]]:
    x: Small = [f32(a[0]), f32(a[1]), f32(a[2])]
    y: Small = [f32(b[0]), f32(b[1]), f32(b[2])]
    return [f64(x @ y), f64(dot(x, y))]
def product[N: int](a: Array[f64, N], b: Array[f64, N]) -> f64:
    return a @ b
def sized(a: Vec20, b: Vec20) -> Array[f64, Literal[2]]:
    return [product(a, b), dot(a, b)]
def clear(v: mut[Vec3]) -> f64:
    v[0] = 0.0
    return 0.0
def changed(a: Vec3, b: Vec3) -> Array[f64, Literal[2]]:
    c = copy(a)
    return [c @ b + clear(c), dot(a, b) + 0.0]
def chained(a: Vec3, b: Vec3) -> Array[f64, Literal[2]]:
    m = outer(a, b)
    return [a @ (m @ b), dot(a, m @ b)]
";
    let mut host = compile(&[("test", source)], "test");
    // The backends round differently in faer, but `@` and `dot` use the same one.
    host.rounds();
    let random = &mut Random(0xD1B5_4A32_D192_ED03);
    for _ in 0..20 {
        let (a, b) = (random.matrix::<20, 1>(), random.matrix::<20, 1>());
        for (name, len) in [
            ("short", 3),
            ("single", 3),
            ("changed", 3),
            ("chained", 3),
            ("long", 20),
            ("sized", 20),
        ] {
            let args = [&a.as_flattened()[..len], &b.as_flattened()[..len]];
            let ours = floats(&call(&mut host, name, &args, 2, 0));
            assert_same(&ours[..1], &ours[1..], name);
            if name == "short" {
                let sum: f64 = args[0].iter().zip(args[1]).map(|(a, b)| a * b).sum();
                assert_near(&ours[..1], &[sum], name);
            }
        }
    }
}

/// Each function's result says what type the literals got, since nothing
/// converts by itself.
#[test]
fn literals_have_a_type_when_nothing_gives_them_one() {
    let source = "
from math import sqrt

def product() -> i64:
    return [1, 2, 3] @ [2, 3, 4]
def one_float() -> f64:
    return [1, 2, 3] @ [2.5, 3, 4]
def beside_a_value(k: f32) -> f32:
    return [1, k] @ [2, 3]
def wanted() -> f32:
    return [1, 2] @ [3, 4]
def names() -> i64:
    x = [1, 2, 3]
    n = 1
    n += x @ x
    return n
def rows() -> Array[i64, Literal[2]]:
    m = [[1, 2], [3, 4]]
    return m @ [1, 1]
def matrix_and_list(m: Mat3) -> Vec3:
    return m @ [1, 2.0, 3]
def list_and_matrix(m: Mat3) -> Array[f64, Literal[1], Literal[3]]:
    return [[1, 2, 3]] @ m
def variables(v: Vec3) -> Mat3:
    return [[1, 2, 3], v, -[1, 1, 1]]
def repeated() -> Array[f64, Literal[2], Literal[3]]:
    m = [[0.5] * 3] * 2
    return m
def loop() -> i64:
    n = 0
    for x in [1, 2, 3]:
        n = n * 10 + x
    return n
def both(c: bool) -> f64:
    x = 1 if c else 2.5
    return x
def one_has_a_type(c: bool, k: f32) -> f32:
    x = 1 if c else k
    return x
def small() -> i64:
    x = min(3, 2)
    return x + abs(-4)
def root() -> f64:
    x = sqrt(16)
    return x
def length() -> f32:
    return norm([3.0, 4.0])

def twice[T: (i32, i64, f64)](x: T) -> T:
    return x + x
def larger[T: (i32, i64, f64)](x: T, y: T) -> T:
    return max(x, y)
def result_decides() -> i32:
    return twice(twice(1))
def argument_decides(c: bool, k: i32) -> i32:
    x = larger(1 if c else 2, k)
    y = max(1 if c else 2, k)
    return x + y
def nothing_decides() -> i64:
    x = twice(twice(3))
    return x
";
    let mut host = compile(&[("test", source)], "test");
    let mut run = |name: &str, args: &[Val]| match host.call(name, args).expect("no trap") {
        Some(Val::I32(x)) => f64::from(x),
        Some(Val::I64(x)) => x as f64,
        Some(Val::F32(x)) => f32::from(x).into(),
        Some(Val::F64(x)) => x.into(),
        other => panic!("`{name}` gives {other:?}"),
    };
    assert_eq!(run("product", &[]), 20.0);
    assert_eq!(run("one_float", &[]), 20.5);
    assert_eq!(run("beside_a_value", &[Val::F32(2.0.into())]), 8.0);
    assert_eq!(run("wanted", &[]), 11.0);
    assert_eq!(run("names", &[]), 15.0);
    assert_eq!(run("loop", &[]), 123.0);
    assert_eq!(run("both", &[Val::I32(1)]), 1.0);
    assert_eq!(run("both", &[Val::I32(0)]), 2.5);
    let args = [Val::I32(1), Val::F32(0.5.into())];
    assert_eq!(run("one_has_a_type", &args), 1.0);
    assert_eq!(run("small", &[]), 6.0);
    assert_eq!(run("root", &[]), 4.0);
    assert_eq!(run("length", &[]), 5.0);
    assert_eq!(run("result_decides", &[]), 4.0);
    assert_eq!(run("argument_decides", &[Val::I32(0), Val::I32(1)]), 4.0);
    assert_eq!(run("nothing_decides", &[]), 12.0);

    let m = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0];
    let v = [4.0, 5.0, 6.0];
    host.rounds();
    let ours = floats(&call(&mut host, "matrix_and_list", &[&m], 3, 0));
    assert_near(&ours, &[14.0, 32.0, 50.0], "matrix_and_list");
    let ours = floats(&call(&mut host, "list_and_matrix", &[&m], 3, 0));
    assert_near(&ours, &[30.0, 36.0, 42.0], "list_and_matrix");
    let ours = floats(&call(&mut host, "variables", &[&v], 9, 0));
    assert_same(&ours, &[1., 2., 3., 4., 5., 6., -1., -1., -1.], "variables");
    let ours = floats(&call(&mut host, "repeated", &[], 6, 0));
    assert_same(&ours, &[0.5; 6], "repeated");
    let rows = call(&mut host, "rows", &[], 2, 0);
    let (rows, _) = rows.as_chunks();
    assert_eq!(
        rows.iter()
            .map(|x| i64::from_le_bytes(*x))
            .collect::<Vec<_>>(),
        [3, 7]
    );
}

#[test]
fn bad_untyped_lists_are_refused() {
    for (line, message) in [
        (
            "x = []",
            "a list needs a type here, as in `v: Vec3 = [1.0, 2.0, 3.0]`",
        ),
        (
            "x = [0] * n",
            "a list needs a type here, as in `v: Vec3 = [1.0, 2.0, 3.0]`",
        ),
        ("x = [0] * 100000", "an array holds at most 65536 elements"),
        ("x = [missing, 1]", "nothing is named `missing`"),
        ("x = [1, True]", "expected `bool`, found an integer"),
        (
            "x = [[1, 2], [3]]",
            "a `Array[i64, Literal[2]]` holds 2, and this has 1",
        ),
        (
            "x = [1, 2] @ m",
            "`@` does not work on `Array[f64, Literal[2]]` and `Mat3`",
        ),
        (
            "x = m @ [1, 2]",
            "`@` does not work on `Mat3` and `Array[f64, Literal[2]]`",
        ),
        (
            "x = [1, 2] @ [1, 2, 3]",
            "`@` does not work on `Array[i64, Literal[2]]` and `Array[i64, Literal[3]]`",
        ),
        (
            "x: Vec3 = [1, 2, 3] @ [1, 2, 3]",
            "expected `Vec3`, found `f64`",
        ),
    ] {
        let source = format!("def f(m: Mat3, n: usize) -> None:\n    {line}\n");
        assert_eq!(errors(&source), [format!("2: {message}")], "{line}");
    }
}

/// Integers wrap at the width of their elements, as they do in nox.
#[test]
fn products_of_integers_match_nox() {
    use zerocopy::{Immutable, IntoBytes};

    fn check<T>(name: &str, from: fn(u64) -> T)
    where
        T: nox::DotElem + nox::Primitive + PartialEq + std::fmt::Debug + IntoBytes + Immutable,
    {
        let source = format!(
            "
type Left = Array[{name}, Literal[2], Literal[3]]
type Right = Array[{name}, Literal[3], Literal[4]]
type Short = Array[{name}, Literal[3]]
type Long = Array[{name}, Literal[20]]

def matrices(a: Left, b: Right) -> Array[{name}, Literal[2], Literal[4]]:
    return a @ b
def vector(a: Left, b: Short) -> Array[{name}, Literal[2]]:
    return a @ b
def short(a: Short, b: Short) -> Array[{name}, Literal[2]]:
    return [a @ b, dot(a, b)]
def long(a: Long, b: Long) -> Array[{name}, Literal[2]]:
    return [a @ b, dot(a, b)]
"
        );
        let mut host = compile(&[("test", &source)], "test");
        let random = &mut Random(0xA076_1D64_78BD_642F);
        for _ in 0..10 {
            let mut next = || {
                random.next();
                from(random.0)
            };
            let a: [[T; 3]; 2] = std::array::from_fn(|_| std::array::from_fn(|_| next()));
            let b: [[T; 4]; 3] = std::array::from_fn(|_| std::array::from_fn(|_| next()));
            let v: [T; 3] = std::array::from_fn(|_| next());
            let (x, y): ([T; 20], [T; 20]) = (
                std::array::from_fn(|_| next()),
                std::array::from_fn(|_| next()),
            );
            let mut run = |name: &str, a: &[u8], b: &[u8], want: &[u8]| {
                let out = host.alloc(want.len());
                let (a, b) = (host.put(a), host.put(b));
                let args = [out, a, b].map(|at| Val::I32(at as i32));
                host.call(name, &args).expect("no trap");
                assert_eq!(host.read(out, want.len()), want, "{name}");
            };
            let want = Matrix::from(a).dot(&Matrix::from(b)).into_buf();
            run("matrices", a.as_bytes(), b.as_bytes(), want.as_bytes());
            let want = Matrix::from(a).dot(&Vector::from(v)).into_buf();
            run("vector", a.as_bytes(), v.as_bytes(), want.as_bytes());
            let want = [Vector::from(v).dot(&Vector::from(a[0])); 2];
            run("short", v.as_bytes(), a[0].as_bytes(), want.as_bytes());
            let want = [Vector::from(x).dot(&Vector::from(y)); 2];
            run("long", x.as_bytes(), y.as_bytes(), want.as_bytes());
        }
    }
    check("i8", |x| x as i8);
    check("u8", |x| x as u8);
    check("i16", |x| x as i16);
    check("u16", |x| x as u16);
    check("i32", |x| x as i32);
    check("u32", |x| x as u32);
    check("usize", |x| x as u32);
    check("i64", |x| x as i64);
    check("u64", |x| x);
}

#[test]
fn only_the_kernels_a_program_calls_are_linked() {
    let size = |source: &str| {
        let mut compiler = metor_lang::Compiler::default();
        compiler.set_file("test", common::exported(source));
        compiler.compile("test").expect("no errors").wasm.len()
    };
    let plain = size("def f(a: Mat3) -> Mat3:\n    return a + a\n");
    let product = size("def f(a: Mat3) -> Mat3:\n    return a @ a\n");
    assert!(plain < 700, "{plain}");
    assert!(product < 60_000, "{product}");
}

#[test]
fn bad_matrices_are_refused() {
    let body = |line: &str| {
        errors(&format!(
            "def f(a: Mat3, b: Mat6, v: Vec3, k: f64) -> None:\n    {line}\n"
        ))
    };
    for (line, message) in [
        ("x = a @ b", "`@` does not work on `Mat3` and `Mat6`"),
        ("x = v @ a", "`@` does not work on `Vec3` and `Mat3`"),
        (
            "x = v @ b[0]",
            "`@` does not work on `Vec3` and `Array[f64, Literal[6]]`",
        ),
        ("x: Vec3 = v @ v", "expected `Vec3`, found `f64`"),
        ("x = k @ k", "`@` does not work on `f64` and `f64`"),
        ("x = a * b", "`*` does not work on `Mat3` and `Mat6`"),
        ("x = a // a", "`//` does not work on `Mat3` and `Mat3`"),
        ("x = a + b", "`+` does not work on `Mat3` and `Mat6`"),
        ("x = a[0, 1, 2]", "a `Mat3` takes at most 2 indexes"),
        ("x = v[0, 1]", "a `Vec3` takes at most 1 index"),
        (
            "x = a[0:2, 1]",
            "a range of rows and columns is not supported yet",
        ),
        ("x = a[3]", "index 3 is past the end, which is 3"),
        ("x = a[0, 3]", "index 3 is past the end, which is 3"),
        (
            "a[0, 0] = 1.0",
            "`a` is a read-only borrow; declare it `mut[Mat3]`",
        ),
        (
            "x = eye()",
            "`eye` needs a type here, as in `p: Mat3 = eye()`",
        ),
        (
            "x = eye() * k",
            "`eye` needs a type here, as in `p: Mat3 = eye()`",
        ),
        (
            "x: Vec3 = eye()",
            "`eye` makes a square matrix, not a `Vec3`",
        ),
        ("x = b == b", "`Mat6` values cannot be compared this way"),
        ("x: Mat3 = [v, v, k]", "expected `Vec3`, found `f64`"),
        ("x = dot(a, a)", "`dot` does not work on `Mat3`"),
        ("x = norm(v, v)", "too many arguments"),
        (
            "x: Array[f64, Literal[65536], Literal[65536]] = zeros()",
            "an array holds at most 65536 elements",
        ),
        (
            "x = inverse(a) @ a",
            "`@` does not work on `Mat3 | None` and `Mat3`",
        ),
    ] {
        assert_eq!(body(line), [format!("2: {message}")], "{line}");
    }
}

#[test]
fn a_result_can_replace_its_operand() {
    let source = "
@dataclass
class Pair:
    a: Mat3
    b: Mat3

def own(m: Mat3, v: Vec3) -> Mat3:
    p = m
    p = p @ p
    p = transpose(p)
    p = eye() - p
    p -= p @ m
    w = v
    w = p @ w
    w = cross(w, v) + w
    p = p + diag(w)
    return p

def field(pair: mut[Pair], v: Vec3) -> Mat3:
    pair.a = pair.b
    pair.a = pair.a @ pair.a
    pair.a = transpose(pair.a)
    pair.a = eye() - pair.a
    pair.a -= pair.a @ pair.b
    w = v
    w = pair.a @ w
    w = cross(w, v) + w
    pair.a = pair.a + diag(w)
    return pair.a

def apart(m: Mat3, v: Vec3) -> Mat3:
    square = m @ m
    flipped = transpose(square)
    rest: Mat3 = eye() - flipped
    product = rest @ m
    p = rest - product
    w = p @ v
    turned = cross(w, v)
    moved = turned + w
    return p + diag(moved)
";
    let mut host = compile(&[("test", source)], "test");
    host.rounds();
    let random = &mut Random(7);
    let (m, v) = (random.matrix::<3, 3>(), random.matrix::<1, 3>());
    let (m, v) = (m.as_flattened(), v.as_flattened());
    let apart = floats(&call(&mut host, "apart", &[m, v], 9, 0));
    let own = floats(&call(&mut host, "own", &[m, v], 9, 0));
    assert_same(&own, &apart, "own");
    let pair = [&[0.0; 9], m].concat();
    let field = floats(&call(&mut host, "field", &[&pair, v], 9, 0));
    assert_same(&field, &apart, "field");
}

#[test]
fn singular_2x2_and_3x3_inverses_return_none() {
    let source = "
def inv2_f64() -> bool:
    m: Array[f64, Literal[2], Literal[2]] = zeros()
    m[0, 0] = 1.0
    m[0, 1] = 2.0
    m[1, 0] = 2.0
    m[1, 1] = 4.0
    return inverse(m) is None

def inv2_f32() -> bool:
    m: Array[f32, Literal[2], Literal[2]] = zeros()
    m[0, 0] = f32(1.0)
    m[0, 1] = f32(2.0)
    m[1, 0] = f32(2.0)
    m[1, 1] = f32(4.0)
    return inverse(m) is None

def inv3_f64() -> bool:
    m: Mat3 = [[1.0, 2.0, 3.0], [2.0, 4.0, 6.0], [0.0, 1.0, 0.0]]
    return inverse(m) is None

def inv3_f32() -> bool:
    m: Array[f32, Literal[3], Literal[3]] = zeros()
    m[0, 0] = f32(1.0)
    m[0, 1] = f32(2.0)
    m[1, 0] = f32(2.0)
    m[1, 1] = f32(4.0)
    return inverse(m) is None
";
    let mut host = compile(&[("test", source)], "test");
    for name in ["inv2_f64", "inv2_f32", "inv3_f64", "inv3_f32"] {
        let got = host.call(name, &[]).expect("no trap");
        assert_eq!(
            got.and_then(|v| v.i32()),
            Some(1),
            "{name} should return None"
        );
    }
}

#[test]
fn shapes_stretch_as_nox_does() {
    let source = "
type Two = Array[f64, Literal[2], Literal[1]]
type Wide = Array[f64, Literal[2], Literal[3]]
type Cube = Array[f64, Literal[2], Literal[2], Literal[3]]

def rows(a: Wide, v: Vec3) -> Wide:
    return a * v - v / a
def cols(a: Wide, k: Two) -> Wide:
    return k + a * k
def both(k: Two, v: Vec3) -> Wide:
    return k * v
def scalars(a: Wide) -> Wide:
    return 1.0 / (a + 2.5) - 3.0
def cube(a: Wide, k: Two) -> Cube:
    c: Cube = [a, a * 2.0]
    return c * k + a
def large(a: Mat6, v: Array[f64, Literal[6]]) -> Mat6:
    a2 = a
    a2 *= v
    a2 += 1.0
    return a2 / a
";
    let mut host = compile(&[("test", source)], "test");
    let random = &mut Random(3);
    let (a, v, k) = (
        random.matrix::<2, 3>(),
        random.matrix::<1, 3>(),
        random.matrix::<2, 1>(),
    );
    let (a_, v_, k_) = (a.as_flattened(), v.as_flattened(), k.as_flattened());
    let (na, nk) = (Matrix::<f64, 2, 3>::from(a), Matrix::<f64, 2, 1>::from(k));
    let nv = Vector::<f64, 3>::from(v[0]);
    let ours = floats(&call(&mut host, "rows", &[a_, v_], 6, 0));
    let nox = na * nv - nv / na;
    assert_same(&ours, nox.into_buf().as_flattened(), "rows");
    let ours = floats(&call(&mut host, "cols", &[a_, k_], 6, 0));
    let nox = nk + na * nk;
    assert_same(&ours, nox.into_buf().as_flattened(), "cols");
    let ours = floats(&call(&mut host, "both", &[k_, v_], 6, 0));
    let want: Vec<f64> = k_
        .iter()
        .flat_map(|k| v_.iter().map(move |v| k * v))
        .collect();
    assert_same(&ours, &want, "both");
    let ours = floats(&call(&mut host, "scalars", &[a_], 6, 0));
    let want: Vec<f64> = a_.iter().map(|a| 1.0 / (a + 2.5) - 3.0).collect();
    assert_same(&ours, &want, "scalars");
    let ours = floats(&call(&mut host, "cube", &[a_, k_], 12, 0));
    let want: Vec<f64> = (0..12)
        .map(|i| {
            let a = a_[i % 6];
            let c = if i < 6 { a } else { a * 2.0 };
            c * k_[i % 6 / 3] + a
        })
        .collect();
    assert_same(&ours, &want, "cube");
    let (m, w) = (random.matrix::<6, 6>(), random.matrix::<1, 6>());
    let ours = floats(&call(
        &mut host,
        "large",
        &[m.as_flattened(), w.as_flattened()],
        36,
        0,
    ));
    let want: Vec<f64> = (0..36)
        .map(|i| (m[i / 6][i % 6] * w[0][i % 6] + 1.0) / m[i / 6][i % 6])
        .collect();
    assert_same(&ours, &want, "large");
}

fn number(host: &mut Host, name: &str) -> i64 {
    match host.call(name, &[]).expect("no trap") {
        Some(Val::I32(x)) => x.into(),
        Some(Val::I64(x)) => x,
        other => panic!("`{name}` gives {other:?}"),
    }
}

#[test]
fn arrays_hold_any_number_and_any_element() {
    let source = "
from dataclasses import dataclass

type Grid = Array[i32, Literal[2], Literal[3]]

@derive(Copy)
@dataclass
class Point:
    at: Vec3
    n: i32

@dataclass
class Box:
    xs: FixedList[i32, Literal[2]]

def sum(m: Grid) -> i32:
    n: i32 = 0
    for row in m:
        for x in row:
            n = n * 10 + x
    return n

def grid() -> i32:
    m: Grid = [[1, 2, 3], [4, 5, 6]]
    m[0] = [3, 2, 1]
    m[1, 0] = m[0][1]
    return sum(m * 2 - m)

def wraps() -> u8:
    a: Array[u8, Literal[2]] = [200, 1]
    b = a + 100
    return b[0]

def structs() -> f64:
    a: Array[Point, Literal[2]] = [Point([1.0, 2.0, 3.0], 1), Point(vec3(4.0, 5.0, 6.0), 2)]
    a[1].at[2] += 0.5
    return a[1].at[2] + a[0].at[0]

def boxes() -> i32:
    a: Array[Box, Literal[2]] = [Box([1]), Box([2, 3])]
    b: Array[Box, Literal[2], Literal[2]] = [[Box([]), Box([4])], [Box([5]), Box([6, 7])]]
    return a[1].xs[1] * 10 + b[1, 1].xs[1] + i32(len(b[0][0].xs))

def fill() -> usize:
    big: Array[u8, Literal[64]] = [7] * 64
    m: Mat3 = [[1.0] * 3] * 3
    list: FixedList[Vec3, Literal[4]] = [[1.0, 2.0, 3.0]] * 3
    n: usize = 0
    for b in big:
        n += usize(b)
    return n * 100 + usize(m[2, 2]) * 10 + len(list)

def sized[N: int](v: Array[i32, N]) -> i32:
    w: Array[i32, N] = [2] * len(v)
    w = w * v
    return w[0]

def generic() -> i32:
    return sized(from_two())

def from_two() -> Array[i32, Literal[2]]:
    return [21, 1]

def lists() -> usize:
    xs: FixedList[i32, Literal[4]] = [1, 2]
    xs.append(3)
    ys: FixedList[i32, Literal[4]] = []
    xs = [xs[2], xs[0], 9]
    return len(xs) * 100 + len(ys) * 10 + usize(xs[0])

def view(xs: Slice[Vec3]) -> f64:
    return xs[0][0]

def views() -> f64:
    m: Mat3 = [[1.0, 2.0, 3.0], [4.0, 5.0, 6.0], [7.0, 8.0, 9.0]]
    return view(m[1:]) + f64(len(m)) + f64(m.cols)

def flags() -> bool:
    a: Array[bool, Literal[3]] = [True, False, True]
    b = a
    b[1] = True
    return a != b and b[1]
";
    let mut host = compile(&[("test", source)], "test");
    assert_eq!(number(&mut host, "grid"), 321_256);
    assert_eq!(number(&mut host, "wraps"), 44);
    assert_eq!(host.f64("structs", &[]), 7.5);
    assert_eq!(number(&mut host, "boxes"), 37);
    assert_eq!(number(&mut host, "fill"), 44_813);
    assert_eq!(number(&mut host, "generic"), 42);
    assert_eq!(number(&mut host, "lists"), 303);
    assert_eq!(host.f64("views", &[]), 10.0);
    assert_eq!(number(&mut host, "flags"), 1);
}

#[test]
fn bad_literals_are_refused() {
    for (line, message) in [
        ("x: Vec3 = [1.0, 2.0]", "a `Vec3` holds 3, and this has 2"),
        ("x: Mat3 = [v, v]", "a `Mat3` holds 3, and this has 2"),
        (
            "x: FixedList[u8, Literal[2]] = [1, 2, 3]",
            "a `FixedList[u8, Literal[2]]` holds at most 2, and this has 3",
        ),
        ("x: Vec3 = [0.0] * 4", "a `Vec3` holds 3, and this has 4"),
        (
            "x: Vec3 = [0.0, 1.0] * 2",
            "only a list of one value repeats, as in `[0] * 64`",
        ),
        (
            "x: Vec3 = [0.0] * n",
            "how many a `Vec3` gets must be known when compiling",
        ),
        ("x: f64 = [1.0]", "expected `f64`, found a list"),
        (
            "x: Array[FixedList[u8, Literal[2]], Literal[2]] = [FixedList()] * 2",
            "a `FixedList[u8, Literal[2]]` is not Copy, so it cannot repeat",
        ),
        (
            "x: Array[Array[f64, Literal[2]], Literal[3]] = zeros()",
            "write this as one array, `Array[f64, Literal[3], Literal[2]]`",
        ),
        (
            "x: Array[Vec3, Literal[3]] = zeros()",
            "write this as one array, `Mat3`",
        ),
        ("x: Vec3 = [1.0, True, 2.0]", "expected `f64`, found `bool`"),
        (
            "x = xs / xs",
            "`/` is for floats, and these are arrays of integers",
        ),
        (
            "x = xs + v",
            "`+` does not work on `Array[i32, Literal[2]]` and `Vec3`",
        ),
        (
            "x = xs @ v",
            "`@` does not work on `Array[i32, Literal[2]]` and `Vec3`",
        ),
        (
            "x: Array[bool, Literal[2]] = [True, False]; y = x @ x",
            "`@` does not work on `Array[bool, Literal[2]]` and `Array[bool, Literal[2]]`",
        ),
    ] {
        let source =
            format!("def f(v: Vec3, xs: Array[i32, Literal[2]], n: usize) -> None:\n    {line}\n");
        assert_eq!(errors(&source), [format!("2: {message}")], "{line}");
    }
}

/// What a Rust frame with a nox type or a `FrameArray` has as well.
#[test]
fn arrays_of_numbers_are_one_component() {
    let source = "
from dataclasses import dataclass

@derive(Copy)
@dataclass
class Point:
    x: f64

class Nothing(State):
    n: i32 = 0

class Out(Frame):
    v: Vec3
    m: Matrix[f32, Literal[2], Literal[4]]
    cube: Array[i32, Literal[2], Literal[3], Literal[4]]
    raw: Array[u8, Literal[8]]
    q: Quat
    points: Array[Point, Literal[2], Literal[3]]

@system
def f(state: mut[Nothing], now: Timestamp, *, out: Out) -> Out | None:
    return copy(out)
";
    let host = compile(&[("test", source)], "test");
    let system = host.system("f");
    let fields = &system.inputs[0].frame.fields;
    let tensor = |element: &str, shape: &[u32]| Type::Tensor {
        element: element.into(),
        shape: shape.to_vec(),
    };
    let found = |name: &str| {
        let field = fields.iter().find(|field| field.name == name);
        field.expect("a field").ty.clone()
    };
    assert_eq!(found("v"), tensor("f64", &[3]));
    assert_eq!(found("m"), tensor("f32", &[2, 4]));
    assert_eq!(found("cube"), tensor("i32", &[2, 3, 4]));
    assert_eq!(found("raw"), tensor("u8", &[8]));
    assert_eq!(found("q"), tensor("f64", &[4]));
    let Type::Array { element, len: 2 } = found("points") else {
        panic!("not two rows: {:?}", found("points"));
    };
    assert!(matches!(*element, Type::Array { len: 3, .. }));
}
