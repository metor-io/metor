//! `MaybeUninit` and `FixedList`, which the prelude has.

mod common;

use common::{Program, Random, is_marked_right};

const HEAD: &str = "
@dataclass
class Item:
    n: i32
    size: f64 = 0.5

def total(xs: Slice[Item]) -> i32:
    all = 0
    for x in xs:
        all += x.n
    return all

def filled(n: i32) -> FixedList[Item, Literal[4]]:
    xs: FixedList[Item, Literal[4]] = FixedList()
    for i in range(n):
        xs.append(Item(i + 1))
    return xs

def viewed[T, N: u32](xs: ref[FixedList[T, N]]) -> Slice[T]:
    return xs[:]

";

#[test]
fn lists_work() {
    let cases = [
        // It holds no more than it has room for.
        ("xs = filled(n)\nreturn total(xs[:])", 10),
        (
            "xs = filled(3)\nxs.append(Item(9))\nreturn total(xs[:]) * 10 + i32(len(xs[:]))",
            154,
        ),
        ("xs = filled(4)\nreturn 1 if xs.append(Item(9)) else 0", 0),
        (
            "xs = filled(2)\nlast = xs.pop()\nif last is None:\n    return -1\nreturn last.n * 10 + total(xs[:])",
            21,
        ),
        ("xs = filled(0)\nreturn -1 if xs.pop() is None else 1", -1),
        // One that was removed makes room for another.
        (
            "xs = filled(4)\nxs.pop()\nxs.append(Item(20))\nreturn total(xs[:])",
            26,
        ),
        (
            "xs = filled(3)\nx = borrow_mut(xs[1])\nx.n += 10\nreturn total(xs[:])",
            16,
        ),
        (
            "xs = filled(3)\nx = borrow_mut(xs[0])\nx = Item(40)\nreturn total(xs[:])",
            45,
        ),
        (
            "xs = filled(3)\nys = copy(xs)\nxs.pop()\nreturn total(ys[:]) * 10 + total(xs[:])",
            63,
        ),
        ("return total(viewed(filled(3)))", 6),
        // Elements that are next to one another are what every slice is made of.
        (
            "xs: FixedList[f64, Literal[3]] = FixedList()\nxs.append(1.5)\nxs.append(2.5)\ni = find(xs[:], 2.5)\nreturn -1 if i is None else i32(i)",
            1,
        ),
        (
            "xs = FixedList[u8, Literal[9]]()\nys = [u8(7), 8]\nxs.append(7)\nxs.append(8)\nreturn 1 if xs[:] == ys[:] else 0",
            1,
        ),
        (
            "xs = FixedList[bool, Literal[2]]()\nxs.append(True)\nlast = xs.pop()\nreturn 1 if last is not None and last else 0",
            1,
        ),
        // One can hold slices, and other lists.
        (
            "a = [1, 2, n]\nxs: FixedList[Slice[i32], Literal[2]] = FixedList()\nxs.append(a[1:])\nxs.append(a[:1])\nreturn xs[:][0][1] * 10 + xs[:][1][0]",
            51,
        ),
        (
            "xs: FixedList[FixedList[i32, Literal[2]], Literal[2]] = FixedList()\nxs.append(FixedList())\nxs[0].append(n)\nreturn xs[:][0][:][0]",
            5,
        ),
        (
            "x = MaybeUninit[i32]()\nx.write(n)\ny = borrow_mut(x.unsafe_get())\ny += 1\nreturn x.unsafe_take()",
            6,
        ),
        (
            "x: MaybeUninit[Item] = MaybeUninit()\nx.write(Item(n))\nreturn x.unsafe_take().n",
            5,
        ),
        (
            "xs: Array[MaybeUninit[i32], Literal[3]] = uninit_array()\nxs[0].write(n)\nxs[1].write(2)\nreturn unsafe_assume_init(xs[:2])[0]",
            5,
        ),
    ];
    let mut source = HEAD.to_string();
    for (i, (body, _)) in cases.iter().enumerate() {
        let body = body.replace('\n', "\n    ");
        source += &format!("def f{i}(n: i32) -> i32:\n    {body}\n\n");
    }
    let mut program = Program::new(&source);
    for (i, (body, want)) in cases.iter().enumerate() {
        assert_eq!(program.int(&format!("f{i}"), &[5]), *want, "{body}");
    }
}

