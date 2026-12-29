//! Tests packs written in Python: their systems beside Rust ones, and how the
//! host handles bad samples, parameters, and modules.

#![cfg(feature = "lang")]

mod common;

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use common::{Imu, Source, lang_fixture_dir, lang_module, metor, open_module, panicked, source};
use metor_fsw_3::coordinator::{EndReason, SystemTable};
use metor_fsw_3::dl::{WASM_TRIPLE, wasm_name};
use metor_fsw_3::metor_proto_wkt::{LogEvent, LogLevel};
use metor_fsw_3::wasm::{Limits, PAGE};
use metor_fsw_3::zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout};
use metor_fsw_3::{
    Adapter, ChannelConfig, ChannelName, Coordinator, CoordinatorConfig, DefCx, Fields, Frame,
    FrameArray, FrameStr, Input, InputConfig, Output, Pack, PackError, PortRef, RunState,
    SystemConfig, Timestamp, system,
};
use metor_lang::manifest::SECTION;
use serde_json::{Value, json};

/// `Mixed` in the fixture's `frames.py`.
#[derive(Frame, IntoBytes, Immutable, KnownLayout, FromBytes, Clone, Copy, Debug, PartialEq)]
#[frame(name = "mixed")]
#[repr(C)]
struct Mixed {
    #[frame(timestamp)]
    timestamp: Timestamp,
    phase: u8,
    _pad: [u8; 3],
    count: i32,
    rate: FrameArray<f64, 3>,
    css: FrameArray<f64, 2>,
    point: Point,
    name: FrameStr<8>,
}

#[derive(Fields, IntoBytes, Immutable, KnownLayout, FromBytes, Clone, Copy, Debug, PartialEq)]
#[repr(C)]
struct Point {
    x: f32,
    on: u8,
    _pad: [u8; 3],
}

const SAFE: u8 = 1;

fn mixed(count: i32) -> Mixed {
    Mixed {
        timestamp: Timestamp(i64::from(count)),
        phase: SAFE,
        _pad: [0; 3],
        count,
        rate: FrameArray([1.0, 2.0, 3.0]),
        css: FrameArray([4.0, 5.0]),
        point: Point {
            x: 6.0,
            on: 1,
            _pad: [0; 3],
        },
        name: FrameStr::truncated("naïve"),
    }
}

/// Publishes one of these frames per cycle.
struct Script(Vec<Mixed>);

#[system]
fn script(#[state] s: &mut Script, mixed: &mut Output<Mixed>) {
    if !s.0.is_empty() {
        let _ = mixed.write(&s.0.remove(0));
    }
}

/// Publishes 100, 200, …, stamped one behind [`source`]'s samples.
#[system]
fn stale(#[state] s: &mut i64, imu: &mut Output<Imu>) {
    *s += 1;
    let _ = imu.write(&Imu {
        timestamp: Timestamp(*s - 1),
        sample: *s as f64 * 100.0,
    });
}

#[derive(Default)]
struct Seen {
    samples: Vec<(i64, f64)>,
    mixed: Vec<Mixed>,
    lines: Vec<LogEvent>,
}

type Shared = Rc<RefCell<Seen>>;

struct Sink(Shared);

#[system]
fn sink(
    #[state] s: &mut Sink,
    imu: &mut Input<Imu>,
    mixed: &mut Input<Mixed>,
    lines: &mut Input<LogEvent>,
) {
    let mut seen = s.0.borrow_mut();
    let samples: Vec<_> = imu
        .drain()
        .flatten()
        .map(|i| (i.timestamp.0, i.sample))
        .collect();
    seen.samples.extend(samples);
    seen.mixed.extend(mixed.drain().flatten().copied());
    seen.lines.extend(lines.drain().flatten());
}

fn module() -> Pack {
    open_module(lang_module(), Limits::default()).expect("the fixture opens")
}

/// Runs `test` with the fixture as a WASM module, and as a shared library if
/// this can build one.
fn each_pack(test: impl Fn(fn() -> Pack)) {
    test(module);
    #[cfg(feature = "lang-native")]
    test(native::library);
}

fn table(pack: Pack, script_frames: Vec<Mixed>, seen: &Shared) -> SystemTable {
    let mut table = SystemTable::new();
    table
        .register("source", source(), Source::default)
        .expect("valid records");
    table
        .register("stale", stale(), || 0)
        .expect("valid records");
    table
        .register("script", script(), move || Script(script_frames.clone()))
        .expect("valid records");
    let seen = seen.clone();
    table
        .register("sink", sink(), move || Sink(seen.clone()))
        .expect("valid records");
    table
        .register_pack("lang", Arc::new(pack))
        .expect("valid records");
    table
}

/// Builds `from -> middle (lang.<ty>) -> sink`.
fn pipeline(ty: &str, from: &[(&str, &str)], params: Value) -> CoordinatorConfig {
    let mut systems: Vec<SystemConfig> = from
        .iter()
        .map(|(system, _)| SystemConfig::new(*system, *system))
        .collect();
    let input = from.first().map(|(_, port)| InputConfig {
        port: (*port).into(),
        from: from
            .iter()
            .map(|(system, port)| PortRef::new(*system, *port))
            .collect(),
    });
    let output = if ty == "echo" { "mixed" } else { "imu" };
    systems.push(SystemConfig {
        inputs: input.into_iter().collect(),
        params,
        ..SystemConfig::new("middle", format!("lang.{ty}"))
    });
    systems.push(SystemConfig {
        inputs: vec![
            InputConfig::new(output, "middle", output),
            InputConfig::new("lines", "middle", "log"),
        ],
        ..SystemConfig::new("sink", "sink")
    });
    CoordinatorConfig {
        systems,
        ..Default::default()
    }
}

