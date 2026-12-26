//! Proves that LLVM IR does what the MIR it came from does.
//!
//! It is proved for each function alone, for every argument and everything in
//! memory: both return the same status, leave the same in memory, and read
//! nothing that the other does not. A call does the same in both if it gets
//! the same, which the proof of its callee justifies. So does one iteration of
//! a loop, if both started it with the same values.
//!
//! What this trusts:
//!
//! - MIR breaks no rule, which the borrow checker promises and
//!   [`Program`](super::Program) tests.
//! - The rules in `semantics.rs`, those that simplify `terms.rs`, and z3.
//! - LLVM, which goes on to optimize the IR and emit machine code.
//!
//! It takes an address to be a number, so it does not show that the IR reaches
//! each value through the pointer that LLVM expects. That follows where both
//! compute an address alike, which they do unless z3 is needed to see that two
//! addresses are the same.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use inkwell::values::FunctionValue;
use salsa::Database;

use super::emitted::{self, Context, Results, external, type_of};
use super::ir::{self, Type};
use super::paths::{self, Behavior, End, Exit, Names, stored};
use super::semantics::{ADDRESS, Prim};
use super::solver::{Answer, Solver};
use super::terms::{Term, Terms};
use crate::db::{Def, Project};
use crate::library::NOX;
use crate::link::log_site;
use crate::llvm::Built;
use crate::manifest::Manifest;
use crate::mir::{Arg, Callee, Function, Scalar, Site, Stmt};
use crate::types::Int;

/// A function in LLVM IR and what it came from.
pub(crate) struct Unit<'db> {
    /// What LLVM calls it.
    pub name: String,
    pub body: Cow<'db, Function<'db>>,
    pub def: Def<'db>,
    /// It returns its result as its status.
    pub is_step: bool,
    /// The number of its first log site.
    pub first_site: usize,
}

/// What a module came from.
pub(crate) struct Origin<'db> {
    pub db: &'db dyn Database,
    pub units: Vec<Unit<'db>>,
    /// The LLVM function of each that is called.
    pub functions: HashMap<Callee<'db>, String>,
    pub manifest: Manifest,
    /// Whether calls extend narrow integers.
    pub extends: bool,
}

impl<'db> Origin<'db> {
    pub fn new(db: &'db dyn Database, built: &Built<'_, 'db>) -> Self {
        let name = |value: &FunctionValue<'_>| value.get_name().to_string_lossy().into_owned();
        let units = built.origin.units.iter().map(|unit| Unit {
            name: name(&unit.value),
            body: unit.body.clone(),
            def: unit.def,
            is_step: unit.is_step,
            first_site: unit.first_site,
        });
        let functions = built.origin.functions.iter();
        Origin {
            db,
            units: units.collect(),
            functions: functions
                .map(|(callee, value)| (*callee, name(value)))
                .collect(),
            manifest: built.manifest.clone(),
            extends: built.origin.extends,
        }
    }
}

/// How LLVM prints a module.
pub(crate) fn text(built: &Built<'_, '_>) -> String {
    built.module.print_to_string().to_string()
}

/// What was proved.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Proof {
    /// The functions that do what their MIR says.
    pub proven: Vec<String>,
    /// Those that this could not decide about, and why.
    pub unproven: Vec<(String, String)>,
}

/// Why a function has no proof.
enum Failure {
    /// It does something else.
    Differs(String),
    Unknown(String),
}

/// Compares every function with what LLVM prints before it optimizes.
///
/// # Errors
///
/// Returns how a function differs from its MIR, which is a bug in the backend.
pub(crate) fn prove(origin: &Origin<'_>, text: &str) -> Result<Proof, String> {
    let mut proof = Proof::default();
    let module = match ir::parse(text) {
        Ok(module) => module,
        Err(why) => {
            let names = origin.units.iter().map(|unit| unit.name.clone());
            proof.unproven = names.map(|name| (name, why.clone())).collect();
            return Ok(proof);
        }
    };
    let mut solver = Solver::default();
    let named: HashMap<_, _> = origin.units.iter().map(|u| (&u.name, u)).collect();
    if let Some(extra) = module
        .functions
        .iter()
        .find(|f| !named.contains_key(&f.name))
    {
        return Err(format!("`{}` comes from nowhere", extra.name));
    }
    for unit in &origin.units {
        match prove_unit(origin, &module, unit, &mut solver) {
            Ok(()) => proof.proven.push(unit.name.clone()),
            Err(Failure::Unknown(why)) => proof.unproven.push((unit.name.clone(), why)),
            Err(Failure::Differs(how)) => {
                return Err(format!("`{}` is not compiled correctly: {how}", unit.name));
            }
        }
    }
    Ok(proof)
}

