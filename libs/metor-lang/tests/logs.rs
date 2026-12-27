//! What `log` leaves for the host.

mod common;

use common::{Host, compile, errors};
use metor_lang::manifest::{FieldType, Level, LogValue};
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
        (first.level, &first.message),
        (Level::Info, &LogValue::Text("no fields".into()))
    );
    assert_eq!((&*first.file, first.line), ("test.py", 7));
    assert!(first.fields.is_empty());

    let (site, record) = &records[1];
    let site = &log.sites[*site];
    assert_eq!((site.level, site.line), (Level::Warn, 8));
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
    let again = log
        .sites
        .iter()
        .find(|s| s.message == LogValue::Text("again".into()));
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
        ("log.info()", "this starts with its message, which is text"),
        ("log.info(x)", "this starts with its message, which is text"),
        ("log.info(\"a\", x)", "name this field, as in `rate=rate`"),
        ("log.info(\"a\", b=b)", "a `Mat6` cannot be logged"),
        ("log.info(\"a\", o=o)", "a `Vec3 | None` cannot be logged"),
        ("log.shout(\"a\")", "`log` has no `shout`"),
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

const TEXT: &str = r#"
from typing import Literal

def note(s: str, name: FrameStr[Literal[8]], long: FrameStr[Literal[300]]) -> None:
    log.info("text", s=s, name=name, long=long, known="abc"[1:], cut=s[:len(s) // 2])
"#;

#[test]
fn a_record_holds_the_start_of_text() {
    let mut host = compile(&[("test", TEXT)], "test");
    let long = ["é".repeat(100), "x".repeat(127), "ab".into(), String::new()];
    for text in long {
        let at = host.put(if text.is_empty() {
            b"\0"
        } else {
            text.as_bytes()
        });
        let name = host.put(b"SAFE\0\0\0\0");
        let mut bytes = text.clone().into_bytes();
        bytes.resize(300, 0);
        let long = host.put(&bytes);
        let args = [at, text.len() as u32, name, long].map(|x| Val::I32(x as i32));
        let half = text.len() / 2;
        if !text.is_char_boundary(half) {
            assert!(host.call("note", &args).is_err());
            continue;
        }
        host.call("note", &args).expect("no trap");
        let (records, _) = drain(&mut host);
        let site = &host.manifest.log.as_ref().expect("it logs").sites[0];
        let found = site.fields.iter().map(|field| match &field.value {
            LogValue::At(at, FieldType::Text { len }) => {
                let bytes = &records[0].1[*at as usize..][..*len as usize];
                let text = bytes.split(|byte| *byte == 0).next().expect("a NUL");
                (*len, String::from_utf8(text.to_vec()).expect("text"))
            }
            other => panic!("{other:?}"),
        });
        let mut end = text.len().min(127);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        let cut = text[..end].to_string();
        assert_eq!(
            found.collect::<Vec<_>>(),
            [
                (128, cut.clone()),
                (8, "SAFE".into()),
                (128, cut),
                (3, "bc".into()),
                (128, text[..half].into()),
            ]
        );
    }
}

const FORMATTED: &str = r#"
from typing import Literal

def note(s: str, x: f64) -> None:
    log.info(f"x is {x:.2f}", s=f"<{s}>", n=f"{x:.0f}")
    log.warn(s)
"#;

#[test]
fn formatted_text_is_in_the_record() {
    let mut host = compile(&[("test", FORMATTED)], "test");
    for s in ["ab".to_string(), "é".repeat(80)] {
        let at = host.put(s.as_bytes());
        let args = [
            Val::I32(at as i32),
            Val::I32(s.len() as i32),
            Val::F64(1.5.into()),
        ];
        host.call("note", &args).expect("no trap");
        let (records, _) = drain(&mut host);
        let sites = &host.manifest.log.as_ref().expect("it logs").sites;
        let text = |i: usize, value: &LogValue| match value {
            LogValue::At(at, FieldType::Text { len }) => {
                let bytes = &records[i].1[*at as usize..][..*len as usize];
                let text = bytes.split(|byte| *byte == 0).next().expect("a NUL");
                String::from_utf8(text.to_vec()).expect("text")
            }
            other => panic!("{other:?}"),
        };
        let cut = |text: String| text[..text.floor_char_boundary(127)].to_string();
        let [first, second] = [0, 1].map(|i| &sites[records[i].0]);
        assert_eq!(text(0, &first.message), "x is 1.50");
        assert_eq!(text(0, &first.fields[0].value), cut(format!("<{s}>")));
        assert_eq!(text(0, &first.fields[1].value), "2");
        assert_eq!(text(1, &second.message), cut(s));
    }
}