fn run(coordinator: &mut Coordinator, cycles: usize) {
    for _ in 0..cycles {
        let next = Timestamp(coordinator.cycle() as i64 + 1);
        coordinator.step(next);
    }
}

/// Runs `config` for `cycles`, and returns what the sink saw.
fn record(config: CoordinatorConfig, pack: Pack, cycles: usize) -> (Coordinator, Shared) {
    let seen = Shared::default();
    let table = table(pack, Vec::new(), &seen);
    let mut coordinator = config.build(&table).expect("the config builds");
    run(&mut coordinator, cycles);
    (coordinator, seen)
}

fn samples(seen: &Shared) -> Vec<f64> {
    seen.borrow().samples.iter().map(|(_, s)| *s).collect()
}

/// The `kind` of every line the sink saw.
fn kinds(seen: &Shared) -> Vec<String> {
    let seen = seen.borrow();
    let fields = seen.lines.iter().flat_map(|line| &line.fields);
    fields
        .filter(|(name, _)| name == "kind")
        .map(|(_, value)| value.to_string())
        .collect()
}

#[test]
fn test_frames_match_their_rust_twins() {
    each_pack(|pack| {
        let pack = pack();
        let cx = DefCx::empty();
        for (ty, input) in [("scale", "imu"), ("echo", "mixed")] {
            let def = pack.def(ty, &cx).expect("a definition");
            let rust = if ty == "echo" {
                Output::<Mixed>::def(&cx, input)
            } else {
                Output::<Imu>::def(&cx, input)
            };
            for port in [&def.inputs[0], &def.outputs[0]] {
                assert!(port.same_record(&rust), "{port:?}\n{rust:?}");
                assert_eq!((&port.name, port.max_len), (&rust.name, rust.max_len));
            }
            assert_eq!(def.outputs[1].name, "log");
        }
    });
}

#[test]
fn test_samples_pass_through() {
    each_pack(|pack| {
        let (coordinator, seen) = record(
            pipeline("scale", &[("source", "imu")], json!({})),
            pack(),
            4,
        );
        // Every frame is stamped with its cycle's time.
        let want = [(1, 2.0), (2, 4.0), (3, 6.0), (4, 8.0)];
        assert_eq!(seen.borrow().samples, want);
        assert_eq!(panicked(&coordinator).len(), 0);
        assert_eq!(kinds(&seen), [""; 0]);
    });
}

/// Each output has its own port, and publishes at its own rate.
#[test]
fn test_several_outputs() {
    each_pack(|pack| {
        let def = pack().def("split", &DefCx::empty()).expect("a definition");
        let ports: Vec<_> = def.outputs.iter().map(|p| (&*p.name, p.depth)).collect();
        assert_eq!(ports[..3], [("same", 1), ("imu", 2), ("mixed", 1)]);
        assert_eq!(ports[3].0, "log");
        let mut config = pipeline("split", &[("source", "imu")], json!({}));
        let [.., middle, sink] = &mut config.systems[..] else {
            panic!("a system and the sink");
        };
        middle.inputs[0].port = "source".into();
        sink.inputs
            .push(InputConfig::new("mixed", "middle", "mixed"));
        let (coordinator, seen) = record(config.clone(), pack(), 4);
        // The third and fourth runs write more than `imu` holds.
        let want = [10.0, 20.0, 21.0, 30.0, 31.0, 40.0, 41.0];
        assert_eq!(samples(&seen), want);
        let mixed: Vec<_> = seen.borrow().mixed.iter().map(|m| m.count).collect();
        assert_eq!(mixed, [2]);
        assert_eq!(panicked(&coordinator).len(), 0);
        assert_eq!(kinds(&seen), ["publish_dropped"; 2]);
        // Two outputs of one frame are still two ports.
        let sink = config.systems.last_mut().expect("the sink");
        sink.inputs[0] = InputConfig::new("imu", "middle", "same");
        let (_, seen) = record(config, pack(), 4);
        assert_eq!(samples(&seen), [1.0, 2.0, 3.0, 4.0]);
    });
}

#[test]
fn test_every_sample_is_read_by_time() {
    each_pack(|pack| {
        // Each reads the samples of two cycles. The ones of `stale` are stamped
        // a cycle early, so its second ties with the first of `source`.
        for (from, want) in [
            (["source", "stale"], [102_102.0, 304_304.0]),
            (["stale", "source"], [120_012.0, 340_034.0]),
        ] {
            let from = from.map(|system| (system, "imu"));
            let config = pipeline("digits", &from, json!({}));
            let (coordinator, seen) = record(config, pack(), 5);
            assert_eq!(samples(&seen), want);
            assert_eq!(panicked(&coordinator).len(), 0);
            assert_eq!(kinds(&seen), [""; 0]);
        }
    });
}

#[test]
fn test_invalid_samples_are_skipped() {
    each_pack(|pack| {
        let mut bad = mixed(2);
        bad.phase = 3;
        let seen = Shared::default();
        let table = table(pack(), vec![mixed(1), bad, mixed(3), mixed(4)], &seen);
        let config = pipeline("digits", &[("script", "mixed")], json!({ "every": 4 }));
        let mut coordinator = config.build(&table).expect("the config builds");
        run(&mut coordinator, 8);
        assert_eq!(samples(&seen), [134.0, 0.0]);
        assert_eq!(kinds(&seen), ["sample"]);
    });
}

