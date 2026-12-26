//! Symbolic equivalence checker comparing unoptimized LLVM IR against MIR.
//!
//! Each function is verified independently over symbolic arguments and memory:
//! both representations must return the same status and output value, produce
//! the same memory state, and perform the same memory reads. Calls rely on
//! modular verification of their callees, and loops are checked inductively
//! over one iteration from an arbitrary state.
//!
//! Trusted computing base and assumptions:
//!
//! - MIR soundness (checked by the borrow checker and tested with [`Program`](super::Program)).
//! - The MIR semantics in `semantics.rs`, term rewrites in `terms.rs`, and z3.
//! - The [`Origin`] mapping produced by the LLVM backend (function names,
//!   `is_step` flags, ABI `extends` flag, and manifest metadata).
//! - LLVM's downstream optimizer and machine code generator.
//!
//! Addresses are modeled as 64-bit bitvectors without provenance, so the proof
//! does not check LLVM pointer provenance beyond identical address arithmetic.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use inkwell::values::FunctionValue;
use salsa::Database;

use super::emitted::{self, Context, Results, external, type_of};
use super::ir::{self, Type};
use super::paths::{self, Behavior, CalleeNames, End, Exit, stored};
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
    pub(crate) fn new(db: &'db dyn Database, built: &Built<'_, 'db>) -> Self {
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
    let module = ir::parse(text).map_err(|why| format!("invalid emitted LLVM IR: {why}"))?;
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
    let missing_kernel = std::cell::Cell::new(false);
    let external = |library: u32, index: u32, args: &[Scalar], result: Option<Scalar>| {
        let library = &project.libraries(origin.db)[library as usize];
        let mut exports = library.exports.iter();
        let name = exports.find(|(_, other)| **other == index);
        let name = name.map(|(name, _)| name.as_str()).unwrap_or_default();
        // The host provides `nox` kernels; the linker resolves other libraries.
        let is_nox = library.name == NOX.name;
        if is_nox && !kernels.iter().any(|kernel| kernel == name) {
            missing_kernel.set(true);
        }
        let args: Vec<_> = args.iter().map(|arg| passed(*arg, extends)).collect();
        let (ty, how) = result.map_or((Type::Void, ""), |result| {
            let (ty, _) = passed(result, extends);
            (ty, extension(result, extends))
        });
        external(name, &args, (&ty, how))
    };
    let names = CalleeNames {
        functions: &origin.functions,
        external: &external,
        first_site: unit.first_site as u64,
    };
    let ours =
        paths::walk(&mut terms, &unit.body, &names, unit.is_step).map_err(Failure::Unknown)?;
    if missing_kernel.get() {
        return Err(Failure::Differs(
            "manifest is missing a required `nox` kernel".into(),
        ));
    }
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
        extends: origin.extends,
        results: &results,
        kernels,
    };
    let theirs = emitted::walk(&mut terms, function, &context).map_err(Failure::Differs)?;
    let mut claims = Claims {
        terms: &mut terms,
        solver,
    };
    for (path, test) in &theirs.required {
        claims.require_follows(path, *test, "it does something undefined")?;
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
    /// Shows that `test` holds whenever every predicate in `path` holds.
    fn require_follows(&mut self, path: &[Term], test: Term, what: &str) -> Result<(), Failure> {
        if self.terms.follows(path, test) {
            return Ok(());
        }
        let path = self.terms.all(path);
        self.ask_solver(path, test, || what.into())
    }

    fn ask_solver(
        &mut self,
        given: Term,
        test: Term,
        what: impl Fn() -> String,
    ) -> Result<(), Failure> {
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

    /// Verifies that every LLVM memory read corresponds to a MIR read of the
    /// same address, width, and memory state (rejecting speculative reads
    /// before initialization or writes).
    fn compare_reads(&mut self, ours: &Behavior, theirs: &Behavior) -> Result<(), Failure> {
        let known: HashSet<_> = ours.reads.iter().collect();
        for read in theirs.reads.iter().filter(|read| !known.contains(read)) {
            let mut any = self.terms.truth(false);
            for ours in ours.reads.iter().filter(|ours| ours.from == read.from) {
                if self.terms.bits(ours.value) != self.terms.bits(read.value) {
                    continue;
                }
                let same_addr = self.terms.equal(ours.at, read.at);
                let same_mem = self.terms.equal(ours.memory, read.memory);
                let path = self.terms.all(&ours.path);
                let both = self.terms.and(path, same_addr);
                let both = self.terms.and(both, same_mem);
                any = self.terms.prim(Prim::Or, &[any, both]);
            }
            let what = format!("only LLVM reads {}", self.terms.show(read.at, 4));
            self.require_follows(&read.path, any, &what)?;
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
        for theirs in &rest {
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
            self.ask_solver(path, any, || "it has another path".into())?;
        }
        // Always check that every unmatched reachable MIR exit is covered by
        // some LLVM exit (not only when `rest` is empty).
        for (i, exit) in ours.exits.iter().enumerate() {
            if matched.contains(&i) || matches!(exit.end, End::Never) {
                continue;
            }
            let path = self.terms.all(&exit.state.path);
            let mut any = self.terms.truth(false);
            for their_exit in &theirs.exits {
                if their_exit.state.from != exit.state.from {
                    continue;
                }
                let other = self.terms.all(&their_exit.state.path);
                any = self.terms.prim(Prim::Or, &[any, other]);
            }
            self.ask_solver(path, any, || "it leaves out a path".into())?;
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
                match (out, their_out) {
                    (Some(out), Some(their_out)) => pairs.push(("result", *out, *their_out)),
                    (Some(_), None) => {
                        let never = self.terms.truth(false);
                        return self.ask_solver(both, never, || "LLVM omitted return value".into());
                    }
                    (None, Some(_)) => {
                        let never = self.terms.truth(false);
                        return self.ask_solver(both, never, || {
                            "LLVM wrote unexpected return value".into()
                        });
                    }
                    (None, None) => {}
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
                return self.ask_solver(both, never, || what.clone());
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
                self.ask_solver(both, never, what)?;
                continue;
            }
            let same = self.terms.equal(a, b);
            self.ask_solver(both, same, what)?;
        }
        Ok(())
    }
}
