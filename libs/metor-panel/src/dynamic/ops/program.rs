//! Run compiled expressions as streaming nodes.

use std::hash::Hash;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use metor_db::ComponentSchema;
use metor_db::disruptor::Disruptor;
use metor_proto::types::{PrimType, Timestamp};
use wasmi::{
    Engine, Func, Global, Instance, Linker, Memory, MemoryType, Module, Store, TrapCode, Val,
};

use crate::dynamic::language::{self, Diagnostics, Input, LIBRARY, Program, State};
use crate::dynamic::node::{
    BuildError, Node, NodeId, NodeReader, default_ring_bytes, hash_id, op_tag, write_sample,
};
use crate::dynamic::resolver::DbResolver;
use crate::dynamic::tensor::read_f64_at;

/// Fuel available to one evaluation.
pub const DEFAULT_FUEL: u64 = 1_000_000;

/// Fuel for filling in the state, which happens once. A spectrum's makes a
/// table of angles then.
const SETUP_FUEL: u64 = 100_000_000;

/// How often an expression that reads no component is evaluated: 100 Hz.
const PERIOD: Duration = Duration::from_millis(10);

/// The most memory one expression can have.
const MAX_MEMORY: u64 = 256 << 20;

const PAGE: u64 = 64 << 10;

/// An expression compiled once, ready to instantiate.
///
/// Compiling is where the expensive part lives, and it deliberately happens
/// away from the worker thread: building a node blocks the UI until it
/// returns, so the closure that runs there does nothing but instantiate.
pub struct Compiled {
    pub program: Program,
    module: Module,
}

impl Compiled {
    pub fn expression(text: &str, resolver: &DbResolver) -> Result<Self, Diagnostics> {
        let program = language::compile(text, resolver)?;
        let mut config = wasmi::Config::default();
        config.compilation_mode(wasmi::CompilationMode::Eager);
        config.consume_fuel(true);
        let module = Module::new(&Engine::new(&config), &program.wasm)
            .expect("metor-lang only emits valid modules");
        Ok(Compiled { program, module })
    }

    /// What identifies the expression over these inputs. It covers all that
    /// decides what is computed, so views that ask for the same thing can share
    /// one node, and the component it publishes into keeps its history.
    pub fn id(&self, inputs: &[NodeId]) -> NodeId {
        hash_id(op_tag::EXPRESSION, inputs, |h| {
            LIBRARY.hash(h);
            metor_lang::NODES.1.hash(h);
            self.program.source.hash(h);
        })
    }
}

/// What a running expression is doing, for the pane to render.
///
/// One lock, read once a frame by the UI thread and written only when an
/// expression faults — which is to say, almost never.
#[derive(Clone, Default)]
pub struct Health(Arc<Mutex<Option<String>>>);

impl Health {
    /// Why this expression stopped evaluating, if it has.
    pub fn fault(&self) -> Option<String> {
        self.0.lock().unwrap().clone()
    }

    fn park(&self, why: String) {
        tracing::warn!(fault = %why, "expression stopped evaluating");
        *self.0.lock().unwrap() = Some(why);
    }
}

/// One expression, running. Its node carries what it computes.
pub struct Evaluator {
    pub node: Arc<Node>,
    pub health: Health,
}

/// Where one input's samples come from, and what the host already has for it.
pub struct InputSource {
    pub node: Arc<Node>,
    /// The most recent sample already committed, if there is one.
    ///
    /// A disruptor reader begins at the write head and never sees what came
    /// before it, so without this an expression over a quiet channel waits for
    /// a sample that may not arrive for minutes — and a plot of it looks broken
    /// rather than idle.
    pub seed: Option<(Timestamp, Vec<u8>)>,
}

impl InputSource {
    /// An input with no history behind it.
    pub fn live(node: Arc<Node>) -> Self {
        InputSource { node, seed: None }
    }
}