#[test]
fn test_unread_samples_wait() {
    each_pack(|pack| {
        let params = json!({ "every": 100, "base": 1.0 });
        let config = pipeline("digits", &[("source", "imu")], params);
        let (coordinator, seen) = record(config, pack(), 200);
        assert_eq!(panicked(&coordinator).len(), 0);
        assert_eq!(kinds(&seen), [""; 0]);
        // The first are kept, and the producer drops what has no room.
        let seen = samples(&seen);
        let kept = (1..100).find(|n| f64::from(n * (n + 1) / 2) == seen[0]);
        assert!(kept.is_some_and(|kept| kept >= 8), "{seen:?}");
        assert!(seen.len() == 2 && seen[1] > 0.0, "{seen:?}");
    });
}

#[test]
fn test_every_field_kind_passes_through() {
    each_pack(|pack| {
        let seen = Shared::default();
        let table = table(pack(), vec![mixed(1), mixed(-2)], &seen);
        let config = pipeline("echo", &[("script", "mixed")], json!({}));
        let mut coordinator = config.build(&table).expect("the config builds");
        run(&mut coordinator, 1);
        assert_eq!(seen.borrow().mixed, [mixed(1)]);
    });
}

#[test]
fn test_required_input_waits() {
    each_pack(|pack| {
        let (coordinator, seen) = record(pipeline("scale", &[], json!({})), pack(), 3);
        assert_eq!(samples(&seen), [0.0; 0]);
        assert_eq!(panicked(&coordinator).len(), 0);
    });
}

#[test]
fn test_optional_input_state_and_output() {
    each_pack(|pack| {
        let (_, seen) = record(
            pipeline("total", &[("source", "imu")], json!({})),
            pack(),
            6,
        );
        // The sums are 1, 3, 6, 10, 15, 21.
        assert_eq!(samples(&seen), [1.0, 3.0, 15.0, 21.0]);
        let (_, seen) = record(pipeline("total", &[], json!({})), pack(), 3);
        assert_eq!(samples(&seen), [0.0; 0]);
    });
}

#[test]
fn test_newest_producer_wins() {
    each_pack(|pack| {
        for from in [["source", "stale"], ["stale", "source"]] {
            let from = from.map(|system| (system, "imu"));
            let (_, seen) = record(pipeline("scale", &from, json!({})), pack(), 3);
            assert_eq!(samples(&seen), [2.0, 4.0, 6.0]);
        }
    });
}

#[test]
fn test_invalid_sample_keeps_the_last_one() {
    each_pack(|pack| {
        let mut bad_phase = mixed(2);
        bad_phase.phase = 3;
        let mut bad_bool = mixed(3);
        bad_bool.point.on = 2;
        let seen = Shared::default();
        let table = table(pack(), vec![mixed(1), bad_phase, bad_bool, mixed(4)], &seen);
        let config = pipeline("relay", &[("script", "mixed")], json!({}));
        let mut coordinator = config.build(&table).expect("the config builds");
        run(&mut coordinator, 5);
        assert_eq!(samples(&seen), [1.0, 1.0, 1.0, 4.0, 4.0]);
        assert_eq!(kinds(&seen), ["sample", "sample"]);
    });
}

#[test]
fn test_params_override_defaults() {
    each_pack(|pack| {
        let sum = |params: Value| {
            let (_, seen) = record(pipeline("configured", &[], params), pack(), 1);
            samples(&seen)[0]
        };
        assert_eq!(sum(json!({ "count": -7 })), -1.0);
        let all = json!({ "count": 1, "phase": "DETUMBLE", "rate": [0.5, 0, 0] });
        assert_eq!(sum(all), 101.5);
        assert_eq!(sum(json!({ "count": 1, "name": "né" })), 3007.0);
    });
}

/// A state's `__init__` takes some of a system's parameters.
#[test]
fn test_params_build_the_state() {
    each_pack(|pack| {
        let from = [("source", "imu")];
        let run = |params: Value| {
            let (_, seen) = record(pipeline("amplify", &from, params), pack(), 3);
            samples(&seen)
        };
        assert_eq!(run(json!({})), [102.0, 204.0, 306.0]);
        let given = json!({ "gain": 10, "runs": 1, "offset": 0.5 });
        assert_eq!(run(given), [210.5, 320.5, 430.5]);

        let table = table(pack(), Vec::new(), &Shared::default());
        for (params, want) in [
            (json!({ "gain": "x" }), "`gain` takes a number"),
            (json!({ "gian": 1.0 }), "gian"),
        ] {
            let error = pipeline("amplify", &from, params).build(&table);
            let error = report(&error.map(drop).expect_err("bad params"));
            assert!(error.contains(want), "{error}");
        }

        let pack = pack();
        let mut systems = pack.descriptor().systems.iter();
        let amplify = systems.find(|s| s.ty == "amplify").expect("a system");
        let state = amplify.state.as_ref().expect("its state takes some");
        assert_eq!((&*state.ty, state.params.len()), ("systems.Gain", 2));
    });
}