fn prove_unit(
    origin: &Origin<'_>,
    module: &ir::Module,
    unit: &Unit<'_>,
    solver: &mut Solver,
) -> Result<(), Failure> {
    let function = module.functions.iter().find(|f| f.name == unit.name);
    let function = function.ok_or_else(|| Failure::Differs("it is missing".into()))?;
    check_sites(origin, unit)?;
    let mut terms = Terms::default();
    let project = Project::get(origin.db);
    let kernels = &origin.manifest.kernels;
    let extends = origin.extends;
    let external = |library: u32, index: u32, args: &[Scalar], result: Option<Scalar>| {
        let library = &project.libraries(origin.db)[library as usize];
        let mut exports = library.exports.iter();
        let name = exports.find(|(_, other)| **other == index);
        let name = name.map(|(name, _)| name.as_str()).unwrap_or_default();
        // The host has nox's functions, and the linker finds the others.
        let is_nox = library.name == NOX.name;
        assert!(!is_nox || kernels.iter().any(|kernel| kernel == name));
        let args: Vec<_> = args.iter().map(|arg| passed(*arg, extends)).collect();
        let (ty, how) = result.map_or((Type::Void, ""), |result| {
            let (ty, _) = passed(result, extends);
            (ty, extension(result, extends))
        });
        external(name, &args, (&ty, how))
    };
    let names = Names {
        functions: &origin.functions,
        external: &external,
        first_site: unit.first_site as u64,
    };
    let unknown = Failure::Unknown;
    let ours = paths::walk(&mut terms, &unit.body, &names, unit.is_step).map_err(unknown)?;
    let results: Results = origin
        .units
        .iter()
        .map(|unit| {
            let result = unit.body.result.filter(|_| !unit.is_step);
            (unit.name.clone(), result)
        })
        .collect();
    let context = Context {
        module,
        from: &unit.body,
        is_step: unit.is_step,
        results: &results,
        kernels,
    };
    let theirs = emitted::walk(&mut terms, function, &context).map_err(unknown)?;
    let mut claims = Claims {
        terms: &mut terms,
        solver,
    };
    for (path, test) in &theirs.required {
        claims.check(path, *test, "it does something undefined")?;
    }
    claims.compare_reads(&ours, &theirs.behavior)?;
    claims.compare_exits(&ours, &theirs.behavior)
}

/// Checks that each log site has the number that the manifest gives it.
fn check_sites(origin: &Origin<'_>, unit: &Unit<'_>) -> Result<(), Failure> {
    let mut sites = Vec::new();
    find_sites(&unit.body.body, &mut sites);
    let log = origin.manifest.log.iter().flat_map(|log| &log.sites);
    let found: Vec<_> = log.skip(unit.first_site).take(sites.len()).collect();
    let same = sites.iter().zip(&found);
    let mut same = same.map(|(site, found)| log_site(origin.db, unit.def, site) == **found);
    if found.len() != sites.len() || !same.all(|same| same) {
        return Err(Failure::Differs("the manifest has other log sites".into()));
    }
    Ok(())
}

fn find_sites<'a>(stmts: &'a [Stmt<'_>], sites: &mut Vec<&'a Site>) {
    for stmt in stmts {
        match stmt {
            Stmt::Loop(body) => find_sites(body, sites),
            Stmt::If { then, orelse, .. } => {
                find_sites(then, sites);
                find_sites(orelse, sites);
            }
            Stmt::Call { args, .. } => sites.extend(args.iter().filter_map(|arg| match arg {
                Arg::Site(site) => Some(site),
                _ => None,
            })),
            _ => {}
        }
    }
}

/// How C passes a scalar, on a machine whose addresses have 64 bits.
fn passed(scalar: Scalar, extends: bool) -> (Type, String) {
    let ty = match scalar {
        Scalar::Int(Int::Usize) => Type::Int(ADDRESS),
        scalar => type_of(scalar),
    };
    (ty, extension(scalar, extends).into())
}

fn extension(scalar: Scalar, extends: bool) -> &'static str {
    match scalar {
        Scalar::Bool => "zeroext",
        Scalar::Int(int) if int.bits() < 32 && extends => {
            if int.signed() {
                "signext"
            } else {
                "zeroext"
            }
        }
        _ => "",
    }
}

struct Claims<'a> {
    terms: &'a mut Terms,
    solver: &'a mut Solver,
}

