use metor_db::ComponentSchema;
use metor_proto::types::{PrimType, Timestamp};

use super::complete::{CompletionKind, Completions, complete};
use super::{Diagnostic, Program, Ty, compile};
use crate::dynamic::ops::program::{Compiled, DEFAULT_FUEL, Held, Running};
use crate::dynamic::resolver::DbResolver;

fn array(shape: &[usize]) -> Ty {
    Ty {
        prim: PrimType::F64,
        shape: shape.to_vec(),
    }
}

/// The components that these tests know.
fn tree() -> DbResolver {
    DbResolver::of(&[
        ("adcs.omega_b", array(&[3])),
        ("adcs.omega_b.x", Ty::F64),
        ("adcs.rate", Ty::F64),
        ("adcs.safe", Ty::BOOL),
        ("imu.attitude", array(&[4])),
        ("imu.cov", array(&[2, 4])),
        ("imu.cube", array(&[2, 2, 2])),
        ("orbit.e", Ty::F64),
        ("wheels.rate", Ty::F64),
        ("wheels.rpm", Ty::F64),
    ])
}

fn compiled(text: &str) -> Program {
    compile(text, &tree()).unwrap_or_else(|errors| panic!("{text}: {errors}"))
}

/// The only thing wrong with `text`, and what part of it that is about.
fn refused(text: &str) -> (&str, String) {
    let errors = compile(text, &tree()).expect_err(text);
    let Diagnostic { span, message } = errors.first().clone();
    assert_eq!(errors.iter().count(), 1, "{text}: {errors}");
    (&text[span.start as usize..span.end as usize], message)
}

fn inputs(text: &str) -> Vec<String> {
    let inputs = compiled(text).inputs;
    inputs.into_iter().map(|input| input.path).collect()
}

/// What `text` gives at each step. A step has a time, in microseconds, and a
/// sample of each input: its time and its numbers.
fn steps(text: &str, steps: &[(i64, &[(i64, &[f64])])]) -> Vec<Vec<f64>> {
    let compiled = Compiled::expression(text, &tree()).unwrap_or_else(|e| panic!("{text}: {e}"));
    let program = &compiled.program;
    let schemas: Vec<ComponentSchema> = program.inputs.iter().map(|i| i.ty.schema()).collect();
    let mut held = Held::new(program, &schemas).unwrap();
    let mut instance = Running::new(&compiled, 1, DEFAULT_FUEL).unwrap();
    let encode = |values: &[f64]| -> Vec<u8> {
        values
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect()
    };
    let mut out = Vec::new();
    for (now, samples) in steps {
        assert_eq!(samples.len(), program.inputs.len(), "{text}");
        for (i, (at, values)) in samples.iter().enumerate().skip(1) {
            assert!(held.hold(i, Timestamp(*at), &encode(values)), "{text}");
        }
        let value = held
            .fire(&mut instance, Timestamp(*now), &encode(samples[0].1))
            .unwrap_or_else(|fault| panic!("{text}: {fault}"))
            .expect("every input has a value");
        assert_eq!(program.output.prim, PrimType::F64, "{text}");
        let values = value.as_chunks::<8>().0.iter();
        out.push(values.map(|bytes| f64::from_le_bytes(*bytes)).collect());
    }
    out
}

/// What `text` gives for each value of its one input, a second apart.
fn series(text: &str, values: &[f64]) -> Vec<Vec<f64>> {
    let values: Vec<[f64; 1]> = values.iter().map(|value| [*value]).collect();
    let samples: Vec<_> = (values.iter().enumerate())
        .map(|(i, value)| [(i as i64 * 1_000_000, &value[..])])
        .collect();
    let all: Vec<_> = samples
        .iter()
        .map(|sample| (sample[0].0, &sample[..]))
        .collect();
    steps(text, &all)
}

fn numbers(text: &str, values: &[f64]) -> Vec<f64> {
    series(text, values)
        .into_iter()
        .map(|value| value[0])
        .collect()
}

fn assert_close(found: &[f64], wanted: &[f64], what: &str) {
    assert_eq!(found.len(), wanted.len(), "{what}");
    for (found, wanted) in found.iter().zip(wanted) {
        let error = (found - wanted).abs();
        assert!(
            error <= 1e-9 * wanted.abs().max(1.0),
            "{what}: {found} != {wanted}"
        );
    }
}