/// Spawn the task that evaluates one expression.
///
/// `sources` supplies one per input of the program, in its order. With none,
/// nothing says when to evaluate, so a clock of its own does.
pub fn spawn(
    compiled: &Arc<Compiled>,
    sources: Vec<InputSource>,
    fuel: u64,
) -> Result<Evaluator, BuildError> {
    let ids: Vec<_> = sources.iter().map(|source| source.node.id()).collect();
    let id = compiled.id(&ids);
    let schemas: Vec<_> = sources.iter().map(|s| s.node.schema().clone()).collect();
    let mut held = Held::new(&compiled.program, &schemas)?;
    // The clock and the expression's identity make a seed that nothing else
    // has, so two that draw random numbers at once do not draw the same ones.
    let seed = id.0 ^ Timestamp::now().0 as u64;
    let instance = Running::new(compiled, seed, fuel)?;
    let schema = compiled.program.output.schema();
    let health = Health::default();
    if sources.is_empty() {
        let capacity = default_ring_bytes(schema.size());
        let node = Node::spawn(id, schema, capacity, {
            let health = health.clone();
            move |output| generate(instance, output, health)
        });
        return Ok(Evaluator { node, health });
    }

    let mut readers = Vec::with_capacity(sources.len());
    for (i, source) in sources.iter().enumerate() {
        // Whatever the host already knows about an input becomes its first
        // held value, so an expression is not blind to everything published
        // before it existed.
        if let Some((ts, value)) = &source.seed
            && i > 0
        {
            held.hold(i, *ts, value);
        }
        readers.push(source.node.subscribe());
    }
    // The first input's own history is what the expression computes from once
    // at startup, so a quiet channel still shows its current value.
    let opening = sources[0].seed.clone();
    let inputs = Inputs {
        first: readers.remove(0),
        others: readers,
        held,
    };

    let node = Node::spawn(id, schema.clone(), default_ring_bytes(schema.size()), {
        let health = health.clone();
        move |output| async move {
            let _sources = sources;
            run(instance, inputs, opening, output, health).await;
        }
    });
    Ok(Evaluator { node, health })
}

/// The last sample a component already holds, for seeding an input.
///
/// This is the same read `views/binding.rs` does before entering its stream
/// loop, and for the same reason: a fresh reader only sees what is committed
/// from now on, so anything already published is invisible without it.
pub fn latest_sample(
    db: &metor_db::DB,
    component: metor_proto::types::ComponentId,
) -> Option<(Timestamp, Vec<u8>)> {
    db.with_state(|state| {
        let latest = state.get_component(component)?.time_series.latest()?;
        Some((latest.timestamp(), latest.data().to_vec()))
    })
}

/// How a component's bytes become an argument's.
struct Layout {
    source: PrimType,
    elements: usize,
    /// Bytes one sample of the component occupies.
    sample_bytes: usize,
    /// Whether the argument is a `bool`. It is `f64`s otherwise.
    is_bool: bool,
}

impl Layout {
    fn new(input: &Input, schema: &ComponentSchema) -> Result<Self, BuildError> {
        if schema.dim.as_slice() != input.ty.shape {
            return Err(BuildError::Expr(format!(
                "`{}` has another shape than when this was compiled",
                input.path
            )));
        }
        Ok(Layout {
            source: schema.prim_type,
            elements: schema.dim.iter().product(),
            sample_bytes: schema.size(),
            is_bool: input.ty.prim == PrimType::Bool,
        })
    }

    fn fill(&self, value: &[u8], out: &mut Vec<u8>) {
        out.clear();
        if self.is_bool {
            return out.push(u8::from(value[0] != 0));
        }
        for i in 0..self.elements {
            out.extend_from_slice(&read_f64_at(value, self.source, i).to_le_bytes());
        }
    }
}

/// An input's newest sample, as the argument it becomes.
#[derive(Default)]
struct Latest {
    /// `None` until the input publishes, which is what makes a skip decidable.
    at: Option<Timestamp>,
    bytes: Vec<u8>,
}

/// What every input last contributed, and the rule for evaluating over it.
///
/// Kept apart from the readers because the rule is the same whether the samples
/// arrive live or are replayed out of the inputs' history: a sample of the
/// first input causes an evaluation, every other input holds its newest value,
/// and nothing is computed until each of those has one.
pub(crate) struct Held {
    layouts: Vec<Layout>,
    latest: Vec<Latest>,
}

