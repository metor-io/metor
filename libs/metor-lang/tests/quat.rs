//! `Quat`, against nox's `Quaternion`, and the static methods it is made of.

mod common;

use common::{Host, compile, errors};
use nox::{Matrix, Quaternion, Vector};
use wasmi::Val;

const SOURCE: &str = "
def compose(a: Quat, b: Quat) -> Quat:
    return a * b
def rotate(q: Quat, v: Vec3) -> Vec3:
    return q * v
def inverse_of(q: Quat) -> Quat:
    return q.inverse()
def conjugate_of(q: Quat) -> Quat:
    return q.conjugate()
def unit(q: Quat) -> Quat:
    return q.normalize()
def about(axis: Vec3, angle: Vec3) -> Quat:
    return Quat.from_axis_angle(axis, angle[0])
def euler(angles: Vec3) -> Quat:
    return Quat.from_euler(angles)
def from_matrix(m: Mat3) -> Quat:
    return Quat.from_rot_mat(m)
def matrix(q: Quat) -> Mat3:
    return q.to_rot_mat()
def by_matrix(q: Quat, v: Vec3) -> Vec3:
    return q.to_rot_mat() @ v
def there_and_back(angles: Vec3) -> Vec3:
    return Quat.from_euler(angles).to_euler()
def axis_and_back(q: Quat) -> Quat:
    axis, angle = q.to_axis_angle()
    return Quat.from_axis_angle(axis, angle)
def chained(a: Quat, b: Quat, v: Vec3) -> Vec3:
    q = Quat.identity()
    q = q * a
    q *= b
    return q * v - a * (b * v)
def same() -> bool:
    q = Quat(w=1.0, x=0.0, y=0.0, z=0.0)
    return q == Quat.identity() and q.w == 1.0 and q.z == 0.0
";

fn call(host: &mut Host, name: &str, args: &[&[f64]], len: usize) -> Vec<f64> {
    let bytes = |all: &[f64]| all.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<_>>();
    let out = host.alloc(len * 8);
    let mut all = vec![Val::I32(out as i32)];
    all.extend(
        args.iter()
            .map(|arg| Val::I32(host.put(&bytes(arg)) as i32)),
    );
    host.call(name, &all).expect("no trap");
    let found = host.read(out, len * 8);
    let (words, _) = found.as_chunks();
    words.iter().map(|x| f64::from_le_bytes(*x)).collect()
}

fn near(ours: &[f64], want: &[f64], what: &str) {
    let close = |(a, b): (&f64, &f64)| (a - b).abs() < 1e-14;
    let all = ours.len() == want.len() && ours.iter().zip(want).all(close);
    assert!(all, "{what}: {ours:?} and {want:?}");
}

