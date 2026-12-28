//! Works out what LLVM IR does, as [`paths`](super::paths) does for MIR.
//!
//! The stack slot of a scalar or a pointer is a variable here, not memory, as
//! long as nothing takes its address but a call that returns a value there.

use std::collections::{HashMap, HashSet};

use super::ir::{Block, Function, Instruction, Module, Operand, Passed, Type};
use super::paths::{self, Behavior, End, Exit, Read, State, merge, slot, start, stored};
use super::semantics::{ADDRESS, Prim, width};
use super::terms::{Effect, Function as F, Node, Sort, Term, Terms};
use crate::llvm::LOOP;
use crate::manifest::RAN;
use crate::mir::{self, Local, Scalar};
use crate::native::STACK_OVERFLOW;
use crate::types::Float;

/// What a call of another function in the module returns through memory.
pub(super) type Results = HashMap<String, Option<Scalar>>;

pub(super) struct Context<'a, 'db> {
    pub module: &'a Module,
    /// The MIR it came from.
    pub from: &'a mir::Function<'db>,
    pub is_step: bool,
    /// Whether this target's C ABI extends narrow integer parameters.
    pub extends: bool,
    /// Every function that has a body.
    pub results: &'a Results,
    /// `nox` kernels in the order of the host's table.
    pub kernels: &'a [String],
}

pub(super) struct Emitted {
    pub behavior: Behavior,
    /// What has to be true at the end of each path, or LLVM may do anything.
    pub required: Vec<(Vec<Term>, Term)>,
}

pub(super) fn walk(
    terms: &mut Terms,
    function: &Function,
    context: &Context<'_, '_>,
) -> Result<Emitted, String> {
    let mut labels = HashMap::new();
    let mut loops = HashMap::new();
    for (i, block) in function.blocks.iter().enumerate() {
        labels.insert(block.label.as_str(), i);
        let number = block.label.strip_prefix(LOOP);
        if number.is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit())) {
            loops.insert(i, loops.len() as u32 + 1);
        }
    }
    let order = order(&function.blocks, &labels)?;
    let mut walk = Walk {
        terms,
        blocks: &function.blocks,
        context,
        labels,
        loops,
        fixed: HashMap::new(),
        values: HashMap::new(),
        slots: Vec::new(),
        slot_aligns: Vec::new(),
        arrivals: HashMap::new(),
        reached: HashSet::new(),
        done: HashSet::new(),
        checked: false,
        out: None,
        emitted: Emitted {
            behavior: Behavior::default(),
            required: Vec::new(),
        },
    };
    walk.params(function)?;
    let mut entry = start(walk.terms, context.from, 0);
    // Nothing has stored to them yet.
    for (i, local) in context.from.locals.iter().enumerate() {
        if !matches!(local, Local::Memory { .. }) {
            let bits = walk.terms.bits(entry.locals[i]).max(8);
            entry.locals[i] = walk.terms.symbol(format!("unset{i}"), Sort::Bits(bits));
        }
    }
    walk.arrivals.insert(0, vec![(entry, String::new())]);
    for at in order {
        walk.block(at, &function.blocks[at])?;
        walk.done.insert(at);
    }
    let needs_stack = context.from.locals.iter();
    let needs_stack = needs_stack
        .clone()
        .any(|l| matches!(l, Local::Memory { .. }));
    if (needs_stack || calls(function)) && !walk.checked {
        return Err("missing stack overflow check".into());
    }
    Ok(walk.emitted)
}

fn calls(function: &Function) -> bool {
    let mut all = function.blocks.iter().flat_map(|block| &block.instructions);
    all.any(|(_, instruction)| match instruction {
        Instruction::Call {
            callee: Operand::Global(name),
            ..
        } => !name.starts_with("llvm."),
        Instruction::Call { .. } => true,
        _ => false,
    })
}