impl Held {
    pub(crate) fn new(program: &Program, schemas: &[ComponentSchema]) -> Result<Self, BuildError> {
        if schemas.len() != program.inputs.len() {
            return Err(BuildError::WrongArity {
                op: "expression",
                expected: program.inputs.len(),
                got: schemas.len(),
            });
        }
        let layouts = program.inputs.iter().zip(schemas);
        let layouts: Vec<_> = layouts
            .map(|(input, schema)| Layout::new(input, schema))
            .collect::<Result<_, _>>()?;
        Ok(Held {
            latest: layouts.iter().map(|_| Latest::default()).collect(),
            layouts,
        })
    }

    /// An input published `value`, in its component's bytes. A sample of the
    /// wrong length is not the input's and is ignored. Returns whether it was
    /// not.
    pub(crate) fn hold(&mut self, input: usize, ts: Timestamp, value: &[u8]) -> bool {
        let layout = &self.layouts[input];
        if value.len() != layout.sample_bytes {
            return false;
        }
        let latest = &mut self.latest[input];
        latest.at = Some(ts);
        layout.fill(value, &mut latest.bytes);
        true
    }

    /// Evaluate at a sample of the first input. `Ok(None)` is a skip; `Err` is
    /// a fault that ends the evaluating.
    pub(crate) fn fire<'a>(
        &mut self,
        instance: &'a mut Running,
        ts: Timestamp,
        first: &[u8],
    ) -> Result<Option<&'a [u8]>, String> {
        if !self.hold(0, ts, first) || self.latest.iter().any(|latest| latest.at.is_none()) {
            return Ok(None);
        }
        for (i, Latest { at, bytes }) in self.latest.iter().enumerate() {
            instance.set_input(i, at.unwrap_or(ts), bytes)?;
        }
        instance.evaluate(ts).map(Some)
    }
}

/// The inputs of one expression.
///
/// The first one's reader is a field of its own rather than an entry in the
/// list: it is borrowed across an await while the others are drained, and only
/// disjoint fields can be.
struct Inputs {
    first: NodeReader,
    /// The readers of the second input and on.
    others: Vec<NodeReader>,
    held: Held,
}

async fn run(
    mut instance: Running,
    mut inputs: Inputs,
    opening: Option<(Timestamp, Vec<u8>)>,
    output: Disruptor,
    health: Health,
) {
    // Evaluate the newest saved sample before waiting for live input.
    if let Some((ts, value)) = &opening
        && let Err(why) = evaluate(&mut instance, &mut inputs.held, *ts, value, &output)
    {
        health.park(why);
        parked(inputs).await;
    }

    let fault = 'live: loop {
        let Inputs {
            first,
            others,
            held,
        } = &mut inputs;
        let grant = first.next().await;

        // Refresh the held inputs *after* the first one's sample arrives, not
        // before: what an evaluation sees has to be the newest each input has
        // published, not the newest as of the last evaluation.
        for (i, reader) in others.iter_mut().enumerate() {
            drain(reader, i + 1, held);
        }

        for at in 0..grant.sample_count() {
            let (ts, value) = grant.sample_at(at);
            if let Err(why) = evaluate(&mut instance, held, ts, value, &output) {
                break 'live why;
            }
        }
    };
    health.park(fault);
    parked(inputs).await;
}

/// Evaluate an expression without inputs every [`PERIOD`].
///
/// Samples are stamped with when they were due rather than when the timer
/// fired, so a wave has none of its jitter. What was missed while the computer
/// slept is skipped, not made up for.
async fn generate(mut instance: Running, output: Disruptor, health: Health) {
    let mut due = Timestamp::now();
    loop {
        match instance.evaluate(due) {
            Ok(value) => write_sample(&output, due, value),
            Err(why) => return health.park(why),
        }
        let now = Timestamp::now();
        due = (due + PERIOD).max(now);
        // The limit is for a clock that was set back.
        stellarator::sleep((due - now).min(PERIOD)).await;
    }
}

/// Evaluate once and publish what came out.
fn evaluate(
    instance: &mut Running,
    held: &mut Held,
    ts: Timestamp,
    first: &[u8],
    output: &Disruptor,
) -> Result<(), String> {
    if let Some(value) = held.fire(instance, ts, first)? {
        write_sample(output, ts, value);
    }
    Ok(())
}