/// Does the same to a list and to a `Vec`.
#[test]
fn lists_do_what_a_vec_does() {
    const STEPS: usize = 40;
    let types = [
        ("Item", "Item(N, 0.5)", ".n"),
        ("i32", "N", ""),
        ("u8", "u8(N)", ""),
    ];
    let mut source = HEAD.to_string();
    let mut expected = Vec::new();
    let mut random = Random(7);
    for i in 0..60 {
        let (ty, make, field) = types[i % types.len()];
        source += &format!(
            "def f{i}(n: i32) -> i32:\n    sum = n\n    xs: FixedList[{ty}, Literal[3]] = FixedList()\n"
        );
        let (mut all, mut sum) = (Vec::new(), 5_i32);
        for step in 0..STEPS {
            let value = random.below(100) as i32;
            let made = make.replace('N', &value.to_string());
            let text = match random.below(6) {
                4 => {
                    let to_left = random.chance(50);
                    match to_left {
                        true => all.push(value),
                        false => all.insert(0, value),
                    }
                    let out = match to_left {
                        true => all.remove(0),
                        false => all.pop().expect("one was put in"),
                    };
                    sum = sum.wrapping_mul(3).wrapping_add(out);
                    let name = if to_left { "shift_left" } else { "shift_right" };
                    format!("z{step} = xs.{name}({made})\n    sum = sum * 3 + i32(z{step}{field})")
                }
                0 | 1 => {
                    let fits = all.len() < 3;
                    if fits {
                        all.push(value);
                    }
                    sum = sum.wrapping_mul(3) + i32::from(fits);
                    format!("sum = sum * 3 + i32(xs.append({made}))")
                }
                2 => {
                    sum = sum.wrapping_mul(3).wrapping_add(all.pop().unwrap_or(-1));
                    format!(
                        "x{step} = xs.pop()\n    sum = sum * 3 + (-1 if x{step} is None else i32(x{step}{field}))"
                    )
                }
                3 if !all.is_empty() => {
                    let at = random.below(all.len());
                    all[at] = value;
                    match random.chance(50) {
                        true => format!("xs[{at}] = {made}"),
                        false => format!("y{step} = borrow_mut(xs[{at}])\n    y{step} = {made}"),
                    }
                }
                _ => {
                    for x in &all {
                        sum = sum.wrapping_mul(3).wrapping_add(*x);
                    }
                    let part = random.of(&["", "[:]"]);
                    format!("for x in xs{part}:\n        sum = sum * 3 + i32(x{field})")
                }
            };
            source += &format!("    {text}\n");
        }
        source += "    return sum\n\n";
        expected.push(sum);
    }
    let mut program = Program::new(&source);
    for (i, want) in expected.into_iter().enumerate() {
        assert_eq!(program.int(&format!("f{i}"), &[5]), i64::from(want), "f{i}");
    }
}

#[test]
fn an_index_past_the_end_traps() {
    let source = format!(
        "{HEAD}
def change(i: i32) -> i32:
    xs = filled(2)
    x = borrow_mut(xs[u32(i)])
    x.n = 1
    return 1

def read(i: i32) -> i32:
    return filled(2)[u32(i)].n
"
    );
    let mut program = Program::new(&source);
    for f in ["change", "read"] {
        program.int(f, &[1]);
        for i in [2, 3, 4, -1] {
            assert!(program.traps(f, &[i]), "{f}({i})");
        }
    }
}

#[test]
fn wrong_uses_are_refused() {
    let cases = [
        "def f() -> None:
    xs = filled(2)
    ys = xs[:]
    xs.append(Item(1))  # ERR `ys` still borrows `xs`
    total(ys)",
        "def f() -> None:
    xs = filled(2)
    ys = viewed(xs)
    xs.pop()  # ERR `ys` still borrows `xs`
    total(ys)",
        "def f() -> Slice[Item]:
    xs = filled(2)
    return xs[:]  # ERR `xs` does not outlive this call",
        "def f(xs: mut[FixedList[Slice[i32], Literal[2]]]) -> None:
    a = [1, 2]
    xs.append(a[:])  # ERR a caller could not know that `xs` now borrows `a`",
        "def f(xs: mut[FixedList[Item, Literal[2]]]) -> None:
    x = Item(1)
    xs.append(x)
    x.n = 2  # ERR `append` took ownership of `x`; declare it a `ref[..]` there to only read it, or pass `copy(x)`",
        "def f(xs: ref[FixedList[Item, Literal[2]]]) -> None:
    xs.append(Item(1))  # ERR `append` needs `mut[FixedList[Item, Literal[2]]]`, but `xs` is a read-only borrow",
        "def f(xs: ref[FixedList[Item, Literal[2]]]) -> u32:
    return xs._len  # ERR `FixedList._len` is private to `prelude`",
        // It would compare what is not set.
        "def f(x: MaybeUninit[i32], y: MaybeUninit[i32]) -> bool:
    return x == y  # ERR `MaybeUninit[i32]` values cannot be compared this way",
        "def f(xs: ref[FixedList[MaybeUninit[i32], Literal[2]]]) -> bool:
    return xs == xs  # ERR `FixedList[MaybeUninit[i32], Literal[2]]` values cannot be compared this way",
        // Only the prelude has intrinsics.
        "@intrinsic  # ERR unknown decorator
def uninit_array(x: i32) -> None:
    ...",
        "def f() -> i32:  # ERR not every path returns a `i32`
    ...",
    ];
    let wrong = cases.iter().filter(|source| !is_marked_right(HEAD, source));
    assert_eq!(wrong.count(), 0);
}

/// The interpreter finds what nothing else does.
#[cfg(feature = "verify")]
#[test]
#[should_panic(expected = "it is set before it is read")]
fn reading_what_is_not_set_is_found() {
    let source = "
@export
def f() -> i32:
    x = MaybeUninit[i32]()
    return x.unsafe_take()
";
    let mut compiler = metor_lang_next::Compiler::default();
    compiler.set_file("test", source);
    let _ = metor_lang_next::verify::call(&compiler, "f", &[], 1_000);
}