/// The blocks that can be reached, each after all that lead to it but those
/// further on in a loop.
fn order(blocks: &[Block], labels: &HashMap<&str, usize>) -> Result<Vec<usize>, String> {
    let next = |at: usize| -> Result<Vec<usize>, String> {
        let last = blocks[at].instructions.last();
        let names: Vec<&String> = match last {
            Some((_, Instruction::Branch(to))) => vec![to],
            Some((_, Instruction::Fork(_, a, b))) => vec![a, b],
            Some((_, Instruction::Return(_) | Instruction::Unreachable)) => vec![],
            _ => return Err("a block does not end".into()),
        };
        let find = |name: &String| labels.get(name.as_str()).copied();
        let next: Option<Vec<_>> = names.into_iter().map(find).collect();
        next.ok_or_else(|| "a branch goes nowhere".into())
    };
    let mut seen = HashSet::from([0]);
    let mut order = Vec::new();
    let mut stack = vec![(0, next(0)?)];
    while let Some((at, rest)) = stack.last_mut() {
        if let Some(to) = rest.pop() {
            if seen.insert(to) {
                stack.push((to, next(to)?));
            }
        } else {
            order.push(*at);
            stack.pop();
        }
    }
    order.reverse();
    Ok(order)
}

struct Walk<'a, 'db> {
    terms: &'a mut Terms,
    blocks: &'a [Block],
    context: &'a Context<'a, 'db>,
    labels: HashMap<&'a str, usize>,
    /// The number of the loop that a block begins.
    loops: HashMap<usize, u32>,
    /// Registers that hold one value everywhere: parameters and slots.
    fixed: HashMap<String, Term>,
    /// The others, by where the state that set them started.
    values: HashMap<(u32, String), Term>,
    /// The address of each local's slot.
    slots: Vec<Term>,
    /// The declared alignment of each local's `alloca`.
    slot_aligns: Vec<u32>,
    /// The states that go to each block, and the blocks they come from.
    arrivals: HashMap<usize, Vec<(State, String)>>,
    /// The loops that are reached.
    reached: HashSet<u32>,
    done: HashSet<usize>,
    /// Whether it has checked the stack.
    checked: bool,
    /// Where the caller wants a scalar result.
    out: Option<Term>,
    emitted: Emitted,
}

fn is_register(local: &Local) -> bool {
    !matches!(local, Local::Memory { .. })
}

impl Walk<'_, '_> {
    /// Checks a function's parameters, and names their values as MIR does.
    fn params(&mut self, function: &Function) -> Result<(), String> {
        let from = self.context.from;
        let has_memory = from
            .locals
            .iter()
            .any(|local| matches!(local, Local::Memory { .. }));
        let mut expected_attrs: Vec<&str> = if has_memory {
            vec!["noinline", "nounwind"]
        } else {
            vec!["nounwind"]
        };
        expected_attrs.sort_unstable();
        let mut actual_attrs: Vec<&str> = function.attributes.iter().map(String::as_str).collect();
        actual_attrs.sort_unstable();
        if actual_attrs != expected_attrs {
            return Err(format!(
                "unexpected function attributes: expected {expected_attrs:?}, found {actual_attrs:?}"
            ));
        }
        let mut expected = vec![("host".to_owned(), Type::Pointer, None)];
        if from.result.is_some() && !self.context.is_step {
            expected.push(("out".into(), Type::Pointer, None));
        }
        for (i, local) in from.locals[..from.params].iter().enumerate() {
            let scalar = match local {
                Local::Scalar(scalar) => *scalar,
                _ => Scalar::Address,
            };
            expected.push((format!("param{i}"), type_of(scalar), Some(scalar)));
        }
        if expected.len() != function.params.len() {
            return Err("it takes other parameters".into());
        }
        for (param, (name, ty, scalar)) in function.params.iter().zip(expected) {
            let extends = scalar.is_none_or(|scalar| {
                can_extend(
                    scalar,
                    &param.extension,
                    function.internal,
                    self.context.extends,
                )
            });
            if param.ty != ty || !extends {
                return Err(format!("`{name}` has unexpected type or extension"));
            }
            let term = self.terms.symbol(name.clone(), Sort::Bits(ty.bits()?));
            if name == "out" {
                self.out = Some(term);
            }
            self.fixed.insert(param.value.clone(), term);
        }
        Ok(())
    }

    fn host(&mut self) -> Term {
        self.terms.symbol("host", Sort::Bits(ADDRESS))
    }

    /// The local whose slot this is.
    fn slot_at(&self, at: Term) -> Option<usize> {
        let slot = self.slots.iter().position(|slot| *slot == at)?;
        is_register(&self.context.from.locals[slot]).then_some(slot)
    }