#[test]
fn a_program_is_a_module_with_nothing_of_the_tree_in_it() {
    let program = compiled("delta(adcs.rate) + mean(adcs.rate, 8)");
    assert_eq!(
        program.source,
        "from typing import Literal\n\
         from library import Mean\n\
         from metor.nodes import delta\n\
         \n\
         class State:\n    \
             f0: Mean[Literal[8]]\n\
         \n    \
             def __init__(self, seed: u64) -> None:\n        \
                 self.f0 = Mean[Literal[8]]()\n\
         \n\
         @export\n\
         @node\n\
         def expression(state: mut[State], now: Duration, in0: f64) -> f64:\n    \
             return (\n\
         delta(in0) + state.f0.step(in0)\n\
         )\n"
    );
}

#[test]
fn a_name_is_the_longest_component_it_begins_with() {
    assert_eq!(
        inputs("adcs.omega_b.x + rpm"),
        ["adcs.omega_b.x", "wheels.rpm"]
    );
    assert_eq!(inputs("omega_b @ adcs.omega_b"), ["adcs.omega_b"]);
    // An exact path wins over a constant, which wins over a suffix.
    assert_eq!(inputs("orbit.e * e"), ["orbit.e"]);
    assert_eq!(
        inputs("adcs.rate if adcs.safe else rpm"),
        ["adcs.rate", "adcs.safe", "wheels.rpm"]
    );
}

#[test]
fn a_name_that_is_no_component_is_pointed_at() {
    assert_eq!(
        refused("rpm + nope.x"),
        ("nope.x", "no component `nope.x`".into())
    );
    let (at, message) = refused("2.0 * rate");
    assert_eq!(at, "rate");
    assert_eq!(
        message,
        "`rate` is ambiguous: it could be `adcs.rate`, `wheels.rate`"
    );
}

#[test]
fn a_type_error_is_shown_at_what_was_typed() {
    let (at, message) = refused("delta(rpm) + 1.0 + (omega_b @ attitude)");
    assert!(at.contains("omega_b @ attitude"), "{at}: {message}");
    let (at, message) = refused("sqrt(rpm, rpm) + delta(rpm)");
    assert!(at.starts_with("sqrt"), "{at}: {message}");
    let (_, message) = refused("wheels.rpm + adcs.safe");
    assert!(
        !message.contains("in0") && !message.contains("in1"),
        "{message}"
    );
    let (at, _) = refused("missing(rpm)");
    assert!(at.starts_with("missing"), "{at}");
}

#[test]
fn what_is_not_an_expression_is_refused_and_never_panics() {
    for text in [
        "",
        " ",
        "(",
        "rpm +",
        "rpm = 2",
        "rpm.",
        "\"",
        "f\"{rpm",
        "1..2",
        "lambda: rpm",
        "[x for x in omega_b]",
        "(y := rpm)",
        "é + rpm",
        "rpm\n)\nimport os\n(",
        "rpm;rpm",
        "window(rpm, 0)",
        "window(rpm, rpm)",
        "window(rpm, -1)",
        "window(rpm, 1 << 40)",
        "window(rpm)",
        "window(x=rpm, n=2)",
        "fft(rpm)",
        "fft(omega_b)",
        "sum(rpm)",
        "sum(cube)",
        "mean(omega_b, 3)",
        "deltat(rpm + 1.0)",
        "deltat(1.0)",
        "now(1)",
        "random(rpm)",
        "delta(\"a\")",
        "\"text\" if safe else \"other\"",
        "None",
        "rpm.foo",
        "yield rpm",
        "await rpm",
        "*rpm",
        "{rpm: 1}",
        "...",
        "state",
        "in0",
        "now",
        "Delta()",
        "fft",
        "window",
    ] {
        assert!(compile(text, &tree()).is_err(), "{text:?}");
    }
    for part in [
        "(", "-", "delta(", "window(", "[", "not ", "a.", "rpm + ", "sqrt(",
    ] {
        for times in [100, 4_000 / part.len(), 20_000] {
            assert!(compile(&part.repeat(times), &tree()).is_err());
        }
    }
    let nested = |times: usize| format!("{}rpm{}", "delta(".repeat(times), ")".repeat(times));
    assert!(compile(&nested(500), &tree()).is_err());
    assert!(compile(&nested(100), &tree()).is_err());
    assert!(compile(&nested(25), &tree()).is_ok());
    let sum = |terms: usize| vec!["rpm"; terms].join(" + ");
    assert!(compile(&sum(50), &tree()).is_ok());
    assert!(compile(&sum(600), &tree()).is_err());
}

