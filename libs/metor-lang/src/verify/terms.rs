//! Values that stand for every value something could have.
//!
//! Equal terms are one term, so comparing two takes no time. Building one
//! also simplifies it, by rules that hold for all values, so two backends
//! that write the same thing slightly differently often get the same term.

use std::collections::HashMap;

use super::interpret::{self, Value};
use super::semantics::Prim;
use crate::types::Float;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) struct Term(u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Sort {
    Bits(u32),
    /// Everything in memory.
    Memory,
}

/// What a call does, which depends on memory and its arguments alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Effect {
    Status,
    Memory,
    /// A scalar of this many bits.
    Result(u32),
}

/// Memory comes first among the arguments of all but `Prim`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum Function {
    Prim(Prim),
    /// This many bits at an address.
    Load(u32),
    Store,
    /// To, from, and how many bytes.
    Move,
    /// Zeros how many bytes.
    Zero,
    Call(String, Effect),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum Node {
    Constant(u32, u64),
    /// Anything of its sort.
    Symbol(String, Sort),
    Apply(Function, Vec<Term>),
}

/// A float's bits, but the same ones for every NaN.
pub(super) fn one_nan(float: Float, bits: u64) -> u64 {
    match float {
        Float::F32 if f32::from_bits(bits as u32).is_nan() => f32::NAN.to_bits().into(),
        Float::F64 if f64::from_bits(bits).is_nan() => f64::NAN.to_bits(),
        _ => bits,
    }
}

#[derive(Default)]
pub(super) struct Terms {
    nodes: Vec<(Node, Sort)>,
    known: HashMap<Node, Term>,
}

impl Terms {
    pub(super) fn node(&self, term: Term) -> &Node {
        &self.nodes[term.0 as usize].0
    }

    pub(super) fn sort(&self, term: Term) -> Sort {
        self.nodes[term.0 as usize].1
    }

    pub(super) fn bits(&self, term: Term) -> u32 {
        match self.sort(term) {
            Sort::Bits(bits) => bits,
            Sort::Memory => unreachable!("memory is not a number"),
        }
    }

    fn intern(&mut self, node: Node, sort: Sort) -> Term {
        if let Some(term) = self.known.get(&node) {
            return *term;
        }
        let term = Term(self.nodes.len() as u32);
        self.nodes.push((node.clone(), sort));
        self.known.insert(node, term);
        term
    }

    pub(super) fn constant(&mut self, bits: u32, value: u64) -> Term {
        let value = value & (u64::MAX >> (64 - bits));
        self.intern(Node::Constant(bits, value), Sort::Bits(bits))
    }

    pub(super) fn symbol(&mut self, name: impl Into<String>, sort: Sort) -> Term {
        self.intern(Node::Symbol(name.into(), sort), sort)
    }

    /// The value of a constant.
    pub(super) fn value(&self, term: Term) -> Option<u64> {
        match self.node(term) {
            Node::Constant(_, value) => Some(*value),
            _ => None,
        }
    }

    pub(super) fn load(&mut self, bits: u32, memory: Term, at: Term) -> Term {
        self.intern(
            Node::Apply(Function::Load(bits), vec![memory, at]),
            Sort::Bits(bits),
        )
    }

    /// Memory after `function` changed it.
    pub(super) fn change(&mut self, function: Function, args: Vec<Term>) -> Term {
        self.intern(Node::Apply(function, args), Sort::Memory)
    }

    pub(super) fn call(&mut self, name: &str, effect: Effect, args: &[Term]) -> Term {
        let sort = match effect {
            Effect::Status => Sort::Bits(32),
            Effect::Memory => Sort::Memory,
            Effect::Result(bits) => Sort::Bits(bits),
        };
        let function = Function::Call(name.into(), effect);
        self.intern(Node::Apply(function, args.to_vec()), sort)
    }

    pub(super) fn truth(&mut self, value: bool) -> Term {
        self.constant(1, value.into())
    }

    pub(super) fn not(&mut self, term: Term) -> Term {
        let one = self.constant(1, 1);
        self.prim(Prim::Xor, &[term, one])
    }

    pub(super) fn and(&mut self, a: Term, b: Term) -> Term {
        self.prim(Prim::And, &[a, b])
    }

    /// Whether all of these are true.
    pub(super) fn all(&mut self, terms: &[Term]) -> Term {
        let yes = self.truth(true);
        terms.iter().fold(yes, |a, b| self.and(a, *b))
    }

    pub(super) fn equal(&mut self, a: Term, b: Term) -> Term {
        self.prim(Prim::Eq, &[a, b])
    }

    pub(super) fn select(&mut self, test: Term, a: Term, b: Term) -> Term {
        self.prim(Prim::Select, &[test, a, b])
    }

