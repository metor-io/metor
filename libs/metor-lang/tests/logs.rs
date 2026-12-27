//! What `log` leaves for the host.

mod common;

use common::{Host, compile, errors};
use metor_lang::manifest::{FieldType, Level, LogValue, SiteKind};
use wasmi::Val;

const SOURCE: &str = "
class Mode(Enum):
    IDLE = 0
    SAFE = 1

def note(mode: Mode, rate: f64, spin: Vec3, n: u8) -> None:
    log.info(\"no fields\")
    log.warn(\"all of them\", mode=mode, kind=\"test\", n=n, rate=rate, spin=spin, seven=7, ok=n > 2)

def many(count: usize) -> None:
    for i in range(count):
        log.debug(\"again\", i=i)

def then_trap(x: i32) -> i32:
    log.error(\"about to divide\", x=x)
    return 1 // x
";

fn load() -> Host {
    compile(&[("test", SOURCE)], "test")
}

/// The records, as their sites and bytes, and how many were dropped.
fn drain(host: &mut Host) -> (Vec<(usize, Vec<u8>)>, u32) {
    let log = host.manifest.log.clone().expect("it logs");
    let word = |bytes: &[u8]| u32::from_le_bytes(bytes[..4].try_into().expect("four"));
    let (used, dropped) = (word(&host.read(log.at, 4)), word(&host.read(log.at + 4, 4)));
    assert!(used <= log.size);
    let mut rest = &host.read(log.at + 8, used as usize)[..];
    let mut records = Vec::new();
    while !rest.is_empty() {
        let site = word(rest) as usize;
        let (record, after) = rest.split_at(log.sites[site].size as usize);
        records.push((site, record.to_vec()));
        rest = after;
    }
    host.write(log.at, &[0; 8]);
    (records, dropped)
}

#[test]
fn a_record_holds_every_value() {
    let mut host = load();
    let spin = [1.5_f64, -2.0, 0.25];
    let spin_at = host.put(&spin.map(f64::to_le_bytes).concat());
    let args = [
        Val::I32(1),
        Val::F64(0.5.into()),
        Val::I32(spin_at as i32),
        Val::I32(3),
    ];
    host.call("note", &args).expect("no trap");
    let (records, dropped) = drain(&mut host);
    assert_eq!((records.len(), dropped), (2, 0));

    let log = host.manifest.log.clone().expect("it logs");
    let first = &log.sites[records[0].0];
    assert_eq!(
        (first.kind, &*first.message),
        (SiteKind::Line(Level::Info), "no fields")
    );
    assert_eq!((&*first.file, first.line), ("test.py", 7));
    assert!(first.fields.is_empty());

    let (site, record) = &records[1];
    let site = &log.sites[*site];
    assert_eq!((site.kind, site.line), (SiteKind::Line(Level::Warn), 8));
    let names: Vec<_> = site.fields.iter().map(|f| &*f.name).collect();
    assert_eq!(names, ["mode", "kind", "n", "rate", "spin", "seven", "ok"]);
    let value = |i: usize, len: usize| match &site.fields[i].value {
        LogValue::At(at, _) => record[*at as usize..][..len].to_vec(),
        LogValue::Text(text) => panic!("`{text}` is not in the record"),
    };
    assert!(matches!(
        &site.fields[0].value,
        LogValue::At(_, FieldType::Enum { .. })
    ));
    assert_eq!(value(0, 1), [1]);
    assert_eq!(site.fields[1].value, LogValue::Text("test".into()));
    assert_eq!(value(2, 1), [3]);
    assert_eq!(value(3, 8), 0.5_f64.to_le_bytes());
    assert_eq!(value(4, 24), spin.map(f64::to_le_bytes).concat());
    assert_eq!(value(5, 8), 7_i64.to_le_bytes());
    assert_eq!(value(6, 1), [1]);
}

#[test]
fn records_that_do_not_fit_are_counted() {
    let mut host = load();
    let log = host.manifest.log.clone().expect("it logs");
    let again = log.sites.iter().find(|s| s.message == "again");
    let room = (log.size / again.expect("the site").size) as usize;
    host.call("many", &[Val::I32(room as i32)])
        .expect("no trap");
    assert_eq!(drain(&mut host).1, 0);

    host.call("many", &[Val::I32(room as i32 + 5)])
        .expect("no trap");
    let (records, dropped) = drain(&mut host);
    assert_eq!((records.len(), dropped), (room, 5));
    // The oldest are kept.
    let last = &records[room - 1].1;
    assert_eq!(last[4..8], (room as u32 - 1).to_le_bytes());
    let end = host.read(log.at + 8 + log.size, 8);
    assert_eq!(end, [0; 8]);
}

#[test]
fn a_record_outlives_a_trap() {
    let mut host = load();
    assert!(host.call("then_trap", &[Val::I32(0)]).is_err());
    let (records, _) = drain(&mut host);
    assert_eq!(records.len(), 1);
}

#[test]
fn a_module_that_never_logs_has_no_log() {
    let host = compile(&[("test", "def f() -> f64:\n    return 1.0\n")], "test");
    assert_eq!(host.manifest.log, None);
}

#[test]
fn bad_calls_are_refused() {
    let body = |line: &str| {
        errors(&format!(
            "def f(x: f64, b: Mat6, o: Vec3 | None) -> None:\n    {line}\n"
        ))
    };
    for (line, message) in [
        ("log.info()", "this starts with its message, in quotes"),
        ("log.info(x)", "this starts with its message, in quotes"),
        ("log.info(\"a\", x)", "name this field, as in `rate=rate`"),
        ("log.info(\"a\", b=b)", "a `Mat6` cannot be logged"),
        ("log.info(\"a\", o=o)", "a `Vec3 | None` cannot be logged"),
        ("log.shout(\"a\")", "`log` has no `shout`"),
        ("y = \"text\"", "text can only be logged"),
        (
            "log.info(f\"{x}\")",
            "text is not formatted here; log values by name, as in `log.info(\"spinning\", rate=rate)`",
        ),
    ] {
        assert!(
            body(line).contains(&format!("2: {message}")),
            "{line}: {:?}",
            body(line)
        );
    }
}

#[test]
fn a_definition_or_variable_can_be_called_log() {
    let source = "
@dataclass
class Book:
    lines: i32

    @mut
    def info(self, by: i32) -> i32:
        self.lines += by
        return self.lines

def f() -> i32:
    log = Book(1)
    log.info(2)
    return log.info(3)
";
    let mut host = compile(&[("test", source)], "test");
    let got = host.call("f", &[]).expect("no trap");
    assert_eq!(got.and_then(|v| v.i32()), Some(6));
    assert_eq!(host.manifest.log, None);
}

/// Fields are read before the record is made, so one can log too.
#[test]
fn a_field_can_come_from_a_call_that_logs() {
    let source = "
def inner(x: i32) -> i32:
    log.info(\"inner\", x=x)
    return x + 1

def outer() -> None:
    log.info(\"outer\", a=inner(1), b=inner(5))
";
    let mut host = compile(&[("test", source)], "test");
    host.call("outer", &[]).expect("no trap");
    let (records, _) = drain(&mut host);
    let ints = |bytes: &[u8]| -> Vec<u8> { bytes[4..].iter().copied().step_by(4).collect() };
    let got: Vec<_> = records.iter().map(|(_, bytes)| ints(bytes)).collect();
    assert_eq!(got, [vec![1], vec![5], vec![2, 6, 0]]);
}

const MESSAGES: &str = "
@message
def plot[T](x: Slice[Timestamp], y: Slice[T], /, *, label: str = \"line\", width: f32 = 1.5) -> None: ...

@message
def mark(at: Vec3, on: bool) -> None: ...

def show(times: Slice[Timestamp], rates: Slice[Vec3], n: usize) -> None:
    plot(times, rates[n:], label=\"spin\")
    plot(times, times)
    mark(rates[0], n > 0)
";

#[test]
fn a_message_refers_to_what_it_is_given() {
    let mut compiler = metor_lang::Compiler::default();
    compiler.set_file("test", MESSAGES);
    let module = compiler.compile("test").expect("no errors");
    let mut host = Host::new(module.wasm, module.manifest.clone());
    let times = host.put(&[1_i64, 2].map(i64::to_le_bytes).concat());
    let rates = host.put(&[0.5_f64; 6].map(f64::to_le_bytes).concat());
    let args = [times, 2, rates, 2, 1].map(|arg| Val::I32(arg as i32));
    host.call("show", &args).expect("no trap");

    let log = host.manifest.log.clone().expect("it sends messages");
    let (records, _) = drain(&mut host);
    let names: Vec<_> = records
        .iter()
        .map(|(at, _)| &*log.sites[*at].message)
        .collect();
    assert_eq!(names, ["plot", "plot", "mark"]);
    assert!(log.sites.iter().all(|site| site.kind == SiteKind::Message));

    let (site, record) = &records[0];
    let site = &log.sites[*site];
    let names: Vec<_> = site.fields.iter().map(|f| &*f.name).collect();
    assert_eq!(names, ["x", "y", "label", "width"]);
    assert_eq!(site.fields[2].value, LogValue::Text("spin".into()));
    let at = |at: usize, len: usize| &record[at..at + len];
    let LogValue::At(y, FieldType::Slice(element)) = &site.fields[1].value else {
        panic!("{:?} is not a slice", site.fields[1].value);
    };
    assert!(matches!(&**element, FieldType::Tensor { shape, .. } if shape == &[3]));
    // The second of two vectors.
    assert_eq!(at(*y as usize, 8), u64::from(rates + 24).to_le_bytes());
    assert_eq!(at(*y as usize + 8, 4), 1_u32.to_le_bytes());

    let site = &log.sites[records[1].0];
    assert_eq!(site.fields[2].value, LogValue::Text("line".into()));
}

/// Its fields and defaults are checked as other calls are, in every backend.
#[test]
fn a_message_without_views_runs_everywhere() {
    let source = "
@message
def mark(at: Vec3, on: bool, note: str = \"here\", n: i32 = 7) -> None: ...

def f(x: f64) -> None:
    mark(vec3(x, 2.0, 3.0), x > 1.0)
    log.info(\"done\")
    mark(on=False, at=vec3(x, x, x), n=1, note=\"there\")
";
    let mut host = compile(&[("test", source)], "test");
    host.call("f", &[Val::F64(1.5.into())]).expect("no trap");
    assert_eq!(drain(&mut host).0.len(), 3);
}

#[test]
fn bad_messages_are_refused() {
    let head = "@message\ndef plot(y: Slice[f64], *, label: str = \"\") -> None: ...\n\n";
    let body = |line: &str| {
        errors(&format!(
            "{head}def f(y: Slice[f64], n: i32) -> None:\n    {line}\n"
        ))
    };
    for (line, message) in [
        ("plot(n)", "5: expected `Slice[f64]`, found `i32`"),
        (
            "plot(y, label=n)",
            "5: this is text, written here in quotes",
        ),
        ("plot()", "5: `y` is missing"),
        ("plot(y, \"a\")", "5: write `label=`"),
    ] {
        assert!(
            body(line).iter().any(|e| e == message),
            "{line}: {:?}",
            body(line)
        );
    }
    for (source, message) in [
        (
            "@message\ndef m(x: f64) -> None:\n    y = x\n",
            "a message's body is `...`",
        ),
        (
            "@message\ndef m(x: f64) -> f64: ...\n",
            "a message returns nothing",
        ),
        (
            "@message\ndef m(x: Mat6) -> None: ...\n",
            "a message cannot hold a `Mat6`",
        ),
        (
            "@message\ndef m(x: str = 1) -> None: ...\n",
            "this is text, written here in quotes",
        ),
        (
            "def m(x: str) -> None:\n    return\n",
            "only a message's parameter can be a `str`",
        ),
        (
            "@message\n@system\ndef m(ctx: Ctx) -> None: ...\n",
            "a message cannot also be a system or extern",
        ),
    ] {
        let found = errors(source);
        assert!(
            found.iter().any(|e| e.ends_with(message)),
            "{source}: {found:?}"
        );
    }
}