    fn operand(&mut self, state: &State, operand: &Operand) -> Result<Term, String> {
        match operand {
            Operand::Constant { bits, value } => Ok(self.terms.constant(*bits, *value)),
            Operand::Global(name) => match self.context.module.constants.get(name) {
                Some(bytes) => Ok(paths::data(self.terms, bytes)),
                None => Err(format!("`{name}` is used as a value")),
            },
            Operand::Poison => Err("it uses poison".into()),
            Operand::Register(name) => {
                if let Some(value) = self.fixed.get(name) {
                    return Ok(*value);
                }
                let value = self.values.get(&(state.from, name.clone()));
                let value = value.ok_or_else(|| format!("`%{name}` is from outside its loop"));
                value.copied()
            }
        }
    }

    /// As [`operand`](Self::operand), but refuses a slot, whose variable could
    /// then change unseen.
    fn value(&mut self, state: &State, operand: &Operand) -> Result<Term, String> {
        let value = self.operand(state, operand)?;
        if self.slot_at(value).is_some() || self.out == Some(value) {
            return Err("the address of a scalar is used as a value".into());
        }
        Ok(value)
    }

    fn exit(&mut self, state: State, end: End) {
        self.emitted.behavior.exits.push(Exit { state, end });
    }

    fn go(&mut self, state: State, from: &str, to: &str) -> Result<(), String> {
        let at = self.labels[to];
        if let Some(number) = self.loops.get(&at).copied() {
            self.reached.insert(number);
            self.exit(state, End::Loop(number));
            return Ok(());
        }
        if self.done.contains(&at) || from == to {
            return Err(format!("`{to}` begins a loop that is not marked"));
        }
        let arrivals = self.arrivals.entry(at).or_default();
        arrivals.push((state, from.into()));
        Ok(())
    }

    fn block(&mut self, at: usize, block: &Block) -> Result<(), String> {
        let is_phi = |i: &&(Option<String>, Instruction)| matches!(i.1, Instruction::Phi(_));
        let phis: Vec<_> = block.instructions.iter().take_while(is_phi).collect();
        let states = if let Some(number) = self.loops.get(&at).copied() {
            if !self.reached.contains(&number) {
                return Ok(());
            }
            if !phis.is_empty() {
                return Err("a loop keeps values in registers".into());
            }
            let mut state = start(self.terms, self.context.from, number);
            for (value, local) in state.locals.iter_mut().zip(&self.context.from.locals) {
                if is_register(local) {
                    *value = stored(self.terms, *value);
                }
            }
            vec![state]
        } else {
            let mut states = Vec::new();
            for (mut state, from) in self.arrivals.remove(&at).unwrap_or_default() {
                // As one more local each, so that they are merged too.
                for (_, phi) in &phis {
                    let Instruction::Phi(arms) = phi else {
                        continue;
                    };
                    let arm = arms.iter().find(|(_, label)| *label == from);
                    let (value, _) = arm.ok_or("a value is missing where paths meet")?;
                    let value = self.value(&state, value)?;
                    state.locals.push(value);
                }
                states.push(state);
            }
            merge(self.terms, states)
        };
        for mut state in states {
            for (to, _) in phis.iter().rev() {
                let value = state.locals.pop().expect("pushed above");
                self.define(&state, to.as_ref(), value)?;
            }
            self.run(state, block, phis.len())?;
        }
        Ok(())
    }

    fn define(&mut self, state: &State, to: Option<&String>, value: Term) -> Result<(), String> {
        let to = to.ok_or("a value has no name")?;
        self.values.insert((state.from, to.clone()), value);
        Ok(())
    }