#[test]
fn quaternions_match_nox() {
    let mut host = compile(&[("test", SOURCE)], "test");
    let host = &mut host;
    // Its product is faer's, which rounds as the machine does.
    let mut other = compile(&[("test", SOURCE)], "test");
    other.rounds();
    let angles = [
        [0.1, -0.7, 2.9],
        [1.2, 0.4, -1.1],
        [-3.0, 1.5, 0.0],
        [0.0, 0.0, 0.0],
    ];
    for (i, a) in angles.iter().enumerate() {
        let b = angles[(i + 1) % angles.len()];
        let (na, nb) = (
            Quaternion::from_euler(Vector::from(*a)),
            Quaternion::from_euler(Vector::from(b)),
        );
        let (qa, qb) = (na.parts(), nb.parts());
        let v = [0.3, -4.0, 1.5];
        let nv = Vector::<f64, 3>::from(v);
        near(&call(host, "euler", &[a], 4), &qa, "euler");
        near(
            &call(host, "compose", &[&qa, &qb], 4),
            &(na * nb).parts(),
            "compose",
        );
        near(
            &call(host, "rotate", &[&qa, &v], 3),
            &(na * nv).parts(),
            "rotate",
        );
        near(
            &call(host, "inverse_of", &[&qa], 4),
            &na.inverse().parts(),
            "inverse",
        );
        near(
            &call(host, "conjugate_of", &[&qa], 4),
            &na.conjugate().parts(),
            "conjugate",
        );
        let long = qa.map(|x| x * 3.0);
        near(&call(host, "unit", &[&long], 4), &qa, "normalize");
        let nox = Quaternion::from_axis_angle(nv, a[1]).parts();
        near(
            &call(host, "about", &[&v, &[a[1], 0.0, 0.0]], 4),
            &nox,
            "axis",
        );
        let m = call(host, "matrix", &[&qa], 9);
        let rows = std::array::from_fn(|i| std::array::from_fn(|j| m[i * 3 + j]));
        let nox = Quaternion::from_rot_mat(Matrix::<f64, 3, 3>::from(rows));
        let back = call(host, "from_matrix", &[&m], 4);
        near(&back, &nox.parts(), "from_rot_mat");
        near(
            &call(&mut other, "by_matrix", &[&qa, &v], 3),
            &(na * nv).parts(),
            "to_rot_mat",
        );
        near(&call(host, "there_and_back", &[a], 3), a, "to_euler");
        let sign = if qa[3] < 0.0 { -1.0 } else { 1.0 };
        near(
            &call(host, "axis_and_back", &[&qa], 4),
            &qa.map(|x| x * sign),
            "to_axis_angle",
        );
        near(
            &call(host, "chained", &[&qa, &qb, &v], 3),
            &[0.0; 3],
            "chained",
        );
    }
    let same = host.call("same", &[]).expect("no trap");
    assert_eq!(same.and_then(|x| x.i32()), Some(1));
}

#[test]
fn a_quaternion_is_no_array() {
    for (line, message) in [
        ("x = Quat(0.0, 0.0, 0.0, 1.0)", "write `x=`"),
        ("x = Quat(x=0.0, y=0.0, z=0.0)", "`w` is missing"),
        (
            "x = q + a",
            "`+` does not work on `Quat` and `Array[f64, Literal[4]]`",
        ),
        ("x = q + q", "`+` does not work on `Quat`"),
        ("x = v * q", "`*` does not work on `Vec3` and `Quat`"),
        (
            "x = q * a",
            "`*` does not work on `Quat` and `Array[f64, Literal[4]]`",
        ),
        (
            "x: Quat = [0.0, 0.0, 0.0, 1.0]",
            "expected `Quat`, found a list",
        ),
        ("x = q[0]", "a `Quat` cannot be indexed"),
        (
            "x = q.identity()",
            "this has no `self`; write `Quat.identity(..)`",
        ),
        (
            "x = Quat.inverse(q)",
            "call a method on a value, not on its class",
        ),
        ("x = Quat.zero()", "`Quat` has no `zero`"),
        ("x = _rotate(q, v)", "no function is named `_rotate`"),
    ] {
        let source =
            format!("def f(q: Quat, a: Array[f64, Literal[4]], v: Vec3) -> None:\n    {line}\n");
        let found = errors(&source);
        let message = format!("2: {message}");
        assert!(found.contains(&message), "{line}: {found:?}");
    }
}

#[test]
fn a_class_can_have_static_methods() {
    let source = "
from dataclasses import dataclass

@dataclass
class Counter:
    n: i32

    @staticmethod
    def of[T: (i32, u8)](n: T, more: i32 = 2) -> Counter:
        return Counter(i32(n) + more)

    @staticmethod
    def zero() -> Counter:
        return Counter.of(i32(0), more=0)

    def plus(self, other: Counter) -> i32:
        return self.n + other.n

def f() -> i32:
    return Counter.of(u8(40)).plus(Counter.zero())
";
    let mut host = compile(&[("test", source)], "test");
    let ran = host.call("f", &[]).expect("no trap");
    assert_eq!(ran.and_then(|x| x.i32()), Some(42));
    let source = "@staticmethod\ndef f() -> None:\n    pass\n";
    assert_eq!(errors(source), ["1: unknown decorator"]);
}
