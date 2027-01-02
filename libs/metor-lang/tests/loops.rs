//! `range`, `enumerate`, `zip`, indices from the end, and locals that get
//! their value later.

mod common;

use common::{Host, compile, errors};
use wasmi::Val;

fn run(source: &str) -> Host {
    compile(&[("test", source)], "test")
}

fn int(host: &mut Host, name: &str, args: &[Val]) -> i64 {
    match host.call(name, args).expect("no trap").expect("a result") {
        Val::I32(x) => x.into(),
        Val::I64(x) => x,
        other => panic!("{other:?}"),
    }
}

/// What a loop over `range` adds up to: the count, and a hash of each number.
fn walk(numbers: impl Iterator<Item = i128>) -> i64 {
    let each = |sum: i64, i: i128| sum.wrapping_mul(31).wrapping_add(i as i64).wrapping_add(1);
    numbers.take(1_000).fold(0, each)
}

#[test]
fn ranges_count_as_in_python() {
    let steps = [1, -1, 2, -2, 7, -7, 100, -128, 255, -300];
    let types = [
        ("i8", i128::from(i8::MIN), i128::from(i8::MAX)),
        ("u8", 0, i128::from(u8::MAX)),
        ("i32", i128::from(i32::MIN), i128::from(i32::MAX)),
        ("usize", 0, i128::from(u32::MAX)),
        ("i64", i128::from(i64::MIN), i128::from(i64::MAX)),
        ("u64", 0, i128::from(u64::MAX)),
    ];
    let mut source = String::new();
    for (ty, ..) in types {
        for (i, step) in steps.iter().enumerate() {
            source += &format!(
                "def {ty}_{i}(start: {ty}, stop: {ty}) -> i64:\n    \
                     sum = 0\n    \
                     n = 0\n    \
                     for i in range(start, stop, {step}):\n        \
                         sum = sum * 31 + i64(i) + 1\n        \
                         n += 1\n        \
                         if n == 1000:\n            \
                             break\n    \
                     return sum\n"
            );
        }
    }
    let mut host = run(&source);
    for (ty, low, high) in types {
        let near = [
            low,
            low + 1,
            low + 9,
            0,
            1,
            10,
            100,
            high - 9,
            high - 1,
            high,
        ];
        for (i, step) in steps.into_iter().enumerate() {
            for start in near {
                for stop in near {
                    let val = |x: i128| match ty {
                        "i64" | "u64" => Val::I64(x as i64),
                        _ => Val::I32(x as i32),
                    };
                    let step = i128::from(step);
                    let goes_on = |x: &i128| if step > 0 { *x < stop } else { *x > stop };
                    let numbers = std::iter::successors(Some(start), |x| Some(x + step));
                    let want = walk(numbers.take_while(goes_on));
                    let ours = int(&mut host, &format!("{ty}_{i}"), &[val(start), val(stop)]);
                    assert_eq!(ours, want, "range({start}, {stop}, {step}) of {ty}");
                }
            }
        }
    }
}

#[test]
fn a_range_has_the_type_of_its_bounds() {
    let source = "
N = 4

def literals(v: Array[i64, Literal[4]]) -> i64:
    sum = 0
    for i in range(1, 4):
        sum += v[i]
    for i in range(3, 0, -1):
        sum += v[i] * 10
    return sum

def negative() -> i64:
    sum = 0
    for i in range(-3, 3):
        sum += i * i
    return sum

def constant() -> i64:
    sum = 0
    for i in range(N):
        sum += i
    return sum

def mixed(n: u8) -> u8:
    last: u8 = 0
    for i in range(2, n):
        last = i
        # Changing it does not change the count.
        i = 200
        continue
    return last

def once(n: i32) -> i32:
    # The bounds are worked out before the loop, once.
    end = n
    times: i32 = 0
    for i in range(end):
        end += 1
        times += 1
    return times
";
    let mut host = run(source);
    let v = host.put(&[1_i64, 2, 3, 4].map(i64::to_le_bytes).concat());
    assert_eq!(int(&mut host, "literals", &[Val::I32(v as i32)]), 99);
    assert_eq!(int(&mut host, "negative", &[]), 9 + 4 + 1 + 1 + 4);
    assert_eq!(int(&mut host, "constant", &[]), 6);
    assert_eq!(int(&mut host, "mixed", &[Val::I32(9)]), 8);
    assert_eq!(int(&mut host, "once", &[Val::I32(5)]), 5);
}