#[test]
fn an_expression_can_read_no_component() {
    for text in [
        "sine(1.0, 2.0)",
        "random()",
        "now()",
        "1.0",
        "window(random(), 4)",
    ] {
        assert!(compiled(text).inputs.is_empty(), "{text}");
    }
}

#[test]
fn text_can_have_comments_and_lines() {
    assert_eq!(numbers("rpm * 2.0 # doubled", &[4.0]), [8.0]);
    assert_eq!(numbers("(rpm\n  + 1.0)", &[4.0]), [5.0]);
}

#[test]
fn a_result_is_what_a_component_can_hold() {
    for (text, ty) in [
        ("rpm", Ty::F64),
        ("omega_b", array(&[3])),
        ("cube", array(&[2, 2, 2])),
        ("rpm > 2", Ty::BOOL),
        ("safe", Ty::BOOL),
        ("cov @ attitude", array(&[2])),
        ("window(rpm, 5)", array(&[5])),
        ("window(omega_b, 5)", array(&[5, 3])),
        ("fft(window(rpm, 64))", array(&[33])),
        ("fft(cov)", array(&[2, 3])),
        ("[rpm, 1.0]", array(&[2])),
    ] {
        assert_eq!(compiled(text).output, ty, "{text}");
    }
    let (_, message) = refused("(rpm, rpm)");
    assert!(message.contains("a channel holds"), "{message}");
}

#[test]
fn delta_is_the_change_since_the_last_sample() {
    assert_eq!(numbers("delta(rpm)", &[5.0, 7.0, 4.0]), [0.0, 2.0, -3.0]);
    // Each call remembers for itself.
    assert_eq!(
        numbers("delta(delta(rpm)) + delta(rpm) * 100.0", &[1.0, 2.0, 5.0]),
        [0.0, 101.0, 302.0]
    );
}

#[test]
fn a_window_is_oldest_first_and_starts_empty() {
    assert_eq!(
        series("window(rpm, 3)", &[1.0, 2.0, 3.0, 4.0]),
        [
            [0.0, 0.0, 1.0],
            [0.0, 1.0, 2.0],
            [1.0, 2.0, 3.0],
            [2.0, 3.0, 4.0]
        ]
    );
    assert_eq!(numbers("mean(rpm, 2)", &[4.0, 6.0, 8.0]), [2.0, 5.0, 7.0]);
    let samples = [[(0, &[1.0, 2.0, 3.0][..])], [(1, &[4.0, 5.0, 6.0][..])]];
    let found = steps("window(omega_b, 2)", &[(0, &samples[0]), (1, &samples[1])]);
    assert_eq!(
        found,
        [
            [0.0, 0.0, 0.0, 1.0, 2.0, 3.0],
            [1.0, 2.0, 3.0, 4.0, 5.0, 6.0]
        ]
    );
}

/// Finding the type of a part, as `window` and `sum` need, must work whether or
/// not that part is what calls a node.
#[test]
fn nodes_work_beside_and_inside_what_has_state() {
    let samples = [1.0, 3.0, 6.0];
    for text in [
        "sum(window(delta(rpm), 2)) + delta(rpm) * 100.0",
        "delta(rpm) * 100.0 + sum(window(delta(rpm), 2))",
    ] {
        assert_eq!(numbers(text, &samples), [0.0, 202.0, 305.0], "{text}");
        let program = compiled(text);
        assert!(program.remembers && program.state.is_some() && program.memory.is_some());
    }
    assert_eq!(
        numbers("delta(sum(window(rpm, 2)))", &samples),
        [0.0, 3.0, 5.0]
    );
    // Only the branch that is taken advances, as for any other call.
    assert_eq!(
        numbers("delta(rpm) if rpm > 2.0 else -1.0", &[3.0, 1.0, 9.0]),
        [0.0, -1.0, 6.0]
    );
}

#[test]
fn deltat_is_the_time_between_samples_of_its_component() {
    // `rpm` keeps a sample for two steps, which is no new interval.
    let found = steps(
        "adcs.rate + deltat(rpm)",
        &[
            (10, &[(10, &[0.0]), (1_000_000, &[1.0])]),
            (20, &[(20, &[0.0]), (3_500_000, &[1.0])]),
            (30, &[(30, &[0.0]), (3_500_000, &[1.0])]),
            (40, &[(40, &[0.0]), (4_000_000, &[1.0])]),
        ],
    );
    assert_eq!(found, [[0.0], [2.5], [2.5], [0.5]]);
}