#[test]
fn test_states_can_be_generic() {
    each_pack(|pack| {
        let from = [("source", "imu")];
        for (system, want) in [("smooth", [2.5, 1.5, 2.5]), ("smoother", [3.25, 2.75, 2.5])] {
            let config = pipeline(system, &from, json!({ "first": 4.0 }));
            let (_, seen) = record(config, pack(), 3);
            assert_eq!(samples(&seen), want, "{system}");
        }
    });
}

/// The host keeps what the nodes that a system calls remember, and starts it
/// again for each run.
#[test]
fn test_nodes_remember() {
    each_pack(|pack| {
        let pack = || {
            record(
                pipeline("changes", &[("source", "imu")], json!({})),
                pack(),
                3,
            )
            .1
        };
        assert_eq!(samples(&pack()), [0.0, 11.0, 12.0]);
        assert_eq!(samples(&pack()), [0.0, 11.0, 12.0]);
    });
}

/// The host stamps a frame that the system did not.
#[test]
fn test_unstamped_frames_get_the_time() {
    each_pack(|pack| {
        let mut config = pipeline("stamps", &[("source", "imu")], json!({}));
        config.systems.last_mut().expect("the sink").inputs[0] =
            InputConfig::new("imu", "middle", "a");
        let (_, seen) = record(config, pack(), 2);
        let want = [(1, 1.0), (-999, -1.0), (2, 2.0), (-998, -2.0)];
        assert_eq!(seen.borrow().samples, want);
    });
}

#[test]
fn test_bad_params_are_refused() {
    each_pack(|pack| {
        for (params, want) in [
            (json!({}), "missing field `count`"),
            (json!({ "count": 1, "gain": 2 }), "gain"),
            (json!({ "count": 1.5 }), "`count` takes an integer from"),
            (
                json!({ "count": 2147483648_i64 }),
                "`count` takes an integer from",
            ),
            (
                json!({ "count": 1, "phase": "IDEL" }),
                "`phase` takes one of IDLE, SAFE, DETUMBLE, not \"IDEL\"",
            ),
            (
                json!({ "count": 1, "rate": [1, 2] }),
                "`rate` takes a list of 3",
            ),
            (
                json!({ "count": 1, "rate": [1, 2, "3"] }),
                "`rate.2` takes a number",
            ),
            (
                json!({ "count": 1, "name": "12345678" }),
                "`name` takes text of at most 7 bytes, not \"12345678\"",
            ),
            (json!({ "count": 1, "name": 3 }), "`name` takes text"),
            (json!([1]), "`params` takes an object"),
        ] {
            let table = table(pack(), Vec::new(), &Shared::default());
            let error = pipeline("configured", &[], params.clone())
                .build(&table)
                .err()
                .unwrap_or_else(|| panic!("{params} was accepted"));
            let error = report(&error);
            assert!(error.contains(want), "{params}: {error}");
        }
    });
}

#[test]
fn test_descriptor_describes_params() {
    each_pack(|pack| {
        let pack = pack();
        let systems = &pack.descriptor().systems;
        let names: Vec<&str> = systems.iter().map(|s| s.ty.as_str()).collect();
        assert_eq!(
            names,
            [
                "scale",
                "total",
                "configured",
                "relay",
                "echo",
                "divide",
                "spin",
                "chatty",
                "split",
                "digits",
                "amplify",
                "stamps",
                "smooth",
                "smoother",
                "changes",
            ]
        );
        assert_eq!(
            systems[0].doc,
            "Scales each sample.\n\nWaits for the first one."
        );
        assert!(systems[0].params.is_some() && systems[1].params.is_none());
        let schema: Value =
            serde_json::from_str(systems[2].params.as_ref().expect("params").get()).expect("JSON");
        assert_eq!(schema["required"], json!(["count"]));
        let properties = &schema["properties"];
        assert_eq!(properties["count"].get("default"), None);
        assert_eq!(properties["phase"]["default"], "SAFE");
        assert_eq!(
            properties["name"],
            json!({ "type": "string", "maxLength": 7, "default": "imu" })
        );
        assert_eq!(properties["rate"]["default"], json!([1.0, 2.0, 3.0]));
    });
}

fn ended(coordinator: &Coordinator) -> Option<EndReason> {
    let mut states = coordinator.systems().filter(|(name, _)| *name == "middle");
    states.next().and_then(|(_, reason)| reason.cloned())
}

#[test]
fn test_trap_ends_only_the_system() {
    each_pack(|pack| {
        let mut config = pipeline("divide", &[("source", "imu")], json!({}));
        // The source would log a dropped write if the ended system still held it up.
        let lines = &mut config.systems[2].inputs[1];
        lines.from.push(PortRef::new("source", "log"));
        let (coordinator, seen) = record(config, pack(), 40);
        assert_eq!(samples(&seen), [3.0, 6.0]);
        assert_eq!(kinds(&seen), ["trap"]);
        assert_eq!(ended(&coordinator), Some(EndReason::Panicked));
    });
}

#[test]
fn test_endless_loop_runs_out_of_fuel() {
    let limits = Limits {
        fuel: Some(100_000),
        ..Limits::default()
    };
    let config = pipeline("spin", &[("source", "imu")], json!({}));
    let pack = open_module(lang_module(), limits).expect("opens");
    let (coordinator, seen) = record(config, pack, 5);
    assert_eq!(samples(&seen), [1.0, 2.0]);
    assert_eq!(kinds(&seen), ["fuel"]);
    let reason = EndReason::Failed("out of fuel".into());
    assert_eq!(ended(&coordinator), Some(reason));
}