#[test]
fn enumerate_and_zip() {
    let source = "
def indexed(xs: Slice[i32]) -> i64:
    sum = 0
    for i, x in enumerate(xs):
        if x < 0:
            continue
        sum += i64(i) * 100 + i64(x)
    return sum

def dot2(xs: Slice[i32], ys: Slice[u8]) -> i64:
    sum = 0
    for x, y in zip(xs, ys):
        sum += i64(x) * i64(y)
    return sum

def all(xs: Slice[i32], v: Vec3) -> f64:
    sum = 0.0
    for i, (x) in enumerate(xs):
        sum += f64(x)
    for a, b, c in zip(v, [1.0, 2.0, 3.0], xs):
        sum += a * b * f64(c)
    return sum
";
    let mut host = run(source);
    let xs = host.put(&[1_i32, -2, 3].map(i32::to_le_bytes).concat()) as i32;
    let ys = host.put(&[10, 20, 30, 40]) as i32;
    let view = |at, len| [Val::I32(at), Val::I32(len)];
    assert_eq!(int(&mut host, "indexed", &view(xs, 3)), 1 + 203);
    let both = |a, b| [view(xs, a), view(ys, b)].concat();
    assert_eq!(int(&mut host, "dot2", &both(3, 4)), 10 - 40 + 90);
    assert_eq!(int(&mut host, "dot2", &both(3, 2)), 10 - 40);
    assert_eq!(int(&mut host, "dot2", &both(0, 4)), 0);
    let v = host.put(&[1.0_f64, 1.0, 1.0].map(f64::to_le_bytes).concat());
    let args = [&view(xs, 2)[..], &[Val::I32(v as i32)]].concat();
    let found = host.call("all", &args).expect("no trap");
    assert_eq!(
        found.and_then(|x| x.f64()).map(f64::from),
        Some(-1.0 + 1.0 - 4.0)
    );
}

#[test]
fn indices_from_the_end() {
    let source = "
def last(xs: Slice[i32]) -> i32:
    return xs[-1]

def third(xs: Slice[i32]) -> i32:
    return xs[-3]

def tail(xs: Slice[i32]) -> i64:
    sum = 0
    for x in xs[-2:]:
        sum = sum * 10 + i64(x)
    for x in xs[:-1]:
        sum = sum * 10 + i64(x)
    for x in xs[-3:-1]:
        sum = sum * 10 + i64(x)
    return sum

def fixed() -> i64:
    v = [1, 2, 3]
    v[-1] = 9
    v[-3] += 4
    m = [[1, 2], [3, 4]]
    m[-1, -2] = 7
    t = (1, 2, 3)
    return v[-1] * 1000 + v[0] * 100 + m[1, 0] * 10 + t[-3]

def listed(n: i32) -> i32:
    xs: FixedList[i32, Literal[4]] = [1, 2]
    if n > 0:
        xs.append(n)
    xs[-1] += 1
    return xs[-1]

def text(s: str) -> bool:
    return s[-3:] == \"end\"
";
    let mut host = run(source);
    let xs = host.put(&[1_i32, 2, 3].map(i32::to_le_bytes).concat()) as i32;
    let view = |len| [Val::I32(xs), Val::I32(len)];
    assert_eq!(int(&mut host, "last", &view(3)), 3);
    assert_eq!(int(&mut host, "last", &view(1)), 1);
    assert!(host.call("last", &view(0)).is_err());
    assert_eq!(int(&mut host, "third", &view(3)), 1);
    assert!(host.call("third", &view(2)).is_err());
    assert_eq!(int(&mut host, "tail", &view(3)), 231_212);
    assert!(host.call("tail", &view(2)).is_err());
    assert_eq!(int(&mut host, "fixed", &[]), 9_571);
    assert_eq!(int(&mut host, "listed", &[Val::I32(5)]), 6);
    assert_eq!(int(&mut host, "listed", &[Val::I32(0)]), 3);
    for (text, want) in [("the end", 1), ("end", 1), ("ending", 0)] {
        let at = host.put(text.as_bytes()) as i32;
        let args = [Val::I32(at), Val::I32(text.len() as i32)];
        assert_eq!(int(&mut host, "text", &args), want, "{text}");
    }
    let at = host.put(b"nd") as i32;
    assert!(host.call("text", &[Val::I32(at), Val::I32(2)]).is_err());
}

#[test]
fn a_value_can_come_later() {
    let source = "
@dataclass
class Point:
    x: i32
    tags: FixedList[i32, Literal[2]]

def pick(n: i32) -> i32:
    x: i32
    p: Point
    s: str
    maybe: i32 | None
    if n > 0:
        x = n
        p = Point(1, [n])
        s = \"yes\"
        maybe = None
    else:
        x = -n
        p = Point(2, [])
        s = \"no\"
        maybe = 5
    return x * 100 + p.x * 10 + i32(len(s)) + (0 if maybe is None else maybe)

def inside(n: i32) -> i32:
    sum: i32 = 0
    for i in range(n):
        part: i32
        if i % 2 == 0:
            part = i
        else:
            part = 1
        sum += part
    return sum

def narrowed(x: i32 | None) -> i32:
    match x:
        case None:
            return -1
        case 5:
            return 50
        case n:
            return n + 1

def point(p: Point | None) -> i32:
    match p:
        case None:
            return -1
        case Point(3):
            return 30
        case Point(x):
            return x
";
    let mut host = run(source);
    assert_eq!(int(&mut host, "pick", &[Val::I32(3)]), 313);
    assert_eq!(int(&mut host, "pick", &[Val::I32(-3)]), 327);
    assert_eq!(int(&mut host, "inside", &[Val::I32(5)]), 1 + 2 + 1 + 4);
    assert_eq!(int(&mut host, "narrowed", &[Val::I32(0)]), -1);
    let at = |host: &mut Host, x: i32| Val::I32(host.put(&x.to_le_bytes()) as i32);
    for (x, want) in [(5, 50), (7, 8)] {
        let x = at(&mut host, x);
        assert_eq!(int(&mut host, "narrowed", &[x]), want);
    }
    assert_eq!(int(&mut host, "point", &[Val::I32(0)]), -1);
    for (x, want) in [(3, 30), (7, 7)] {
        let p = host.put(&[x, 0, 0, 0].map(i32::to_le_bytes).concat());
        assert_eq!(int(&mut host, "point", &[Val::I32(p as i32)]), want);
    }
}