    fn run(&mut self, mut state: State, block: &Block, skip: usize) -> Result<(), String> {
        for (to, instruction) in &block.instructions[skip..] {
            let value = match instruction {
                Instruction::Alloca(ty, align) => {
                    self.alloca(&state, to.as_ref(), ty, *align)?;
                    continue;
                }
                Instruction::Store(ty, value, at, align) => {
                    self.store(&mut state, ty, value, at, *align)?;
                    continue;
                }
                Instruction::Call {
                    result,
                    extension,
                    callee,
                    args,
                    attributes,
                } => {
                    if let Operand::Global(name) = callee
                        && name.starts_with("llvm.")
                    {
                        self.intrinsic(&mut state, name, result, extension, args, attributes)?
                    } else {
                        let result = (result, extension.as_str());
                        self.call(&mut state, result, callee, args, attributes)?
                    }
                }
                Instruction::Load(ty, at, align) => Some(self.load(&state, ty, at, *align)?),
                Instruction::Offset(at, by) => {
                    let args = [self.value(&state, at)?, self.value(&state, by)?];
                    Some(self.terms.prim(Prim::Add, &args))
                }
                Instruction::Compute(name, ty, args) => {
                    let args = args.iter().map(|arg| self.value(&state, arg));
                    let args = args.collect::<Result<Vec<_>, _>>()?;
                    Some(self.compute(&state, name, ty, &args)?)
                }
                Instruction::Convert(name, from, ty, value) => {
                    let value = self.value(&state, value)?;
                    Some(self.convert(name, from, ty, value)?)
                }
                Instruction::Select([test, a, b]) => {
                    let test = self.value(&state, test)?;
                    let (a, b) = (self.value(&state, a)?, self.value(&state, b)?);
                    Some(self.terms.select(test, a, b))
                }
                Instruction::Phi(_) => return Err("a `phi` is not at the start".into()),
                Instruction::Branch(next) => return self.go(state, &block.label, next),
                Instruction::Fork(test, yes, no) => {
                    let test = self.value(&state, test)?;
                    if self.checks_stack(&state, test)? {
                        // It stops before it does anything.
                        if !self.stops(no) {
                            return Err("a full stack does not stop it".into());
                        }
                        return self.go(state, &block.label, yes);
                    }
                    let mut other = state.clone();
                    if state.assume(self.terms, test) {
                        self.go(state, &block.label, yes)?;
                    }
                    let test = self.terms.not(test);
                    if other.assume(self.terms, test) {
                        self.go(other, &block.label, no)?;
                    }
                    return Ok(());
                }
                Instruction::Return(status) => {
                    let status = self.value(&state, status)?;
                    let out = state.out;
                    self.exit(state, End::Return { status, out });
                    return Ok(());
                }
                Instruction::Unreachable => {
                    self.exit(state, End::Never);
                    return Ok(());
                }
            };
            if let Some(value) = value {
                self.define(&state, to.as_ref(), value)?;
            }
        }
        Err("a block does not end".into())
    }

    fn alloca(
        &mut self,
        state: &State,
        to: Option<&String>,
        ty: &Type,
        align: u32,
    ) -> Result<(), String> {
        let at = self.slots.len();
        let local = self
            .context
            .from
            .locals
            .get(at)
            .ok_or("it has more slots")?;
        let suits = match local {
            Local::Memory { size, align: least } => *ty == Type::Bytes(*size) && align >= *least,
            Local::Pointer => *ty == Type::Pointer,
            Local::Scalar(Scalar::Bool) => *ty == Type::Int(8),
            Local::Scalar(scalar) => *ty == type_of(*scalar),
        };
        if !suits
            || align == 0
            || !align.is_power_of_two()
            || !state.path.is_empty()
            || state.from != 0
        {
            return Err(format!("the slot of local {at} is wrong"));
        }
        let term = slot(self.terms, at);
        self.slots.push(term);
        self.slot_aligns.push(align);
        self.fixed
            .insert(to.ok_or("a slot has no name")?.clone(), term);
        Ok(())
    }

    fn load(&mut self, state: &State, ty: &Type, at: &Operand, align: u32) -> Result<Term, String> {
        let at = self.operand(state, at)?;
        if let Some(slot) = self.slot_at(at) {
            let value = state.locals[slot];
            if self.terms.bits(value) != ty.bits()? {
                return Err("a slot is read as another type".into());
            }
            if align > self.slot_aligns[slot] {
                return Err(format!(
                    "slot load alignment {align} exceeds alloca alignment {}",
                    self.slot_aligns[slot]
                ));
            }
            return Ok(value);
        }
        let host = self.host();
        for (offset, name, expected_ty) in [
            (0, "stack", Type::Int(ADDRESS)),
            (8, "log", Type::Pointer),
            (16, "kernels", Type::Pointer),
        ] {
            let by = self.terms.constant(ADDRESS, offset);
            if self.terms.prim(Prim::Add, &[host, by]) == at {
                if *ty != expected_ty {
                    return Err(format!(
                        "context field `{name}` loaded with wrong type `{ty:?}`"
                    ));
                }
                if align > 8 {
                    return Err(format!(
                        "context field `{name}` loaded with alignment {align} > 8"
                    ));
                }
                return Ok(self.terms.symbol(name, Sort::Bits(ADDRESS)));
            }
        }
        let table = self.terms.symbol("kernels", Sort::Bits(ADDRESS));
        for i in 0..self.context.kernels.len() {
            let by = self.terms.constant(ADDRESS, 8 * i as u64);
            if self.terms.prim(Prim::Add, &[table, by]) == at {
                if *ty != Type::Pointer {
                    return Err(format!("kernel table slot loaded with wrong type `{ty:?}`"));
                }
                if align > 8 {
                    return Err(format!(
                        "kernel table slot loaded with alignment {align} > 8"
                    ));
                }
                return Ok(self.terms.symbol(format!("kernel{i}"), Sort::Bits(ADDRESS)));
            }
        }
        if align != 1 {
            return Err(format!("load alignment must be 1, got {align}"));
        }
        if self.out == Some(at) {
            return Err("function reads its own out pointer".into());
        }
        let value = self.terms.load(ty.bits()?, state.memory, at);
        self.emitted.behavior.reads.push(Read {
            from: state.from,
            path: state.path.clone(),
            memory: state.memory,
            at,
            value,
        });
        Ok(value)
    }