#[test]
fn test_memory_limit_applies() {
    let limits = Limits {
        memory: Some(PAGE),
        ..Limits::default()
    };
    let error = open_module(lang_module(), limits).expect_err("needs more than a page");
    assert!(matches!(error, PackError::Wasm(_)), "{error}");
}

#[test]
fn test_logs_reach_the_log_port() {
    each_pack(|pack| {
        let (coordinator, seen) = record(
            pipeline("chatty", &[("source", "imu")], json!({})),
            pack(),
            6,
        );
        let seen = seen.borrow();
        let line = |message: &str| {
            let mut all = seen.lines.iter().filter(|line| line.message == message);
            all.next().unwrap_or_else(|| panic!("no `{message}`"))
        };
        let fields = |line: &LogEvent| -> Vec<String> {
            let fields = line.fields.iter();
            fields
                .map(|(name, value)| format!("{name}={value}"))
                .collect()
        };
        let every = line("every kind");
        assert_eq!(
            (every.level, every.timestamp),
            (LogLevel::Info, Timestamp(1))
        );
        assert_eq!(every.file.as_deref(), Some("systems.py"));
        let source = include_str!("fixtures/lang-pack/src/systems.py");
        let at = source
            .lines()
            .position(|line| line.contains("log.info(\"every kind"));
        assert_eq!(every.line.map(|line| line as usize - 1), at);
        assert_eq!(
            fields(every),
            [
                "phase=SAFE",
                "n=1",
                "rate=[0.5, -1.0, inf]",
                "on=true",
                "by=test"
            ]
        );
        let matrix = line("a matrix");
        assert_eq!(matrix.level, LogLevel::Debug);
        assert_eq!(
            fields(matrix),
            ["tilt=[[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]"]
        );

        assert_eq!(
            fields(line("text")),
            ["name=naïve", "part=naï", "label=one"]
        );

        assert_eq!(fields(line("naïve is [0.5, -1.0, inf]")), ["text=SAFE/001"]);

        // Lines that fit neither the guest's buffer nor the ring are counted.
        let again = seen.lines.iter().filter(|line| line.message == "again");
        let again = again.count();
        let dropped = fields(line("log lines dropped"));
        assert_eq!(dropped, [format!("dropped={}", 1000 - again)]);
        assert!(again > 100, "{again}");

        // A trap does not lose the lines before it.
        let end = &seen.lines[seen.lines.len() - 2..];
        assert_eq!(end[0].message, "giving up");
        assert_eq!(end[1].fields[0], ("kind".into(), "trap".into()));
        assert_eq!(ended(&coordinator), Some(EndReason::Panicked));
    });
}

/// Replaces the manifest with one `edit` changed.
fn with_manifest(edit: impl FnOnce(&mut Value)) -> Vec<u8> {
    let bytes = lang_module();
    let at = bytes
        .windows(SECTION.len())
        .rposition(|window| window == SECTION.as_bytes())
        .expect("a manifest");
    let mut manifest = serde_json::from_slice(&bytes[at + SECTION.len()..]).expect("JSON");
    edit(&mut manifest);
    let manifest = serde_json::to_vec(&manifest).expect("encodes");
    // A custom section: id 0, its length, its name with a length, its data.
    let mut length = SECTION.len() + 1 + manifest.len();
    let start = section_start(bytes, at);
    let mut out = bytes[..start].to_vec();
    out.push(0);
    while length >= 0x80 {
        out.push(length as u8 | 0x80);
        length >>= 7;
    }
    out.push(length as u8);
    out.push(SECTION.len() as u8);
    out.extend(SECTION.as_bytes());
    out.extend(manifest);
    out
}

/// Finds the section whose name is at `name`, by walking the module.
fn section_start(bytes: &[u8], name: usize) -> usize {
    let mut at = 8;
    loop {
        let start = at;
        at += 1;
        let mut length = 0;
        for shift in (0..).step_by(7) {
            length |= usize::from(bytes[at] & 0x7f) << shift;
            at += 1;
            if bytes[at - 1] < 0x80 {
                break;
            }
        }
        if at + length > name {
            return start;
        }
        at += length;
    }
}

#[test]
fn test_bad_manifests_are_refused() {
    let open = |edit: fn(&mut Value)| open_module(&with_manifest(edit), Limits::default());
    open(|_| ()).expect("the unchanged manifest opens");
    let error = open(|m| m["version"] = json!(99)).expect_err("another version");
    assert!(
        matches!(error, PackError::ManifestMismatch { found: 99, .. }),
        "{error}"
    );
    let error = open(|m| m["functions"] = json!(1)).expect_err("not a list");
    assert!(matches!(error, PackError::Decode), "{error}");
    let edits: [fn(&mut Value); 15] = [
        |m| m["log"]["at"] = json!(100_000),
        |m| m["log"]["size"] = json!(u32::MAX),
        |m| m["log"]["sites"][0]["size"] = json!(0),
        |m| m["log"]["sites"][0]["size"] = json!(12),
        |m| m["log"]["sites"][0]["size"] = json!(8),
        |m| m["functions"][0]["name"] = json!("absent"),
        |m| m["constructors"][0]["name"] = json!("absent"),
        |m| m["functions"][0]["returns"]["Class"]["size"] = json!(8),
        |m| m["functions"][0]["returns"]["Class"]["size"] = json!(17),
        |m| m["functions"][0]["returns"]["Class"]["align"] = json!(4),
        |m| m["functions"][0]["returns_size"] = json!(8),
        |m| m["functions"][8]["params"][2]["size"] = json!(39),
        |m| m["functions"][0]["params"][1]["ty"]["Class"]["fields"] = json!([]),
        |m| m["functions"][2]["defaults_size"] = json!(4),
        // Its type no longer matches.
        |m| m["functions"][2]["params"][1]["ty"] = json!({ "Scalar": "f32" }),
    ];
    for (i, edit) in edits.into_iter().enumerate() {
        let error = open(edit).expect_err("a wrong manifest");
        assert!(matches!(error, PackError::Wasm(_)), "{i}: {error}");
    }
}