#[test]
fn a_spectrum_is_the_magnitudes_of_a_fourier_transform() {
    for size in [2, 4, 8, 64, 256] {
        let samples: Vec<f64> = (0..size)
            .map(|i| f64::from(i * 7919 % 101) / 10.0 - 3.0 + (f64::from(i) * 0.7).sin())
            .collect();
        let found = series(&format!("fft(window(rpm, {size}))"), &samples);
        let bins = (0..=size / 2).map(|k| {
            let (mut re, mut im) = (0.0, 0.0);
            for (i, sample) in samples.iter().enumerate() {
                let turns = f64::from(k) * i as f64 / f64::from(size);
                let angle = -std::f64::consts::TAU * turns.fract();
                re += sample * angle.cos();
                im += sample * angle.sin();
            }
            f64::hypot(re, im)
        });
        let wanted: Vec<f64> = bins.collect();
        assert_close(found.last().unwrap(), &wanted, &format!("{size}"));
    }
    let rows = [(0, &[1.0, 1.0, 1.0, 1.0, 1.0, 0.0, -1.0, 0.0][..])];
    let found = steps("fft(cov)", &[(0, &rows)]);
    assert_close(&found[0], &[4.0, 0.0, 0.0, 0.0, 2.0, 0.0], "rows");
}

#[test]
fn arrays_reduce_to_numbers() {
    let cov = [(0, &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0][..])];
    assert_eq!(steps("sum(cov)", &[(0, &cov)]), [[36.0]]);
    assert_eq!(steps("mean(cov)", &[(0, &cov)]), [[4.5]]);
    let omega = [(0, &[1.0, 2.0, 6.0][..])];
    assert_eq!(
        steps("sum(omega_b) + mean(omega_b)", &[(0, &omega)]),
        [[12.0]]
    );
}

#[test]
fn waves_follow_the_clock() {
    let quarter = |text: &str| -> Vec<f64> {
        let samples = [(0, &[0.0][..])];
        let at = |i: i64| (1_700_000_000_000_000 + i * 125_000, &samples[..]);
        let all: Vec<_> = (0..8).map(at).collect();
        steps(text, &all)
            .into_iter()
            .map(|value| value[0])
            .collect()
    };
    // Eight steps are one cycle.
    let angle = |i: i32| f64::from(i) * std::f64::consts::FRAC_PI_4;
    let sine: Vec<f64> = (0..8).map(|i| 3.0 * angle(i).sin()).collect();
    let cosine: Vec<f64> = (0..8).map(|i| 3.0 * angle(i).cos()).collect();
    assert_close(&quarter("rpm + sine(1.0, 3.0)"), &sine, "sine");
    assert_close(&quarter("rpm + cosine(1.0, 3.0)"), &cosine, "cosine");
    assert_eq!(
        quarter("rpm + square(1.0, 3.0)"),
        [3.0, 3.0, 3.0, 3.0, 3.0, -3.0, -3.0, -3.0]
    );
    assert_eq!(
        quarter("rpm + sawtooth(1.0, 4.0)"),
        [-4.0, -3.0, -2.0, -1.0, 0.0, 1.0, 2.0, 3.0]
    );
    assert_eq!(quarter("rpm + now().seconds()")[1], 1_700_000_000.125);
}

#[test]
fn the_library_agrees_with_rust() {
    let values: Vec<f64> = vec![
        0.0, 1e-300, 1e-9, 0.1, 0.249, 0.25, 0.251, 1.0, 5.0, 19.9, 20.1, 300.0, 709.9, -0.1, -0.3,
        -4.0, -30.0,
    ];
    type Same = fn(f64) -> f64;
    let functions: [(&str, Same); 4] = [
        ("sinh(rpm)", f64::sinh),
        ("cosh(rpm)", f64::cosh),
        ("tanh(rpm)", f64::tanh),
        ("lerp(rpm, 10.0, 0.25)", |x| x + (10.0 - x) * 0.25),
    ];
    for (text, function) in functions {
        for (x, found) in values.iter().zip(numbers(text, &values)) {
            let wanted = function(*x);
            let error = (found - wanted).abs() / wanted.abs().max(f64::MIN_POSITIVE);
            assert!(
                found == wanted || error < 2e-15,
                "{text} at {x}: {found} != {wanted}"
            );
        }
    }
    let signs = numbers("sign(rpm)", &[-2.0, 0.0, 3.0, f64::NAN]);
    assert_eq!(signs[..3], [-1.0, 0.0, 1.0]);
    assert!(signs[3].is_nan());
}