    fn store(
        &mut self,
        state: &mut State,
        ty: &Type,
        value: &Operand,
        at: &Operand,
        align: u32,
    ) -> Result<(), String> {
        let value = self.value(state, value)?;
        let at = self.operand(state, at)?;
        if let Some(slot) = self.slot_at(at) {
            if self.terms.bits(state.locals[slot]) != ty.bits()? {
                return Err("a slot is written as another type".into());
            }
            if align > self.slot_aligns[slot] {
                return Err(format!(
                    "slot store alignment {align} exceeds alloca alignment {}",
                    self.slot_aligns[slot]
                ));
            }
            state.locals[slot] = value;
            return Ok(());
        }
        if align != 1 {
            return Err(format!("store alignment must be 1, got {align}"));
        }
        if self.out == Some(at) {
            state.out = Some(value);
            return Ok(());
        }
        let args = vec![state.memory, at, value];
        state.memory = self.terms.change(F::Store, args);
        Ok(())
    }

    fn compute(
        &mut self,
        state: &State,
        name: &str,
        ty: &Type,
        args: &[Term],
    ) -> Result<Term, String> {
        let float = match ty {
            Type::Float => Some(Float::F32),
            Type::Double => Some(Float::F64),
            _ => None,
        };
        let bits = ty.bits()?;
        let terms = &mut *self.terms;
        if let Some(float) = float {
            let prim = match name {
                "fadd" => Prim::FAdd(float),
                "fsub" => Prim::FSub(float),
                "fmul" => Prim::FMul(float),
                "fdiv" => Prim::FDiv(float),
                "fneg" => Prim::FNeg(float),
                "fcmp oeq" | "fcmp une" => Prim::FEq(float),
                "fcmp olt" | "fcmp ogt" => Prim::FLt(float),
                "fcmp ole" | "fcmp oge" => Prim::FLe(float),
                _ => return Err(format!("`{name}` is not known")),
            };
            if name.starts_with("fcmp og") {
                return Ok(terms.prim(prim, &[args[1], args[0]]));
            }
            let value = terms.prim(prim, args);
            return Ok(if name == "fcmp une" {
                terms.not(value)
            } else {
                value
            });
        }
        let prim = match name {
            "add" => Prim::Add,
            "sub" => Prim::Sub,
            "mul" => Prim::Mul,
            "and" => Prim::And,
            "or" => Prim::Or,
            "xor" => Prim::Xor,
            "shl" => Prim::Shl,
            "lshr" => Prim::LShr,
            "ashr" => Prim::AShr,
            "sdiv" => Prim::SDiv,
            "srem" => Prim::SRem,
            "udiv" => Prim::UDiv,
            "urem" => Prim::URem,
            _ => {
                let how = name.strip_prefix("icmp ").ok_or("this needs floats")?;
                let (a, b) = (args[0], args[1]);
                let less = if how.starts_with('s') {
                    Prim::SLt
                } else {
                    Prim::ULt
                };
                return Ok(match how {
                    "eq" => terms.equal(a, b),
                    "ne" => {
                        let equal = terms.equal(a, b);
                        terms.not(equal)
                    }
                    "slt" | "ult" => terms.prim(less, &[a, b]),
                    "sgt" | "ugt" => terms.prim(less, &[b, a]),
                    "sle" | "ule" => {
                        let above = terms.prim(less, &[b, a]);
                        terms.not(above)
                    }
                    "sge" | "uge" => {
                        let below = terms.prim(less, &[a, b]);
                        terms.not(below)
                    }
                    _ => return Err(format!("`{name}` is not known")),
                });
            }
        };
        if matches!(prim, Prim::SDiv | Prim::SRem | Prim::UDiv | Prim::URem) {
            // LLVM may do anything when dividing by 0, or when the result does
            // not fit.
            let zero = terms.constant(bits, 0);
            let is_zero = terms.equal(args[1], zero);
            let mut defined = terms.not(is_zero);
            if matches!(prim, Prim::SDiv | Prim::SRem) {
                let ones = terms.constant(bits, u64::MAX);
                let least = terms.constant(bits, 1 << (bits - 1));
                let negates = terms.equal(args[1], ones);
                let is_least = terms.equal(args[0], least);
                let too_big = terms.and(negates, is_least);
                let fits = terms.not(too_big);
                defined = terms.and(defined, fits);
            }
            self.emitted.required.push((state.path.clone(), defined));
        }
        if matches!(prim, Prim::Shl | Prim::LShr | Prim::AShr) {
            let width = terms.constant(bits, bits.into());
            let defined = terms.prim(Prim::ULt, &[args[1], width]);
            self.emitted.required.push((state.path.clone(), defined));
        }
        Ok(self.terms.prim(prim, args))
    }