/// Records that do not match the manifest end the system, and nothing else.
#[test]
fn test_garbled_log_ends_the_system() {
    let module = with_manifest(|m| {
        let log = &mut m["log"];
        let size = log["size"].as_u64().expect("a size") / 8 * 8;
        for site in log["sites"].as_array_mut().expect("sites") {
            site["size"] = json!(size);
        }
    });
    let pack = open_module(&module, Limits::default()).expect("a possible layout");
    let config = pipeline("chatty", &[("source", "imu")], json!({}));
    let (coordinator, seen) = record(config, pack, 3);
    assert_eq!(samples(&seen), [0.0; 0]);
    assert_eq!(kinds(&seen), ["trap"]);
    assert_eq!(ended(&coordinator), Some(EndReason::Panicked));
}

/// A system written in Python can be a live slot's occupant.
#[test]
fn test_slot_runs_a_python_system() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let path = dir.path().join(wasm_name("lang_pack"));
    std::fs::write(&path, lang_module()).expect("writes");
    run_in_slot(&path, "wasm");
    #[cfg(feature = "lang-native")]
    run_in_slot(&native::reference().artifact(), "dylib");
}

fn run_in_slot(path: &Path, kind: &str) {
    let bytes = std::fs::read(path).expect("reads");
    let cx = DefCx {
        id: "middle",
        ..DefCx::empty()
    };
    let candidate = json!({
        "name": "scale",
        "ty": "scale",
        "params": { "gain": 5.0 },
        "stored": {
            "path": path,
            "hash": blake3::hash(&bytes).to_hex().as_str(),
            "def": module().def("scale", &cx).expect("a definition"),
            "kind": kind,
        },
    });
    let params = json!({ "allow": [candidate], "initial": "scale" });
    let mut config = pipeline("scale", &[("source", "imu")], params);
    let slot = &mut config.systems[1];
    slot.ty = "fsw.dl_slot".into();
    slot.adapter = Some(Adapter::Channel(ChannelConfig {
        name: ChannelName::try_from("mode".to_string()).expect("a short name"),
        start: RunState::Running,
    }));
    let seen = Shared::default();
    let mut table = table(module(), Vec::new(), &seen);
    metor_fsw_3::builtins::register_builtins(&mut table).expect("valid records");
    let mut coordinator = config.build(&table).expect("the slot builds");
    run(&mut coordinator, 3);
    assert_eq!(samples(&seen), [5.0, 10.0, 15.0]);
}

fn pack_dev(root: &Path) -> std::process::Output {
    let mut metor = metor();
    metor.args(["pack", "dev"]).current_dir(root);
    metor.output().expect("metor runs")
}

fn stderr(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// Copies the fixture's project to a temporary directory.
fn project() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("a temp dir");
    copy_project(dir.path());
    dir
}

fn copy_project(to: &Path) {
    std::fs::create_dir_all(to.join("src")).expect("creates");
    for name in ["pyproject.toml", "src/frames.py", "src/systems.py"] {
        std::fs::copy(lang_fixture_dir().join(name), to.join(name)).expect("copies");
    }
}

/// Adds to a project's `[tool.metor.pack]`, which its `pyproject.toml` ends with.
fn configure(root: &Path, lines: &str) {
    let path = root.join("pyproject.toml");
    let text = std::fs::read_to_string(&path).expect("reads");
    std::fs::write(&path, format!("{text}\n{lines}")).expect("writes");
}

#[test]
fn test_pack_dev_installs_module() {
    let project = project();
    let output = pack_dev(project.path());
    assert!(output.status.success(), "{}", stderr(&output));
    let module = project.path().join(".metor/lang_pack");
    let library = module
        .join("_libs")
        .join(WASM_TRIPLE)
        .join(wasm_name("lang_pack"));
    assert!(library.is_file(), "{}", library.display());
    let stub = std::fs::read_to_string(module.join("__init__.py")).expect("reads");
    assert_eq!(stub, include_str!("golden/lang_pack.py"));
}

/// `metor run` and `metor build` build the packs a target's project names, and
/// a built deployment runs without their source.
#[test]
fn test_target_builds_and_runs_the_pack() {
    build_and_run(&project());
}