impl Claims<'_> {
    /// Shows that `test` is true whenever all of `path` is.
    fn check(&mut self, path: &[Term], test: Term, what: &str) -> Result<(), Failure> {
        if self.terms.follows(path, test) {
            return Ok(());
        }
        let path = self.terms.all(path);
        self.claim(path, test, || what.into())
    }

    fn claim(&mut self, given: Term, test: Term, what: impl Fn() -> String) -> Result<(), Failure> {
        let not = self.terms.not(given);
        let claim = self.terms.prim(Prim::Or, &[not, test]);
        match self.solver.holds(self.terms, claim) {
            Ok(Answer::Holds) => Ok(()),
            Ok(Answer::Fails) => Err(Failure::Differs(what())),
            Ok(Answer::Unknown) => Err(Failure::Unknown(format!(
                "z3 does not know whether {}",
                what()
            ))),
            Err(why) => Err(Failure::Unknown(why)),
        }
    }

    /// Both read the same, since a read can fail even if nothing uses it.
    fn compare_reads(&mut self, ours: &Behavior, theirs: &Behavior) -> Result<(), Failure> {
        let known: HashSet<_> = ours.reads.iter().collect();
        for read in theirs.reads.iter().filter(|read| !known.contains(read)) {
            // Then it reads what one of ours does whenever it gets there.
            let mut any = self.terms.truth(false);
            for ours in ours.reads.iter().filter(|ours| ours.from == read.from) {
                if self.terms.bits(ours.value) != self.terms.bits(read.value) {
                    continue;
                }
                let same = self.terms.equal(ours.at, read.at);
                let path = self.terms.all(&ours.path);
                let both = self.terms.and(path, same);
                any = self.terms.prim(Prim::Or, &[any, both]);
            }
            let what = format!("only LLVM reads {}", self.terms.show(read.at, 4));
            self.check(&read.path, any, &what)?;
        }
        Ok(())
    }

    fn compare_exits(&mut self, ours: &Behavior, theirs: &Behavior) -> Result<(), Failure> {
        // An exit nearly always has one with the same path in the other.
        let mut by_path: HashMap<_, Vec<usize>> = HashMap::new();
        for (i, exit) in ours.exits.iter().enumerate() {
            let key = (exit.state.from, exit.state.path.clone());
            by_path.entry(key).or_default().push(i);
        }
        let mut matched = HashSet::new();
        let mut rest = Vec::new();
        for theirs in &theirs.exits {
            let key = (theirs.state.from, theirs.state.path.clone());
            // Those with the same path cannot both be reached.
            match by_path.get(&key).map(Vec::as_slice) {
                Some([i]) => {
                    matched.insert(*i);
                    let path = self.terms.all(&theirs.state.path);
                    self.compare(&ours.exits[*i], theirs, path)?;
                }
                _ => rest.push(theirs),
            }
        }
        let left = ours.exits.iter().enumerate();
        let left: Vec<_> = left.filter(|(i, _)| !matched.contains(i)).collect();
        if rest.is_empty() && !left.is_empty() {
            // Then those that matched have to be all that can happen.
            for (_, exit) in left {
                let never = self.terms.truth(false);
                let path = exit.state.path.clone();
                if !matches!(exit.end, End::Never) {
                    self.check(&path, never, "it leaves out a path")?;
                }
            }
            return Ok(());
        }
        for theirs in rest {
            let path = self.terms.all(&theirs.state.path);
            let mut any = self.terms.truth(false);
            for ours in &ours.exits {
                if ours.state.from != theirs.state.from {
                    continue;
                }
                let other = self.terms.all(&ours.state.path);
                any = self.terms.prim(Prim::Or, &[any, other]);
                let both = self.terms.and(path, other);
                self.compare(ours, theirs, both)?;
            }
            self.claim(path, any, || "it has another path".into())?;
        }
        Ok(())
    }

    /// Shows that two ends are the same if `both` can happen.
    fn compare(&mut self, ours: &Exit, theirs: &Exit, both: Term) -> Result<(), Failure> {
        let mut pairs = Vec::new();
        match (&ours.end, &theirs.end) {
            (End::Never, _) => return Ok(()),
            (
                End::Return { status, out },
                End::Return {
                    status: their_status,
                    out: their_out,
                },
            ) => {
                pairs.push(("status", *status, *their_status));
                if let Some(out) = out {
                    let theirs = their_out.unwrap_or(both);
                    pairs.push(("result", *out, theirs));
                }
            }
            (End::Loop(a), End::Loop(b)) if a == b => {
                let locals = ours.state.locals.iter().zip(&theirs.state.locals);
                for (a, b) in locals {
                    pairs.push(("local", stored(self.terms, *a), *b));
                }
            }
            (a, b) => {
                let never = self.terms.truth(false);
                let what = format!("it ends with {b:?}, not {a:?}");
                return self.claim(both, never, || what.clone());
            }
        }
        pairs.push(("memory", ours.state.memory, theirs.state.memory));
        for (what, a, b) in pairs {
            if a == b {
                continue;
            }
            let shown = (self.terms.show(a, 5), self.terms.show(b, 5));
            let what = || format!("its {what} is {}, not {}", shown.1, shown.0);
            if self.terms.sort(a) != self.terms.sort(b) {
                let never = self.terms.truth(false);
                self.claim(both, never, what)?;
                continue;
            }
            let same = self.terms.equal(a, b);
            self.claim(both, same, what)?;
        }
        Ok(())
    }
}