    fn convert(&mut self, name: &str, from: &Type, to: &Type, x: Term) -> Result<Term, String> {
        let (old, new) = (from.bits()?, to.bits()?);
        let float = |ty: &Type| match ty {
            Type::Float => Ok(Float::F32),
            Type::Double => Ok(Float::F64),
            _ => Err(format!("`{name}` needs a float")),
        };
        let prim = match name {
            "trunc" => Prim::Trunc(new),
            "zext" => Prim::ZExt(new),
            "sext" => Prim::SExt(new),
            // Only the check of the stack uses it.
            "ptrtoint" if old == new => return Ok(x),
            "sitofp" => Prim::SToF(old, float(to)?),
            "uitofp" => Prim::UToF(old, float(to)?),
            "fptrunc" | "fpext" => Prim::FToF(float(from)?, float(to)?),
            _ => return Err(format!("`{name}` is not known")),
        };
        Ok(self.terms.prim(prim, &[x]))
    }

    fn intrinsic(
        &mut self,
        state: &mut State,
        name: &str,
        result: &Type,
        extension: &str,
        args: &[Passed<Operand>],
        attributes: &[String],
    ) -> Result<Option<Term>, String> {
        if !attributes.is_empty() || !extension.is_empty() {
            return Err(format!(
                "intrinsic `{name}` has unexpected attributes `{attributes:?}` / `{extension}`"
            ));
        }
        let mut values = Vec::with_capacity(args.len());
        for arg in args {
            if !matches!(arg.extension.as_str(), "" | "align 1") {
                return Err(format!("intrinsic `{name}` promises `{}`", arg.extension));
            }
            values.push(self.value(state, &arg.value)?);
        }
        let float = |name: &str| match name {
            "f32" => Ok((Float::F32, Type::Float)),
            "f64" => Ok((Float::F64, Type::Double)),
            _ => Err(format!("unknown float intrinsic `{name}`")),
        };
        let mut parts = name.split('.').skip(1);
        let mut part = || parts.next().unwrap_or_default();
        let prim = match (part(), part(), part(), part(), part()) {
            ("frameaddress", "p0", "", ..) => {
                if *result != Type::Pointer
                    || values.len() != 1
                    || self.terms.value(values[0]) != Some(0)
                {
                    return Err(format!("invalid `{name}` call"));
                }
                return Ok(Some(self.terms.symbol("frame", Sort::Bits(ADDRESS))));
            }
            ("memmove", "p0", "p0", "i64", "") => {
                if *result != Type::Void
                    || values.len() != 4
                    || self.terms.value(values[3]) != Some(0)
                {
                    return Err(format!("invalid `{name}` call"));
                }
                let args = vec![state.memory, values[0], values[1], values[2]];
                state.memory = self.terms.change(F::Move, args);
                return Ok(None);
            }
            ("memset", "p0", "i64", "", _) => {
                if *result != Type::Void
                    || values.len() != 4
                    || self.terms.value(values[1]) != Some(0)
                    || self.terms.value(values[3]) != Some(0)
                {
                    return Err(format!("invalid `{name}` call"));
                }
                let args = vec![state.memory, values[0], values[2]];
                state.memory = self.terms.change(F::Zero, args);
                return Ok(None);
            }
            ("sqrt", ty, "", ..) => {
                let (fl, expected_ty) = float(ty)?;
                if *result != expected_ty || values.len() != 1 {
                    return Err(format!("invalid `{name}` call"));
                }
                Prim::FSqrt(fl)
            }
            ("minimum", ty, "", ..) => {
                let (fl, expected_ty) = float(ty)?;
                if *result != expected_ty || values.len() != 2 {
                    return Err(format!("invalid `{name}` call"));
                }
                Prim::FMin(fl)
            }
            ("maximum", ty, "", ..) => {
                let (fl, expected_ty) = float(ty)?;
                if *result != expected_ty || values.len() != 2 {
                    return Err(format!("invalid `{name}` call"));
                }
                Prim::FMax(fl)
            }
            (how @ ("fptosi" | "fptoui"), "sat", to, from, "") => {
                let bits: u32 = to
                    .strip_prefix('i')
                    .and_then(|bits| bits.parse().ok())
                    .filter(|b| matches!(b, 8 | 16 | 32 | 64))
                    .ok_or("invalid integer width in saturating float conversion")?;
                let (fl, _) = float(from)?;
                if *result != Type::Int(bits) || values.len() != 1 {
                    return Err(format!("invalid `{name}` call"));
                }
                match how {
                    "fptosi" => Prim::FToS(fl, bits),
                    _ => Prim::FToU(fl, bits),
                }
            }
            _ => return Err(format!("unknown intrinsic `{name}`")),
        };
        Ok(Some(self.terms.prim(prim, &values)))
    }