fn build_and_run(project: &tempfile::TempDir) {
    let app = project.path().join("app");
    std::fs::create_dir(&app).expect("creates");
    let sources = "[tool.uv.sources]\nlang-pack = { path = \"..\" }\n";
    std::fs::write(app.join("pyproject.toml"), sources).expect("writes");
    let target = "from lang_pack import Amplify, Configured, Gain, Scale, Split, Total\n\
                  from metor_config import Target\n\n\
                  fsw = Target(cycle_rate=1000.0)\n\
                  first = fsw.add(\"first\", Configured(count=2, phase=\"IDLE\"))\n\
                  scale = fsw.add(\"scale\", Scale(imu=first.imu, gain=3.0))\n\
                  split = fsw.add(\"split\", Split(source=scale.imu))\n\
                  loud = fsw.add(\"loud\", Amplify(Gain(gain=4.0), imu=split.same))\n\
                  quiet = fsw.add(\"quiet\", Amplify(imu=loud.imu, offset=1.0))\n\
                  fsw.add(\"total\", Total(imu=quiet.imu))\n";
    std::fs::write(app.join("target.py"), target).expect("writes");
    let run = |args: &[&str]| {
        let output = metor().args(args).current_dir(&app).output();
        let output = output.expect("metor runs");
        assert!(output.status.success(), "{}", stderr(&output));
    };
    run(&["run", "target.py", "--cycles", "3"]);
    run(&["build", "target.py", "-o", "deploy.json"]);
    std::fs::remove_dir_all(project.path().join("src")).expect("removes");
    run(&["run", "deploy.json", "--cycles", "3"]);
}

#[test]
fn test_pack_dev_reports_errors() {
    let project = project();
    let source = project.path().join("src");
    std::fs::write(source.join("bad.py"), "def f() -> i32:\n    return 1.5\n").expect("writes");
    let output = pack_dev(project.path());
    let text = stderr(&output);
    assert!(!output.status.success(), "{text}");
    assert!(
        text.contains("bad.py:2:12") && text.contains("M0414"),
        "{text}"
    );
    assert!(!project.path().join(".metor/lang_pack/_libs").exists());

    let input = "from metor.fsw import system\n\n@system\ndef f(x: f64) -> None:\n    pass\n";
    std::fs::write(source.join("bad.py"), input).expect("writes");
    let text = stderr(&pack_dev(project.path()));
    assert!(
        text.contains("bad.py:4:7") && text.contains("follow a `*`"),
        "{text}"
    );

    for name in ["bad.py", "systems.py"] {
        std::fs::remove_file(source.join(name)).expect("removes");
    }
    let text = stderr(&pack_dev(project.path()));
    assert!(text.contains("M0415"), "{text}");
}

/// Joins an error's message with those of its causes.
fn report(error: &dyn std::error::Error) -> String {
    let causes = std::iter::successors(Some(error), |error| error.source());
    causes.map(|error| format!("{error}\n")).collect()
}

/// `fn half(x: f64) -> f64`, as a library that a pack can link if it has an
/// empty symbol table, which it needs even with nothing to relocate.
fn half_library(symbols: &str) -> Vec<u8> {
    let text = format!(
        "(module
            (func (export \"half\") (param f64) (result f64)
                (f64.mul (local.get 0) (f64.const 0.5)))
            {symbols})"
    );
    wat::parse_str(text).expect("valid wat")
}

#[test]
fn test_pack_dev_links_libraries() {
    let project = project();
    let root = project.path();
    configure(root, "[tool.metor.pack.libraries]\nmine = \"mine.wasm\"\n");
    let source = "from metor.fsw import system\n\
                  @extern(\"mine.half\")\n\
                  def half(x: f64) -> f64: ...\n\n\
                  @system\n\
                  def halves(now: Timestamp, *, x: f64 = 1.0) -> None:\n    log.info(\"half\", x=half(x))\n";
    std::fs::write(root.join("src/halves.py"), source).expect("writes");

    let text = stderr(&pack_dev(root));
    assert!(text.contains("mine.wasm"), "{text}");

    std::fs::write(
        root.join("mine.wasm"),
        half_library("(@custom \"linking\" \"\\02\\08\\01\\00\")"),
    )
    .expect("writes");
    let output = pack_dev(root);
    assert!(output.status.success(), "{}", stderr(&output));

    // Stripped.
    std::fs::write(root.join("mine.wasm"), half_library("")).expect("writes");
    let text = stderr(&pack_dev(root));
    assert!(
        text.contains("M0417") && text.contains("--emit-relocs"),
        "{text}"
    );
}

/// Without LLVM, asking for machine code is an error that says what to do.
#[cfg(not(feature = "lang-native"))]
#[test]
fn test_native_needs_llvm() {
    let project = project();
    configure(project.path(), "native = true\n");
    let text = stderr(&pack_dev(project.path()));
    assert!(
        text.contains("M0418") && text.contains("lang-native"),
        "{text}"
    );
}

/// Packs compiled to machine code. The tests above also run with one.
#[cfg(feature = "lang-native")]
mod native {
    use std::path::PathBuf;
    use std::sync::LazyLock;

    use metor_fsw_3::dl::{PackRef, cdylib_name, triple};

    use super::*;

    fn staged(root: &Path) -> PackRef {
        let libs = root.join(".metor/lang_pack/_libs");
        PackRef::dylib("lang".into(), "lang_pack".into(), libs)
    }

