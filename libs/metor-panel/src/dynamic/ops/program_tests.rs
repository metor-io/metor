//! Runtime tests for compiled expressions.

use std::sync::Arc;
use std::time::Duration;

use metor_db::{ComponentSchema, DB};
use metor_proto::types::{ComponentId, PrimType, Timestamp};

use super::program::{self, Compiled, DEFAULT_FUEL};
use crate::dynamic::node::{Node, NodeReader};
use crate::dynamic::ops;
use crate::dynamic::resolver::DbResolver;

/// A db holding the components a test's expression names.
pub(super) struct Bench {
    pub(super) db: DB,
    _temp: tempfile::TempDir,
}

impl Bench {
    pub(super) fn new(components: &[(&str, PrimType, &[usize])]) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let db = DB::create(temp.path().join("db")).unwrap();
        for (name, prim, dim) in components {
            let id = ComponentId::new(name);
            db.with_state_mut(|state| {
                state.insert_component(id, ComponentSchema::new(*prim, *dim), &db.path)
            })
            .unwrap();
            let mut metadata = metor_proto_wkt::ComponentMetadata {
                component_id: id,
                name: (*name).to_string(),
                metadata: Default::default(),
            };
            use metor_proto_wkt::MetadataExt;
            metadata.set("source", "test");
            db.with_state_mut(|state| state.set_component_metadata(metadata, &db.path))
                .unwrap();
        }
        Bench { db, _temp: temp }
    }

    pub(super) fn id(&self, name: &str) -> ComponentId {
        ComponentId::new(name)
    }

    pub(super) fn push(&self, name: &str, ts: i64, values: &[f64]) {
        let component = self
            .db
            .with_state(|s| s.get_component(self.id(name)).cloned())
            .unwrap();
        let prim = component.schema.prim_type;
        let mut bytes = Vec::new();
        for v in values {
            crate::dynamic::tensor::write_f64_as(&mut bytes, prim, *v);
        }
        component.push_buf(Timestamp(ts), &bytes).unwrap();
        // Seeds and replays read storage, which the db's persist thread
        // fills off this one, so a sample is history once it lands there.
        for _ in 0..2000 {
            if component
                .time_series
                .latest()
                .is_some_and(|latest| latest.timestamp() >= Timestamp(ts))
            {
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        panic!("{name} never persisted its sample at {ts}");
    }

    pub(super) fn source(&self, name: &str) -> Arc<Node> {
        ops::db_source::from_db(&self.db, self.id(name)).unwrap()
    }

    pub(super) fn compile(&self, text: &str) -> Arc<Compiled> {
        let resolver = DbResolver::snapshot(&self.db);
        match Compiled::expression(text, &resolver) {
            Ok(compiled) => Arc::new(compiled),
            Err(diags) => panic!("expected {text:?} to compile, got:\n{diags}"),
        }
    }
}

/// Start watching a node.
///
/// Always before the samples are pushed: a disruptor reader begins at the
/// current write position, so one made afterwards never sees what it missed.
pub(super) fn watch(node: &Node) -> NodeReader {
    node.subscribe()
}

/// Read `count` scalars off a watched node, giving up rather than hanging.
pub(super) async fn take(reader: &mut NodeReader, count: usize) -> Vec<f64> {
    let mut out = Vec::with_capacity(count);
    for _ in 0..300 {
        while let Some(grant) = reader.try_next() {
            for (_, value) in grant.samples() {
                out.push(f64::from_le_bytes(value.try_into().unwrap()));
            }
        }
        if out.len() >= count {
            out.truncate(count);
            return out;
        }
        settle().await;
    }
    panic!("expected {count} samples, saw {}: {out:?}", out.len());
}

/// Let the spawned tasks run. Nothing here is timing-dependent — this is only
/// how a test yields to the nodes it is driving.
pub(super) async fn settle() {
    stellarator::sleep(Duration::from_millis(5)).await;
}

/// Start an expression over inputs that have said nothing yet.
pub(super) fn wire(bench: &Bench, compiled: &Arc<Compiled>) -> program::Evaluator {
    let inputs = compiled.program.inputs.iter();
    let sources = inputs.map(|input| program::InputSource::live(bench.source(&input.path)));
    program::spawn(compiled, sources.collect(), DEFAULT_FUEL).unwrap()
}

/// Start an expression as the panel does, from what its inputs last said.
fn wire_seeded(bench: &Bench, compiled: &Arc<Compiled>) -> program::Evaluator {
    let inputs = compiled.program.inputs.iter();
    let sources = inputs.map(|input| program::InputSource {
        node: bench.source(&input.path),
        seed: program::latest_sample(&bench.db, input.id),
    });
    program::spawn(compiled, sources.collect(), DEFAULT_FUEL).unwrap()
}

/// Wait for an expression to stop, and say why.
async fn fault(evaluator: &program::Evaluator) -> String {
    for _ in 0..200 {
        if let Some(fault) = evaluator.health.fault() {
            return fault;
        }
        settle().await;
    }
    panic!("the expression never faulted");
}

#[stellarator::test]
async fn an_expression_publishes_what_it_computes() {
    let bench = Bench::new(&[("wheels.rpm", PrimType::F64, &[])]);
    let compiled = bench.compile("wheels.rpm * 2.0 + 1.0");
    let evaluator = wire(&bench, &compiled);
    let mut out = watch(&evaluator.node);

    for step in 0..4 {
        bench.push("wheels.rpm", step + 1, &[f64::from(step as i32)]);
    }
    assert_eq!(take(&mut out, 4).await, vec![1.0, 3.0, 5.0, 7.0]);
    assert_eq!(evaluator.health.fault(), None);
}

/// A component's own element type is not the language's. Everything numeric
/// reads as `f64`, which is what lets one expression span an `f32` channel
/// and an `i32` counter without saying so.
#[stellarator::test]
async fn narrower_components_widen_on_the_way_in() {
    let bench = Bench::new(&[
        ("sensor.temp", PrimType::F32, &[]),
        ("counter.ticks", PrimType::I32, &[]),
    ]);
    let compiled = bench.compile("sensor.temp + counter.ticks");
    let evaluator = wire(&bench, &compiled);
    let mut out = watch(&evaluator.node);

    bench.push("counter.ticks", 1, &[10.0]);
    settle().await;
    bench.push("sensor.temp", 2, &[0.5]);
    assert_eq!(take(&mut out, 1).await, vec![10.5]);
}

/// The run rule: fire on the first input, read the latest of the rest, and
/// skip the cycle while anything else has never published.
#[stellarator::test]
async fn an_expression_fires_on_its_first_input_and_holds_the_rest() {
    let bench = Bench::new(&[
        ("adcs.rate", PrimType::F64, &[]),
        ("wheels.rpm", PrimType::F64, &[]),
    ]);
    let compiled = bench.compile("adcs.rate * 100.0 + wheels.rpm");
    let evaluator = wire(&bench, &compiled);
    let mut out = watch(&evaluator.node);

    // `wheels.rpm` has never published, so these are skipped rather than
    // evaluated against a zero nobody wrote.
    bench.push("adcs.rate", 1, &[1.0]);
    bench.push("adcs.rate", 2, &[2.0]);
    settle().await;

    bench.push("wheels.rpm", 3, &[7.0]);
    settle().await;
    bench.push("adcs.rate", 4, &[3.0]);
    bench.push("adcs.rate", 5, &[4.0]);
    // Zero-order hold: one rpm sample serves both rate samples.
    assert_eq!(take(&mut out, 2).await, vec![307.0, 407.0]);

    bench.push("wheels.rpm", 6, &[9.0]);
    settle().await;
    bench.push("adcs.rate", 7, &[5.0]);
    assert_eq!(take(&mut out, 1).await, vec![509.0]);
}

/// A result keeps the type it has, unlike an input.
#[stellarator::test]
async fn a_result_has_the_type_it_computes() {
    for (text, prim, bytes) in [
        ("rpm > 2.0", PrimType::Bool, &[1u8][..]),
        ("i64(rpm) - 5", PrimType::I64, &(-2i64).to_le_bytes()),
        ("i32(rpm)", PrimType::I32, &3i32.to_le_bytes()),
        ("i16(rpm) - 5", PrimType::I16, &(-2i16).to_le_bytes()),
        ("u8(rpm)", PrimType::U8, &[3]),
        ("f32(rpm)", PrimType::F32, &3f32.to_le_bytes()),
        (
            "now() if rpm > 0.0 else now()",
            PrimType::I64,
            &7i64.to_le_bytes(),
        ),
    ] {
        let bench = Bench::new(&[("wheels.rpm", PrimType::F64, &[])]);
        let evaluator = wire(&bench, &bench.compile(text));
        assert_eq!(
            evaluator.node.schema(),
            &ComponentSchema::new(prim, &[][..]),
            "{text}"
        );
        let mut out = watch(&evaluator.node);
        bench.push("wheels.rpm", 7, &[3.0]);
        let grant = out.next().await;
        assert_eq!(grant.sample_at(0).1, bytes, "{text}");
    }
}

/// What an expression computes is a node like any other, so publishing it is
/// the existing `persist` and nothing new.
#[stellarator::test]
async fn a_result_persists_as_a_real_component() {
    let bench = Bench::new(&[("wheels.rpm", PrimType::F64, &[])]);
    let running = wire(&bench, &bench.compile("wheels.rpm * 2.0"));
    let published =
        ops::persist::persist(&bench.db, "doubled".to_string(), running.node.clone()).unwrap();
    let mut out = watch(&published);

    bench.push("wheels.rpm", 1, &[21.0]);
    assert_eq!(take(&mut out, 1).await, vec![42.0]);
    let component = bench.id("doubled");
    assert!(
        bench
            .db
            .with_state(|s| s.get_component(component).is_some())
    );
}

/// Too much work burns the grant and the expression parks — it does not stall
/// the panel, and it does not take anything else down with it.
#[stellarator::test]
async fn too_much_work_parks_the_expression() {
    let bench = Bench::new(&[("wheels.rpm", PrimType::F64, &[])]);
    let compiled = bench.compile("mean(wheels.rpm, 1000)");
    let source = program::InputSource::live(bench.source("wheels.rpm"));
    let evaluator = program::spawn(&compiled, vec![source], 1_000).unwrap();
    bench.push("wheels.rpm", 1, &[1.0]);
    let fault = fault(&evaluator).await;
    assert!(fault.contains("fuel"), "{fault}");

    // Its inputs keep being read, so nothing upstream backs up behind it.
    for step in 2..40 {
        bench.push("wheels.rpm", step, &[1.0]);
    }
    settle().await;
}

/// With no input to say when, an expression makes evenly spaced samples of its
/// own, stamped with the time that its waves were computed for.
#[stellarator::test]
async fn an_expression_without_inputs_runs_on_a_clock() {
    let bench = Bench::new(&[]);
    let start = Timestamp::now();
    let evaluator = wire(&bench, &bench.compile("sine(1.0, 3.0)"));
    let mut reader = watch(&evaluator.node);
    let mut found: Vec<(i64, f64)> = Vec::new();
    while found.len() < 10 {
        for (at, value) in reader.next().await.samples() {
            found.push((at.0, f64::from_le_bytes(value.try_into().unwrap())));
        }
    }
    for (at, value) in &found {
        let cycle = at.rem_euclid(1_000_000) as f64 / 1e6;
        let wanted = 3.0 * (std::f64::consts::TAU * cycle).sin();
        assert!((value - wanted).abs() < 1e-4, "{value} != {wanted}");
    }
    // A slow machine may skip some, but never comes early.
    assert!(found[0].0 >= start.0);
    assert!(found.windows(2).all(|pair| pair[1].0 - pair[0].0 >= 10_000));
}

#[stellarator::test]
async fn a_fault_stops_an_expression_without_inputs() {
    let bench = Bench::new(&[]);
    let compiled = bench.compile("mean(random(), 1000)");
    let evaluator = program::spawn(&compiled, Vec::new(), 1_000).unwrap();
    let fault = fault(&evaluator).await;
    assert!(fault.contains("fuel"), "{fault}");
}

/// Expressions share a node, and keep their history, when they compute the
/// same thing over the same inputs.
#[stellarator::test]
async fn identity_is_what_is_computed() {
    let bench = Bench::new(&[
        ("wheels.rpm", PrimType::F64, &[]),
        ("motor.speed", PrimType::F64, &[]),
    ]);
    let id = |text: &str, input: &str| bench.compile(text).id(&[bench.source(input).id()]);
    let double = id("wheels.rpm * 2.0", "wheels.rpm");
    // However much of the path was typed.
    assert_eq!(double, id("rpm * 2.0", "wheels.rpm"));
    assert_ne!(double, id("rpm * 3.0", "wheels.rpm"));
    assert_ne!(double, id("speed * 2.0", "motor.speed"));
}

/// A channel that has published and gone quiet must still show its value.
///
/// A disruptor reader begins at the write head, so without seeding, one
/// over a slow channel waits for a sample that may be minutes off and the plot
/// of it looks broken rather than idle. The host hands the last committed
/// sample in, and the expression computes from it once.
#[stellarator::test]
async fn a_quiet_channel_still_yields_its_current_value() {
    let bench = Bench::new(&[("wheels.rpm", PrimType::F64, &[])]);
    let compiled = bench.compile("wheels.rpm * 2.0");

    // Everything this channel will ever say, said before the expression exists.
    bench.push("wheels.rpm", 1, &[21.0]);
    stellarator::sleep(Duration::from_millis(20)).await;

    let id = bench.id("wheels.rpm");
    let seed = program::latest_sample(&bench.db, id);
    assert!(
        seed.is_some(),
        "the component must have history to seed from"
    );

    let evaluator = wire_seeded(&bench, &compiled);
    let mut out = watch(&evaluator.node);

    // Nothing more is ever pushed, and a value arrives anyway.
    assert_eq!(take(&mut out, 1).await, vec![42.0]);
}

#[stellarator::test]
async fn a_fault_in_the_opening_sample_parks_the_expression() {
    let bench = Bench::new(&[("wheels.rpm", PrimType::F64, &[])]);
    let compiled = bench.compile("[1.0, 2.0][usize(wheels.rpm)]");
    bench.push("wheels.rpm", 1, &[2.0]);
    settle().await;
    let evaluator = wire_seeded(&bench, &compiled);
    let fault = fault(&evaluator).await;
    assert!(fault.contains("out of range"), "{fault}");
}

/// The same seeding, for an input that is merely held: an expression whose
/// first channel is live must not sit skipping cycles because a *second*
/// channel published before it existed.
#[stellarator::test]
async fn a_held_input_is_seeded_from_what_it_already_published() {
    let bench = Bench::new(&[
        ("adcs.rate", PrimType::F64, &[]),
        ("wheels.rpm", PrimType::F64, &[]),
    ]);
    let compiled = bench.compile("adcs.rate * 100.0 + wheels.rpm");

    // The held input speaks once, before anything is watching it.
    bench.push("wheels.rpm", 1, &[7.0]);
    stellarator::sleep(Duration::from_millis(20)).await;

    let evaluator = wire_seeded(&bench, &compiled);
    let mut out = watch(&evaluator.node);

    // Without the seed this cycle would be skipped as "rpm has never
    // published" and nothing would ever come out.
    bench.push("adcs.rate", 2, &[3.0]);
    assert_eq!(take(&mut out, 1).await, vec![307.0]);
}

/// Seed *then* tail: the case the seeding work did not cover.
///
/// An expression over a channel that had already published must show its
/// current value immediately AND keep following the channel afterwards. One
/// point and then silence is the symptom this pins.
#[stellarator::test]
async fn a_seeded_expression_keeps_following_its_input() {
    let bench = Bench::new(&[("wheels.rpm", PrimType::F64, &[])]);
    let compiled = bench.compile("wheels.rpm + 1.0");

    // History, before anything is watching.
    bench.push("wheels.rpm", 1, &[10.0]);
    stellarator::sleep(Duration::from_millis(20)).await;

    let evaluator = wire_seeded(&bench, &compiled);
    let mut out = watch(&evaluator.node);

    // The seed, then a live tail.
    for step in 2..=5 {
        bench.push("wheels.rpm", step, &[f64::from(step as i32) * 10.0]);
    }
    assert_eq!(
        take(&mut out, 5).await,
        vec![11.0, 21.0, 31.0, 41.0, 51.0],
        "the seed must be followed by every later sample"
    );
    assert_eq!(evaluator.health.fault(), None);
}

/// The same, through the whole panel path: the expression's own hidden
/// component must accumulate the seed and the tail, with advancing
/// timestamps, because that is what a plot reads.
#[stellarator::test]
async fn a_seeded_expression_accumulates_history() {
    let bench = Bench::new(&[("wheels.rpm", PrimType::F64, &[])]);
    let compiled = bench.compile("wheels.rpm + 1.0");

    bench.push("wheels.rpm", 1, &[10.0]);
    stellarator::sleep(Duration::from_millis(20)).await;

    let evaluator = wire_seeded(&bench, &compiled);
    let published =
        ops::persist::persist(&bench.db, "scaled".to_string(), evaluator.node.clone()).unwrap();
    let mut out = watch(&published);

    for step in 2..=5 {
        bench.push("wheels.rpm", step, &[f64::from(step as i32) * 10.0]);
    }
    assert_eq!(take(&mut out, 5).await, vec![11.0, 21.0, 31.0, 41.0, 51.0]);

    // What a plot actually reads: distinct, advancing entries. `out` tails
    // the WAL, which the db's persist thread drains to storage after it.
    let component = bench
        .db
        .with_state(|s| s.get_component(ComponentId::new("scaled")).cloned())
        .expect("the expression's component");
    for _ in 0..2000 {
        if component
            .time_series
            .latest()
            .is_some_and(|latest| latest.timestamp() >= Timestamp(5))
        {
            break;
        }
        stellarator::sleep(Duration::from_millis(1)).await;
    }
    let latest = component.time_series.latest().expect("history");
    assert_eq!(
        latest.timestamp(),
        Timestamp(5),
        "the newest entry must be the newest sample, not the seed"
    );
}

/// An expression over another one, tailing live.
///
/// The downstream one reads what the upstream *publishes*, so this is the
/// whole chain — evaluate, persist, back through `from_db` into the next — and
/// every link has to keep following rather than stopping after the first
/// sample.
#[stellarator::test]
async fn a_chain_of_expressions_keeps_following_its_input() {
    let bench = Bench::new(&[
        ("wheels.rpm", PrimType::F64, &[]),
        ("doubled", PrimType::F64, &[]),
    ]);
    let first = wire(&bench, &bench.compile("wheels.rpm * 2.0"));
    let upstream =
        ops::persist::persist(&bench.db, "doubled".to_string(), first.node.clone()).unwrap();
    let second = wire(&bench, &bench.compile("doubled + 1.0"));

    let mut out = watch(&second.node);
    let mut mid = watch(&upstream);
    for step in 1..=4 {
        bench.push("wheels.rpm", step, &[f64::from(step as i32)]);
    }

    assert_eq!(take(&mut mid, 4).await, vec![2.0, 4.0, 6.0, 8.0]);
    assert_eq!(
        take(&mut out, 4).await,
        vec![3.0, 5.0, 7.0, 9.0],
        "the downstream expression stopped following its producer"
    );
    assert_eq!(first.health.fault(), None);
    assert_eq!(second.health.fault(), None);
}

/// The user's case, end to end: a rank-1 channel plus a scalar literal
/// broadcasts, and the *shape* survives all the way to the output component.
///
/// The schema matters as much as the values — a rank-1 result published under
/// a scalar schema would give every plot the wrong idea about what it is
/// holding.
#[stellarator::test]
async fn a_scalar_broadcasts_over_a_vector_component() {
    let bench = Bench::new(&[("xyz", PrimType::F64, &[3])]);
    let compiled = bench.compile("xyz + 1.0");
    let evaluator = wire(&bench, &compiled);
    assert_eq!(
        evaluator.node.schema(),
        &ComponentSchema::new(PrimType::F64, &[3][..]),
        "and so must the component it publishes as"
    );

    let published =
        ops::persist::persist(&bench.db, "out".to_string(), evaluator.node.clone()).unwrap();
    let mut reader = published.subscribe();
    bench.push("xyz", 1, &[1.0, 2.0, 3.0]);

    for _ in 0..300 {
        if let Some(grant) = reader.try_next() {
            let (_, value) = grant.sample_at(grant.sample_count() - 1);
            let got: Vec<f64> = value
                .as_chunks::<8>()
                .0
                .iter()
                .map(|c| f64::from_le_bytes(*c))
                .collect();
            assert_eq!(got, vec![2.0, 3.0, 4.0]);
            return;
        }
        stellarator::sleep(Duration::from_millis(5)).await;
    }
    panic!("nothing published; fault = {:?}", evaluator.health.fault());
}

/// The generator is seeded per instance, so two expressions drawing at once do
/// not draw the same numbers.
#[stellarator::test]
async fn two_random_expressions_draw_different_sequences() {
    let bench = Bench::new(&[("tick", PrimType::F64, &[])]);
    let running = ["tick * 0.0 + random()", "random() + tick * 0.0"]
        .map(|text| wire(&bench, &bench.compile(text)));
    let mut readers = running.each_ref().map(|running| watch(&running.node));
    for step in 1..=6 {
        bench.push("tick", step, &[1.0]);
    }
    let a = take(&mut readers[0], 6).await;
    let b = take(&mut readers[1], 6).await;
    assert!(a.iter().all(|v| (0.0..1.0).contains(v)), "{a:?}");
    assert!(a.windows(2).all(|pair| pair[0] != pair[1]), "{a:?}");
    assert_ne!(a, b, "two generators must not share a seed");
}

/// Two seeded vector inputs contracted with `@`: the product must follow
/// both channels after the opening sample, not stop at one.
#[stellarator::test]
async fn a_dot_of_two_seeded_inputs_keeps_following_both() {
    let bench = Bench::new(&[
        ("imu.a", PrimType::F64, &[3]),
        ("imu.b", PrimType::F64, &[3]),
    ]);
    let compiled = bench.compile("imu.a @ imu.b");

    bench.push("imu.a", 1, &[1.0, 0.0, 0.0]);
    bench.push("imu.b", 1, &[2.0, 0.0, 0.0]);
    stellarator::sleep(Duration::from_millis(20)).await;

    let evaluator = wire_seeded(&bench, &compiled);
    let mut out = watch(&evaluator.node);

    for step in 2..=5 {
        let v = f64::from(step as i32);
        bench.push("imu.a", step, &[v, 0.0, 0.0]);
        bench.push("imu.b", step, &[2.0, 0.0, 0.0]);
    }
    assert_eq!(take(&mut out, 5).await, vec![2.0, 4.0, 6.0, 8.0, 10.0]);
    assert_eq!(evaluator.health.fault(), None);
}