    fn call(
        &mut self,
        state: &mut State,
        result: (&Type, &str),
        callee: &Operand,
        args: &[Passed<Operand>],
        attributes: &[String],
    ) -> Result<Option<Term>, String> {
        if let Operand::Global(name) = callee
            && let Some(returns) = self.context.results.get(name)
        {
            if !attributes.is_empty() || !result.1.is_empty() || *result.0 != Type::Int(32) {
                return Err(format!(
                    "call to `{name}` has unexpected return type/attributes"
                ));
            }
            return self.call_own(state, name, *returns, args).map(Some);
        }
        if attributes != ["nounwind"] {
            return Err(format!("a call of a library promises {attributes:?}"));
        }
        let name = if let Operand::Global(name) = callee {
            if !self.context.module.declared.contains(name) {
                return Err(format!("`{name}` is not declared"));
            }
            name.clone()
        } else {
            let callee = self.value(state, callee)?;
            let kernel = match self.terms.node(callee) {
                Node::Symbol(name, _) => name.strip_prefix("kernel"),
                _ => None,
            };
            let index = kernel.and_then(|index| index.parse::<usize>().ok());
            self.context.kernels[index.ok_or("a call goes to an unknown address")?].clone()
        };
        let mut values = vec![state.memory];
        let mut types = Vec::new();
        for arg in args {
            values.push(self.value(state, &arg.value)?);
            types.push((arg.ty.clone(), arg.extension.clone()));
        }
        let name = external(&name, &types, (result.0, result.1));
        state.memory = self.terms.call(&name, Effect::Memory, &values);
        if *result.0 == Type::Void {
            return Ok(None);
        }
        let effect = Effect::Result(result.0.bits()?);
        Ok(Some(self.terms.call(&name, effect, &values)))
    }