    /// The fixture's library, built once. It has to outlive the tests, because
    /// a loaded library stays loaded. nextest runs each test in a process, so
    /// they take turns to build it.
    pub fn reference() -> &'static PackRef {
        static BUILT: LazyLock<PackRef> = LazyLock::new(|| {
            let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("lang-native");
            let lock = std::fs::File::create(root.with_extension("lock")).expect("creates");
            lock.lock().expect("locks");
            copy_project(&root);
            configure(&root, "native = true\n");
            let output = pack_dev(&root);
            assert!(output.status.success(), "{}", stderr(&output));
            staged(&root)
        });
        &BUILT
    }

    pub fn library() -> Pack {
        let pack = reference().open().expect("the library opens");
        assert!(matches!(&pack, Pack::Lang(pack) if format!("{pack:?}").contains("native: true")));
        pack
    }

    #[test]
    fn test_target_runs_either_form() {
        let project = project();
        configure(project.path(), "native = true\n");
        build_and_run(&project);
        let module = project.path().join(".metor/lang_pack");
        let stub = std::fs::read_to_string(module.join("__init__.py")).expect("reads");
        assert!(stub.contains("wasm=True") && !stub.contains("native=False"));
        let library = module.join("_libs").join(triple());
        assert!(library.join(cdylib_name("lang_pack")).is_file());
        assert_eq!(std::fs::read_dir(&library).expect("a directory").count(), 1);
    }

    fn library_crate(root: &Path, name: &str, source: &str) {
        let dir = root.join(name);
        std::fs::create_dir_all(dir.join("src")).expect("creates");
        let manifest =
            format!("[package]\nname = \"{name}\"\nedition = \"2024\"\n[lib]\n[workspace]\n");
        std::fs::write(dir.join("Cargo.toml"), manifest).expect("writes");
        std::fs::write(dir.join("src/lib.rs"), source).expect("writes");
    }

    /// Two crates, each with its own copy of `std`, and nox's kernels.
    #[test]
    fn test_libraries_are_built_from_their_crates() {
        let project = project();
        let root = project.path();
        configure(
            root,
            "native = true\n\n[tool.metor.pack.libraries]\n\
             one = { crate = \"one\" }\ntwo = { crate = \"two\" }\n",
        );
        library_crate(
            root,
            "one",
            "#[unsafe(no_mangle)]\npub extern \"C\" fn root(x: f64) -> f64 { x.sqrt() }\n",
        );
        library_crate(
            root,
            "two",
            "#[unsafe(no_mangle)]\npub unsafe extern \"C\" fn middle(xs: *const f64, len: usize) -> f64 {
                let mut all = [0.0; 8];
                all[..len].copy_from_slice(unsafe { std::slice::from_raw_parts(xs, len) });
                all[..len].sort_by(f64::total_cmp);
                all[len / 2]
            }\n",
        );
        let source = "
from typing import Literal
from frames import Imu
from metor.fsw import system

@extern(\"one.root\")
def root(x: f64) -> f64: ...

@extern(\"two.middle\")
def middle(xs: Slice[f64]) -> f64: ...

@system
def mixes(now: Timestamp, *, imu: Imu) -> Imu | None:
    xs: FixedList[f64, Literal[8]] = FixedList()
    xs.append(imu.sample)
    xs.append(9.0)
    xs.append(4.0)
    m = inverse(diag(vec3(4.0, 1.0, 1.0)))
    if m is None:
        return None
    return Imu(sample=root(middle(xs)) + m[0, 0])
";
        std::fs::write(root.join("src/mixes.py"), source).expect("writes");
        let output = pack_dev(root);
        assert!(output.status.success(), "{}", stderr(&output));
        let library = staged(root);
        let module = std::fs::read(
            PackRef {
                kind: metor_fsw_3::dl::PackKind::Wasm(Limits::default()),
                ..library.clone()
            }
            .artifact(),
        )
        .expect("reads");
        for pack in [
            open_module(&module, Limits::default()).expect("the module opens"),
            library.open().expect("the library opens"),
        ] {
            let config = pipeline("mixes", &[("source", "imu")], json!({}));
            let (_, seen) = record(config, pack, 5);
            let want = [2.25, 2.25, 2.25, 2.25, 5_f64.sqrt() + 0.25];
            assert_eq!(samples(&seen), want);
        }
        // It stays loaded, so its file has to stay too.
        let _ = project.keep();
    }

    /// A library that is only a module has no machine code to link.
    #[test]
    fn test_native_needs_the_crate() {
        let project = project();
        let root = project.path();
        configure(
            root,
            "native = true\n[tool.metor.pack.libraries]\nmine = \"mine.wasm\"\n",
        );
        let symbols = "(@custom \"linking\" \"\\02\\08\\01\\00\")";
        std::fs::write(root.join("mine.wasm"), half_library(symbols)).expect("writes");
        let source = "from metor.fsw import system\n\
                  @extern(\"mine.half\")\n\
                      def half(x: f64) -> f64: ...\n\n\
                      @system\n\
                      def halves(now: Timestamp, *, x: f64 = 1.0) -> None:\n    log.info(\"half\", x=half(x))\n";
        std::fs::write(root.join("src/halves.py"), source).expect("writes");
        let text = stderr(&pack_dev(root));
        assert!(text.contains("M0417") && text.contains("crate ="), "{text}");
    }

    #[test]
    fn test_missing_linker_is_reported() {
        let project = project();
        configure(project.path(), "native = true\n");
        for (linker, want) in [
            ("/nonexistent/cc", "running the linker"),
            ("false", "did not link"),
        ] {
            let mut metor = metor();
            metor
                .args(["pack", "dev"])
                .current_dir(project.path())
                .env("CC", linker);
            let text = stderr(&metor.output().expect("metor runs"));
            assert!(text.contains("M0419") && text.contains(want), "{text}");
        }
    }
}