    /// Whether `test` is one of `known`, or is made of them.
    pub(super) fn follows(&mut self, known: &[Term], test: Term) -> bool {
        if self.value(test) == Some(1) || known.contains(&test) {
            return true;
        }
        let Node::Apply(Function::Prim(prim), args) = self.node(test).clone() else {
            return false;
        };
        match prim {
            Prim::And => args.iter().all(|arg| self.follows(known, *arg)),
            Prim::Or => args.iter().any(|arg| self.follows(known, *arg)),
            // `not (a and b)`.
            Prim::Xor if self.value(args[1]) == Some(1) => match self.node(args[0]).clone() {
                Node::Apply(Function::Prim(Prim::And), inner) if self.bits(inner[0]) == 1 => {
                    inner.iter().any(|arg| {
                        let not = self.not(*arg);
                        self.follows(known, not)
                    })
                }
                _ => false,
            },
            _ => false,
        }
    }

    pub(super) fn prim(&mut self, prim: Prim, args: &[Term]) -> Term {
        let mut args = args.to_vec();
        if let Some(term) = self.fold(prim, &args) {
            return term;
        }
        let commutes = matches!(
            prim,
            Prim::Add | Prim::Mul | Prim::And | Prim::Or | Prim::Xor | Prim::Eq
        );
        // Constants go last, and otherwise older terms first.
        if commutes {
            args.sort_unstable_by_key(|term| (self.value(*term).is_some(), *term));
        }
        if let Some(term) = self.simplify(prim, &args) {
            return term;
        }
        let sort = match prim {
            Prim::Eq | Prim::ULt | Prim::SLt => Sort::Bits(1),
            Prim::FEq(_) | Prim::FLt(_) | Prim::FLe(_) => Sort::Bits(1),
            Prim::Trunc(bits) | Prim::ZExt(bits) | Prim::SExt(bits) => Sort::Bits(bits),
            Prim::FToS(_, bits) | Prim::FToU(_, bits) => Sort::Bits(bits),
            Prim::SToF(_, to) | Prim::UToF(_, to) | Prim::FToF(_, to) => {
                Sort::Bits(super::semantics::float_width(to))
            }
            Prim::Select => self.sort(args[1]),
            _ => self.sort(args[0]),
        };
        self.intern(Node::Apply(Function::Prim(prim), args), sort)
    }

    /// Works out an operation on constants.
    fn fold(&mut self, prim: Prim, args: &[Term]) -> Option<Term> {
        let mut values = Vec::with_capacity(args.len());
        for arg in args {
            let Node::Constant(bits, value) = self.node(*arg) else {
                return None;
            };
            values.push(Value::new(*bits, *value));
        }
        let divides = matches!(prim, Prim::UDiv | Prim::URem | Prim::SDiv | Prim::SRem);
        if divides {
            let divisor = values[1].raw.at;
            if divisor == 0 || divisor == u64::MAX >> (64 - values[1].bits) {
                return None;
            }
        }
        let value = interpret::compute(prim, &values);
        // Which NaN it is means nothing, so there is one.
        let bits = match prim {
            Prim::FAdd(float)
            | Prim::FSub(float)
            | Prim::FMul(float)
            | Prim::FDiv(float)
            | Prim::FMin(float)
            | Prim::FMax(float)
            | Prim::FSqrt(float)
            | Prim::FNeg(float)
            | Prim::FToF(_, float) => one_nan(float, value.raw.at),
            _ => value.raw.at,
        };
        Some(self.constant(value.bits, bits))
    }