/// After a fault the expression stops computing but keeps reading, so nothing
/// upstream backs up behind a reader that has stopped moving.
async fn parked(mut inputs: Inputs) -> ! {
    loop {
        while inputs.first.try_next().is_some() {}
        for (i, reader) in inputs.others.iter_mut().enumerate() {
            drain(reader, i + 1, &mut inputs.held);
        }
        stellarator::sleep(Duration::from_millis(50)).await;
    }
}

/// Take everything waiting on an input's reader, keeping the last sample.
fn drain(reader: &mut NodeReader, input: usize, held: &mut Held) {
    while let Some(grant) = reader.try_next() {
        let count = grant.sample_count();
        if count == 0 {
            continue;
        }
        let (ts, value) = grant.sample_at(count - 1);
        held.hold(input, ts, value);
    }
}

/// Where an input goes: its place in the arguments, and in memory if it is
/// passed by its address.
struct Argument {
    at: usize,
    address: Option<usize>,
    timed: bool,
}

/// One instance of an expression's module.
///
/// The module leaves all memory from its `heap_base` on to the host. The
/// result, the state, and every array that is an input stay in one place there,
/// so that their addresses are arguments that never change.
pub(crate) struct Running {
    store: Store<()>,
    memory: Memory,
    entry: Func,
    /// What the entry takes, in order. An evaluation only changes the time and
    /// the inputs.
    args: Vec<Val>,
    now: usize,
    inputs: Vec<Argument>,
    /// Where an array goes, or what a scalar is returned in.
    result: Result<usize, [Val; 1]>,
    fuel: u64,
    value: Vec<u8>,
}

impl Running {
    /// `seed` is what `random()` starts from.
    pub(crate) fn new(compiled: &Compiled, seed: u64, fuel: u64) -> Result<Self, BuildError> {
        let Compiled { program, module } = compiled;
        let mut store = Store::new(module.engine(), ());

        // Offsets from the end of the module's own memory, until that is known.
        let mut size = 0u64;
        let mut place = |bytes: usize| {
            let at = size;
            size += (bytes as u64).next_multiple_of(16);
            at
        };
        let output = program.output.schema();
        let result = (!program.output.is_scalar()).then(|| place(output.size()));
        let state = program
            .state
            .as_ref()
            .map(|state| (state, place(state.bytes as usize)));
        let remembered = program
            .memory
            .as_ref()
            .map(|memory| (memory, place(memory.bytes as usize)));
        let places: Vec<_> = program
            .inputs
            .iter()
            .map(|input| (!input.ty.is_scalar()).then(|| place(input.ty.schema().size())))
            .collect();

        let own = module
            .imports()
            .find_map(|import| import.ty().memory().map(|memory| memory.minimum()))
            .unwrap_or(1);
        let pages = own + size.div_ceil(PAGE);
        if pages * PAGE > MAX_MEMORY {
            return Err(BuildError::Expr(format!(
                "this needs {} MiB of memory, and can have {}",
                (pages * PAGE) >> 20,
                MAX_MEMORY >> 20
            )));
        }
        let pages = pages as u32;
        let memory =
            Memory::new(&mut store, MemoryType::new(pages, Some(pages))).map_err(expr_error)?;
        let mut linker = Linker::new(module.engine());
        linker.define("env", "memory", memory).map_err(expr_error)?;
        store.set_fuel(SETUP_FUEL).map_err(expr_error)?;
        let instance = linker
            .instantiate_and_start(&mut store, module)
            .map_err(expr_error)?;
        let heap = instance
            .get_global(&store, "heap_base")
            .as_ref()
            .map(|heap: &Global| heap.get(&store))
            .and_then(|heap| heap.i32())
            .ok_or_else(|| BuildError::Expr("the module does not say where its heap is".into()))?;
        let heap = u64::from(heap as u32).next_multiple_of(16);
        if heap + size > memory.data_size(&store) as u64 {
            return Err(BuildError::Expr(
                "the module asks for too little memory".into(),
            ));
        }
        let address = |at: u64| Val::I32((heap + at) as u32 as i32);

        let mut args = Vec::new();
        args.extend(result.map(address));
        if let Some((State { constructor, .. }, at)) = state {
            let init = export(&instance, &store, constructor)?;
            init.call(&mut store, &[address(at), Val::I64(seed as i64)], &mut [])
                .map_err(expr_error)?;
            args.push(address(at));
        }
        let now = args.len();
        args.push(Val::I64(0));
        let mut inputs = Vec::with_capacity(places.len());
        for (input, place) in program.inputs.iter().zip(places) {
            inputs.push(Argument {
                at: args.len(),
                address: place.map(|at| (heap + at) as usize),
                timed: input.timed,
            });
            args.push(match place {
                Some(at) => address(at),
                None if input.ty.prim == PrimType::Bool => Val::I32(0),
                None => Val::F64(0.0.into()),
            });
            if input.timed {
                args.push(Val::I64(0));
            }
        }
        if let Some((memory, at)) = remembered {
            let init = export(&instance, &store, &memory.constructor)?;
            init.call(&mut store, &[address(at)], &mut [])
                .map_err(expr_error)?;
            args.push(address(at));
        }
        let entry = export(&instance, &store, language::ENTRY)?;
        let returned = match program.output.prim {
            PrimType::F32 => Val::F32(0.0.into()),
            PrimType::F64 => Val::F64(0.0.into()),
            PrimType::I64 | PrimType::U64 => Val::I64(0),
            _ => Val::I32(0),
        };
        Ok(Running {
            memory,
            entry,
            args,
            now,
            inputs,
            result: result.map(|at| (heap + at) as usize).ok_or([returned]),
            fuel,
            value: vec![0; output.size()],
            store,
        })
    }