    /// Calls a function of this module, returning its status.
    fn call_own(
        &mut self,
        state: &mut State,
        name: &str,
        returns: Option<Scalar>,
        args: &[Passed<Operand>],
    ) -> Result<Term, String> {
        let functions = &self.context.module.functions;
        let function = functions.iter().find(|function| function.name == name);
        let params = &function.ok_or("a call goes nowhere")?.params;
        if args.len() != params.len() {
            return Err(format!(
                "call to `{name}` passes {} arguments, expected {}",
                args.len(),
                params.len()
            ));
        }
        if !args
            .iter()
            .zip(params)
            .all(|(a, b)| a.ty == b.ty && a.extension == b.extension)
        {
            return Err(format!(
                "call to `{name}` has mismatched argument type or extension"
            ));
        }
        let host = self.host();
        let mut args = args.iter().map(|arg| &arg.value);
        let first = args.next().ok_or("a call has no context")?;
        if self.value(state, first)? != host {
            return Err("a call passes another context".into());
        }
        let to = match returns {
            Some(scalar) => {
                let to = args.next().ok_or("a call has no result")?;
                let to = self.operand(state, to)?;
                let slot = self.slot_at(to);
                Some((slot.ok_or("a scalar result is not for a scalar")?, scalar))
            }
            None => None,
        };
        let mut values = vec![state.memory];
        for arg in args {
            values.push(self.value(state, arg)?);
        }
        state.memory = self.terms.call(name, Effect::Memory, &values);
        if let Some((slot, scalar)) = to {
            let effect = Effect::Result(width(scalar));
            let value = self.terms.call(name, effect, &values);
            let value = stored(self.terms, value);
            if self.terms.bits(value) != self.terms.bits(state.locals[slot]) {
                return Err("a result has another type".into());
            }
            state.locals[slot] = value;
        }
        Ok(self.terms.call(name, Effect::Status, &values))
    }

    /// Verifies that `test` checks the stack has room for this function's frame:
    /// `frame >= limit` (when `frame_size == 0`) or
    /// `frame >= limit && frame - limit >= frame_size` (avoiding `limit + frame_size` wrap).
    fn checks_stack(&mut self, state: &State, test: Term) -> Result<bool, String> {
        let frame = self.terms.symbol("frame", Sort::Bits(ADDRESS));
        let limit = self.terms.symbol("stack", Sort::Bits(ADDRESS));
        let sizes = self.context.from.locals.iter().map(|local| match local {
            Local::Memory { size, .. } => u64::from(*size),
            _ => 0,
        });
        let frame_size: u64 = sizes.sum();
        let below_limit = self.terms.prim(Prim::ULt, &[frame, limit]);
        let above = self.terms.not(below_limit);
        let expected = if frame_size == 0 {
            above
        } else {
            let room = self.terms.prim(Prim::Sub, &[frame, limit]);
            let needed = self.terms.constant(ADDRESS, frame_size);
            let too_small = self.terms.prim(Prim::ULt, &[room, needed]);
            let enough = self.terms.not(too_small);
            self.terms.and(above, enough)
        };
        if expected != test {
            return Ok(false);
        }
        let first = start(self.terms, self.context.from, 0);
        if !state.path.is_empty() || state.memory != first.memory || state.from != 0 {
            return Err("stack check must run before any side effects".into());
        }
        self.checked = true;
        Ok(true)
    }

    /// Whether a block only says that the stack is full.
    fn stops(&self, label: &str) -> bool {
        let status = Operand::Constant {
            bits: 32,
            value: STACK_OVERFLOW as u64,
        };
        let block = &self.blocks[self.labels[label]];
        matches!(&block.instructions[..], [(None, Instruction::Return(found))] if *found == status)
    }
}

/// How LLVM writes a scalar in a register.
pub(super) fn type_of(scalar: Scalar) -> Type {
    match scalar {
        Scalar::Address => Type::Pointer,
        Scalar::Float(Float::F32) => Type::Float,
        Scalar::Float(Float::F64) => Type::Double,
        scalar => Type::Int(width(scalar)),
    }
}

/// Validates narrow-scalar ABI extension attributes. Exported functions must
/// match the target ABI strictly; internal functions only need caller/callee
/// agreement (checked in `call_own`).
fn can_extend(scalar: Scalar, extension: &str, internal: bool, target_extends: bool) -> bool {
    match scalar {
        Scalar::Bool => extension == "zeroext",
        Scalar::Int(int) if int.bits() < 32 => {
            let expected = if int.signed() { "signext" } else { "zeroext" };
            if internal {
                extension.is_empty() || extension == expected
            } else if target_extends {
                extension == expected
            } else {
                extension.is_empty()
            }
        }
        _ => extension.is_empty(),
    }
}

/// Names a library's function, and how it is called.
pub(super) fn external(name: &str, args: &[(Type, String)], result: (&Type, &str)) -> String {
    let args = args.iter().map(|(ty, how)| format!("{ty:?} {how}"));
    let args = args.collect::<Vec<_>>().join(",");
    format!("{name}({args})->{:?} {}", result.0, result.1)
}

const _: () = assert!(RAN == 0 && STACK_OVERFLOW == 4);