    fn simplify(&mut self, prim: Prim, args: &[Term]) -> Option<Term> {
        let last = *args.last().expect("every operation has one");
        let last_value = self.value(last);
        let first = args[0];
        match (prim, args) {
            (Prim::Select, [test, a, b]) => return self.simplify_select(*test, *a, *b),
            (Prim::Eq | Prim::ULt | Prim::SLt | Prim::Xor | Prim::Sub, [a, b]) if a == b => {
                let bits = match self.sort(first) {
                    Sort::Bits(bits) if matches!(prim, Prim::Xor | Prim::Sub) => bits,
                    _ => 1,
                };
                return Some(self.constant(bits, (prim == Prim::Eq).into()));
            }
            (Prim::And | Prim::Or, [a, b]) if a == b => return Some(first),
            (Prim::And, [a, b]) if self.sort(first) == Sort::Bits(1) && self.not(*a) == *b => {
                return Some(self.truth(false));
            }
            _ => {}
        }
        let Sort::Bits(bits) = self.sort(last) else {
            return None;
        };
        let ones = u64::MAX >> (64 - bits);
        match (prim, last_value) {
            (Prim::Add | Prim::Sub | Prim::Or | Prim::Xor, Some(0)) => Some(first),
            (Prim::Mul | Prim::And, Some(0)) => Some(last),
            (Prim::Mul, Some(1)) => Some(first),
            (Prim::And, Some(x)) if x == ones => Some(first),
            (Prim::Or, Some(x)) if x == ones => Some(last),
            (Prim::Add, Some(x)) => match self.node(first).clone() {
                Node::Apply(Function::Prim(Prim::Add), inner) => {
                    let by = self.value(inner[1])?;
                    let by = self.constant(bits, by.wrapping_add(x));
                    Some(self.prim(Prim::Add, &[inner[0], by]))
                }
                _ => None,
            },
            (Prim::Xor, Some(1)) if bits == 1 => match self.node(first) {
                Node::Apply(Function::Prim(Prim::Xor), inner) if inner[1] == last => Some(inner[0]),
                _ => None,
            },
            (Prim::Eq, Some(1)) if bits == 1 => Some(first),
            (Prim::Eq, Some(0)) if bits == 1 => Some(self.not(first)),
            (Prim::Eq, Some(x)) => match self.node(first).clone() {
                Node::Apply(Function::Prim(Prim::ZExt(_)), inner) => {
                    let old = self.bits(inner[0]);
                    if x > u64::MAX >> (64 - old) {
                        return Some(self.truth(false));
                    }
                    let x = self.constant(old, x);
                    Some(self.equal(inner[0], x))
                }
                // One of two constants, or a constant or something else.
                Node::Apply(Function::Prim(Prim::Select), inner) => {
                    let (test, a, b) = (inner[0], inner[1], inner[2]);
                    let known = self.value(a).is_some() || self.value(b).is_some();
                    known.then(|| {
                        let (a, b) = (self.equal(a, last), self.equal(b, last));
                        self.select(test, a, b)
                    })
                }
                _ => None,
            },
            (Prim::Trunc(to) | Prim::ZExt(to) | Prim::SExt(to), _) if to == bits => Some(first),
            (Prim::Trunc(to) | Prim::ZExt(to), _) => match self.node(first).clone() {
                Node::Apply(Function::Prim(Prim::ZExt(_)), inner) => {
                    let old = self.bits(inner[0]);
                    let prim = if to < old {
                        Prim::Trunc(to)
                    } else {
                        Prim::ZExt(to)
                    };
                    Some(self.prim(prim, &inner))
                }
                _ => None,
            },
            _ => None,
        }
    }

    fn simplify_select(&mut self, test: Term, a: Term, b: Term) -> Option<Term> {
        if a == b {
            return Some(a);
        }
        if let Some(test) = self.value(test) {
            return Some(if test != 0 { a } else { b });
        }
        if let Node::Apply(Function::Prim(Prim::Xor), inner) = self.node(test).clone() {
            return (self.value(inner[1]) == Some(1)).then(|| self.select(inner[0], b, a));
        }
        if self.sort(a) != Sort::Bits(1) {
            return self.select_narrow(test, a, b);
        }
        match (self.value(a), self.value(b)) {
            (Some(1), _) => Some(self.prim(Prim::Or, &[test, b])),
            (Some(_), _) => {
                let test = self.not(test);
                Some(self.and(test, b))
            }
            (_, Some(0)) => Some(self.and(test, a)),
            (_, Some(_)) => {
                let test = self.not(test);
                Some(self.prim(Prim::Or, &[test, a]))
            }
            _ => None,
        }
    }

    /// Chooses before extending, since a `bool` in memory is a byte.
    fn select_narrow(&mut self, test: Term, a: Term, b: Term) -> Option<Term> {
        let inner = |terms: &Self, term: Term| match terms.node(term) {
            Node::Apply(Function::Prim(Prim::ZExt(_)), inner) => Some(inner[0]),
            _ => None,
        };
        let (x, y) = (inner(self, a), inner(self, b));
        let bits = self.bits(x.or(y)?);
        let mut narrow = |known: Option<Term>, term: Term| match (known, self.value(term)) {
            (Some(term), _) => (self.bits(term) == bits).then_some(term),
            (None, Some(value)) if value <= u64::MAX >> (64 - bits) => {
                Some(self.constant(bits, value))
            }
            _ => None,
        };
        let (x, y) = (narrow(x, a)?, narrow(y, b)?);
        let wide = self.bits(a);
        let value = self.select(test, x, y);
        Some(self.prim(Prim::ZExt(wide), &[value]))
    }

    /// Writes a term out, down to `depth` operations.
    pub(super) fn show(&self, term: Term, depth: u32) -> String {
        match self.node(term) {
            Node::Constant(_, value) => format!("{value:#x}"),
            Node::Symbol(name, _) => name.clone(),
            Node::Apply(..) if depth == 0 => "…".into(),
            Node::Apply(function, args) => {
                let args = args.iter().map(|arg| self.show(*arg, depth - 1));
                let args = args.collect::<Vec<_>>().join(", ");
                match function {
                    Function::Prim(prim) => format!("{prim:?}({args})"),
                    Function::Call(name, effect) => format!("{name}.{effect:?}({args})"),
                    function => format!("{function:?}({args})"),
                }
            }
        }
    }
}