    fn set_input(&mut self, input: usize, ts: Timestamp, bytes: &[u8]) -> Result<(), String> {
        let Argument { at, address, timed } = self.inputs[input];
        match (address, bytes) {
            (Some(address), _) => self
                .memory
                .write(&mut self.store, address, bytes)
                .map_err(|err| format!("could not write an input: {err}"))?,
            (None, [flag]) => self.args[at] = Val::I32(i32::from(*flag)),
            (None, _) => {
                let bytes = bytes.try_into().map_err(|_| "an input is not a number")?;
                self.args[at] = Val::F64(f64::from_le_bytes(bytes).into());
            }
        }
        if timed {
            self.args[at + 1] = Val::I64(ts.0);
        }
        Ok(())
    }

    /// One evaluation under a fresh fuel grant, returning the component's bytes
    /// or why the expression may not run again.
    fn evaluate(&mut self, ts: Timestamp) -> Result<&[u8], String> {
        self.store
            .set_fuel(self.fuel)
            .map_err(|err| format!("fuel: {err}"))?;
        self.args[self.now] = Val::I64(ts.0);
        let results = match &mut self.result {
            Ok(_) => &mut [][..],
            Err(value) => &mut value[..],
        };
        self.entry
            .call(&mut self.store, &self.args, results)
            .map_err(|err| fault(&err, self.fuel))?;
        match &self.result {
            Ok(at) => self
                .memory
                .read(&self.store, *at, &mut self.value)
                .map_err(|err| format!("could not read the result: {err}"))?,
            Err([value]) => {
                let bits = match value {
                    Val::I32(value) => u64::from(*value as u32),
                    Val::I64(value) => *value as u64,
                    Val::F32(value) => u64::from(value.to_bits()),
                    Val::F64(value) => value.to_bits(),
                    _ => return Err("the result is not a number".into()),
                };
                let len = self.value.len();
                self.value.copy_from_slice(&bits.to_le_bytes()[..len]);
            }
        }
        Ok(&self.value)
    }
}

fn export(instance: &Instance, store: &Store<()>, name: &str) -> Result<Func, BuildError> {
    instance
        .get_func(store, name)
        .ok_or_else(|| BuildError::Expr(format!("the module has no `{name}`")))
}

/// A trap, said the way the pane should show it.
fn fault(err: &wasmi::Error, fuel: u64) -> String {
    match err.as_trap_code() {
        Some(TrapCode::OutOfFuel) => format!("burned its {fuel}-unit fuel grant"),
        Some(TrapCode::UnreachableCodeReached) => {
            "an index was out of range, an integer was divided by 0, or an array was too big".into()
        }
        _ => err.to_string(),
    }
}

fn expr_error(err: impl std::fmt::Display) -> BuildError {
    BuildError::Expr(err.to_string())
}