#[test]
fn random_numbers_are_drawn_once_for_each_call() {
    let found = series("[random(), random()] + rpm * 0.0", &[0.0, 0.0]);
    let mut all: Vec<f64> = found.concat();
    assert!(all.iter().all(|x| (0.0..1.0).contains(x)), "{all:?}");
    all.sort_by(f64::total_cmp);
    all.dedup();
    assert_eq!(all.len(), 4);
}

#[test]
fn only_what_remembers_needs_the_samples_before() {
    let remembers = |text: &str| compiled(text).remembers;
    assert!(!remembers("rpm * 2.0"));
    assert!(!remembers("fft(attitude)"));
    assert!(remembers("fft(window(rpm, 4))"));
    assert!(remembers("rpm + random()"));
    assert!(remembers("delta(rpm)") && remembers("deltat(rpm)"));
}

/// Every function in the table can be called as it says.
#[test]
fn the_table_of_functions_is_true() {
    for function in super::functions::FUNCTIONS {
        let args = function.params.iter().map(|param| match *param {
            "v" if function.name == "diag" => "omega_b",
            "v" => "attitude",
            "m" => "cov",
            "component" => "rpm",
            "n" => "4",
            "a" | "b" if ["dot", "cross", "outer"].contains(&function.name) => "omega_b",
            _ => "rpm",
        });
        let args: Vec<_> = args.collect();
        let call = format!("{}({})", function.name, args.join(", "));
        let text = match args.is_empty() {
            true => format!("[{call}, {call}][usize(rpm)]"),
            false => call,
        };
        compiled(&text);
    }
    for name in super::functions::CONSTANTS {
        compiled(&format!("rpm * {name}"));
    }
}

#[test]
fn many_compiles_outlive_a_compiler() {
    for i in 0..2_500 {
        assert!(compile(&format!("rpm * {i}.0"), &tree()).is_ok());
    }
}

fn offers(text: &str) -> Completions {
    let cursor = text.find('|').expect("a `|` marks the cursor");
    complete(&text.replace('|', ""), cursor, &tree())
}

fn replaced(text: &str) -> Option<String> {
    let offers = offers(text);
    (!offers.items.is_empty()).then_some(offers.prefix)
}

#[test]
fn a_completion_replaces_the_whole_dotted_name() {
    assert_eq!(replaced("|").as_deref(), Some(""));
    assert_eq!(replaced("rpm + |").as_deref(), Some(""));
    assert_eq!(replaced("rpm + adcs.om|").as_deref(), Some("adcs.om"));
    assert_eq!(replaced("rpm + adcs.|").as_deref(), Some("adcs."));
    assert_eq!(
        replaced("sqrt(adcs.om|ega) * (").as_deref(),
        Some("adcs.om")
    );
    // A keyword can be part of a path that is still being typed.
    assert_eq!(replaced("adcs.if|").as_deref(), Some("adcs.if"));
    let Completions { replace, .. } = offers("rpm + adcs.om|");
    assert_eq!((replace.start, replace.end), (6, 13));
}

#[test]
fn nothing_is_offered_where_no_name_can_be() {
    for text in [
        "1.|",
        "12|",
        "\"te|xt\"",
        "rpm # no|",
        "(rpm).|",
        "sqrt(rpm).se|",
    ] {
        assert_eq!(replaced(text), None, "{text}");
    }
}

#[test]
fn a_function_comes_with_its_parentheses() {
    let item = |text: &str, label: &str| {
        let mut items = offers(text).items.into_iter();
        items
            .find(|item| item.label == label)
            .expect("it is offered")
    };
    let sqrt = item("sq|", "sqrt");
    assert_eq!((sqrt.insert.as_str(), sqrt.caret), ("sqrt()", Some(5)));
    assert_eq!(sqrt.kind, CompletionKind::Function);
    let now = item("|", "now");
    assert_eq!((now.insert.as_str(), now.caret), ("now()", None));
    let there = item("sq|(rpm)", "sqrt");
    assert_eq!((there.insert.as_str(), there.caret), ("sqrt", None));
    let omega = item("|", "adcs.omega_b");
    assert_eq!(omega.detail, "Array[f64, 3]");
}

#[test]
fn the_longest_window_fits_in_the_fuel_for_one_sample() {
    let found = series("window(rpm, 65536)", &[1.0, 2.0]);
    let last = found.last().unwrap();
    assert_eq!(last.len(), 65536);
    assert_eq!(last[65533..], [0.0, 1.0, 2.0]);
}
