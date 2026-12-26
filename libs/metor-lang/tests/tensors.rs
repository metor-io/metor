//! Matrices, against nox computing the same thing.

mod common;

use common::{Host, compile, errors, sample};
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
type Mat4 = Matrix[f64, Literal[4], Literal[4]]
type Vec6 = Tensor[f64, Literal[6]]
type Vec20 = Tensor[f64, Literal[20]]

def mul(m: Matrix[f64, Literal[3], Literal[6]], n: Mat6) -> Matrix[f64, Literal[3], Literal[6]]:
    return m @ n
def apply(m: Matrix[f64, Literal[3], Literal[6]], v: Vec6) -> Vec3:
    return m @ v
def flip(m: Matrix[f64, Literal[3], Literal[6]]) -> Matrix[f64, Literal[6], Literal[3]]:
    return transpose(m)
def inv2(m: Matrix[f64, Literal[2], Literal[2]]) -> Matrix[f64, Literal[2], Literal[2]] | None:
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
def stack(a: Vec3, b: Vec3) -> Matrix[f64, Literal[2], Literal[3]]:
    return from_rows(a, b)
def long_dot(a: Vec20, b: Vec20) -> Tensor[f64, Literal[2]]:
    r: Tensor[f64, Literal[2]] = zeros()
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
type Wide = Matrix[f64, Literal[2], Literal[3]]

class S(State):
    p: Mat6 = eye()

def at(m: Wide, i: usize, j: usize) -> f64:
    return m[i, j]

def bump(n: Mut[Wide]) -> usize:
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
    m: Matrix[f32, Literal[2], Literal[2]] = eye() * 3.0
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

#[test]
fn only_the_kernels_a_program_calls_are_linked() {
    let size = |source: &str| {
        let mut compiler = metor_lang::Compiler::default();
        compiler.set_file("test", source);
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
        ("x = k @ k", "`@` does not work on `f64` and `f64`"),
        ("x = a * a", "use `@` to multiply by a matrix"),
        ("x = a * v", "use `@` to multiply by a matrix"),
        ("x = a + b", "`+` does not work on `Mat3` and `Mat6`"),
        ("x = k / a", "`/` does not work on `f64` and `Mat3`"),
        (
            "x = a[0]",
            "a matrix is indexed by row and column, as in `m[0, 1]`",
        ),
        ("x = a[0, 3]", "index 3 is past the end, which is 3"),
        (
            "a[0, 0] = 1.0",
            "`a` is a read-only borrow; declare it `Mut[Mat3]`",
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
        (
            "x = inverse(from_rows(v))",
            "expected `Matrix[f64, Literal[1], Literal[1]]`, found `Matrix[f64, Literal[1], Literal[3]]`",
        ),
        ("x = from_rows(v, k)", "expected `Vec3`, found `f64`"),
        ("x = dot(a, a)", "`dot` does not work on `Mat3`"),
        ("x = norm(v, v)", "too many arguments"),
        (
            "for x in a:\n        pass",
            "a `Mat3` cannot be looped over",
        ),
        (
            "x: Matrix[i32, Literal[2], Literal[2]] = zeros()",
            "a matrix holds `f32` or `f64`",
        ),
        (
            "x: Matrix[f64, Literal[65536], Literal[65536]] = zeros()",
            "a matrix holds at most 65536 elements",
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

def field(pair: Mut[Pair], v: Vec3) -> Mat3:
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
    m: Matrix[f64, Literal[2], Literal[2]] = zeros()
    m[0, 0] = 1.0
    m[0, 1] = 2.0
    m[1, 0] = 2.0
    m[1, 1] = 4.0
    return inverse(m) is None

def inv2_f32() -> bool:
    m: Matrix[f32, Literal[2], Literal[2]] = zeros()
    m[0, 0] = f32(1.0)
    m[0, 1] = f32(2.0)
    m[1, 0] = f32(2.0)
    m[1, 1] = f32(4.0)
    return inverse(m) is None

def inv3_f64() -> bool:
    m: Mat3 = from_rows(vec3(1.0, 2.0, 3.0), vec3(2.0, 4.0, 6.0), vec3(0.0, 1.0, 0.0))
    return inverse(m) is None

def inv3_f32() -> bool:
    m: Matrix[f32, Literal[3], Literal[3]] = zeros()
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