#[test]
fn loops_and_later_values_keep_the_rules_of_borrowing() {
    let head = "
@dataclass
class Box:
    items: FixedList[i32, Literal[4]]

def take(b: own[Box]) -> None:
    pass

def f(xs: mut[FixedList[i32, Literal[4]]], ys: mut[FixedList[i32, Literal[4]]]) -> None:
";
    for code in [
        "for i, x in enumerate(xs):\n        xs.append(x)",
        "for x, y in zip(xs, ys):\n        xs.append(y)",
        "for x, y in zip(xs, ys):\n        ys.append(x)",
        "b: Box\n    b = Box([1])\n    take(b)\n    take(b)",
        "b: Box\n    b = Box([1])\n    for i in range(2):\n        take(b)",
        "s: Slice[i32]\n    s = xs[-1:]\n    xs.clear()\n    n = len(s)",
    ] {
        let found = errors(&format!("{head}    {code}\n"));
        assert_eq!(found.len(), 1, "{code}: {found:#?}");
        assert!(
            ["borrow", "ownership"]
                .iter()
                .any(|why| found[0].contains(why)),
            "{code}: {found:#?}"
        );
    }
    for code in [
        "for x, y in zip(xs, xs):\n        ys.append(x + y)",
        "b: Box\n    for i in range(2):\n        b = Box([1])\n        take(b)",
        "s: Slice[i32]\n    s = xs[-1:]\n    n = len(s)\n    xs.clear()",
    ] {
        let found = errors(&format!("{head}    {code}\n"));
        assert_eq!(found, [""; 0], "{code}");
    }
}

#[test]
fn bad_loops_are_refused() {
    for (code, text) in [
        ("for i in range(0, 9, 0): pass", "a step cannot be 0"),
        (
            "n = 2\n    for i in range(0, 9, n): pass",
            "has to be a constant",
        ),
        ("for i in range(): pass", "takes 1 to 3"),
        ("for i in range(1, 2, 3, 4): pass", "takes 1 to 3"),
        ("for i in range(1.5): pass", "expected `usize`"),
        (
            "a: u8 = 1\n    b: i8 = 1\n    for i in range(a, b): pass",
            "expected `u8`, found `i8`",
        ),
        ("for i, x in range(3): pass", "one number at a time"),
        ("for x in enumerate([1]): pass", "for i, x in enumerate"),
        (
            "for i, x, y in enumerate([1]): pass",
            "an index and an element",
        ),
        ("for x in zip([1], [2]): pass", "needs 2 names"),
        ("for x, y in [1, 2]: pass", "a loop assigns to a name"),
        ("x = zip([1], [2])", "only works in a `for`"),
        (
            "v = [1, 2]\n    x = v[-3]",
            "index -3 is before the start, and there are 2",
        ),
        (
            "v = [1, 2]\n    x = len(v[-3:])",
            "out of order or past the end",
        ),
        (
            "n: i64 = -1\n    v = [1, 2]\n    x = v[n]",
            "expected `usize`, found `i64`",
        ),
        ("t = (1, 2)\n    x = t[-3]", "this one has 2 parts"),
        (
            "range = 1\n    for i in range(3): pass",
            "`range` is a variable, not a function",
        ),
        (
            "zip = 1\n    for x in zip([1], [2]): pass",
            "`zip` is a variable, not a function",
        ),
        (
            "enumerate = 1\n    for x in enumerate([1]): pass",
            "`enumerate` is a variable, not a function",
        ),
        (
            "eye = 1\n    x: Mat3 = 2.0 * eye()",
            "`eye` is a variable, not a function",
        ),
        ("x: i32\n    y = x", "`x` may not have a value here"),
        (
            "x: i32\n    if True == False:\n        x = 1\n    y = x",
            "may not have a value",
        ),
        ("x = 1\n    x: i32", "`x` is already a `i64`"),
        ("x: None", "needs a type"),
        (
            "x: i32 | None = 1\n    match x:\n        case None: pass\n        case None: pass\n        case _: pass",
            "is never `None`",
        ),
    ] {
        let found = errors(&format!("def f() -> None:\n    {code}\n"));
        assert_eq!(found.len(), 1, "{code}: {found:#?}");
        assert!(found[0].contains(text), "{code}: {found:#?}");
    }
}
