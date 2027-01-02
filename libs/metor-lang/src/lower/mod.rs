//! Checks a function body and lowers it to MIR.
//!
//! One pass does both: it knows the type of every expression as it lowers it,
//! and nothing else needs a typed tree yet. Statements land in `out` as they
//! are lowered. An expression that needs statements of its own, such as a
//! call, puts them there first and refers to the result.
//!
//! It also records what happens to each variable in `events`, which the borrow
//! checker reads once the body is lowered.

mod arrays;
mod calls;
mod convert;
mod expressions;
mod format;
mod generics;
mod logs;
mod math;
mod memory;
mod patterns;
#[cfg(feature = "repl")]
mod repl;
mod sequences;
mod statements;
mod text;
mod with;

use std::collections::{BTreeSet, HashMap};

use salsa::{Database, SalsaValue};

use crate::borrow::{Checker, Event, Label, Moved, Path, Root, RootKind};
use crate::db::{Def, GenericArg, Instance, SourceFile, host_decorator, resolve};
use crate::mir::{Borrow, Expr, ExprKind as M, Function, Local, Note, Op, Place, Scalar, Stmt};
use crate::node::{self, Extent, Slot};
use crate::syntax::{
    self, BinaryOp, ClassKind, CompareOp, Error, ExprKind, Head, Real, Span, StmtKind,
};
use crate::types;
use crate::types::{
    Dim, F64, Float, Int, Layout, Lends, Mode, Param, Ty, checked_as, class, enumeration, layout,
    reaches_itself, read_type, signature, size, struct_layout, union_tag,
};

/// The most elements an array can have and be compared.
const MAX_COMPARED: u32 = 16;

#[derive(Debug, PartialEq, SalsaValue)]
pub(crate) struct Lowered<'db> {
    /// Meaningless if the project has errors.
    pub function: Function<'db>,
    pub errors: Vec<Error>,
    /// Whether it has an error that only the definition it came from reports.
    pub hid: bool,
    /// The generic functions it calls.
    pub instances: Vec<Instance<'db>>,
    /// The parts of its memory, if it is a node that has one, in order.
    pub slots: Vec<Slot<'db>>,
    /// How much those take, without padding at the end.
    pub extent: Extent,
    /// The type of the last value that the REPL shows.
    #[cfg(feature = "repl")]
    pub shown: Option<Ty<'db>>,
}

/// Lowers a function's body.
#[salsa::tracked]
pub fn lower<'db>(db: &'db dyn Database, instance: Instance<'db>) -> Lowered<'db> {
    let def = instance.def(db);
    let sig = signature(db, instance);
    let mut lower = Lower::given(db, instance);
    let params = lower.locals.len();
    if matches!(def.head(db), Head::Function(head) if head.external.is_some()) {
        lower.check_external(instance, params);
        return lower.finish(params);
    }
    lower.block(def.body(db));
    let ends = lower.flow.reachable;
    if ends {
        lower.check_init(Span::default());
    }
    match &sig.returns {
        Ty::None | Ty::Error => {}
        ty @ Ty::Option(_) if ends => {
            let to = Place::local(0);
            lower.store(&to, ty, Value::none(), Span::default());
        }
        ty if ends => {
            let shown = match (ty, sig.lends) {
                (Ty::Slice(ty), Some(_)) => ty.display(db),
                _ => ty.display(db),
            };
            let message = format!("not every path returns a `{shown}`");
            lower.error(Span::default(), message);
        }
        _ => {}
    }
    let checker = Checker {
        db,
        roots: &lower.roots,
    };
    let borrows = checker.check(&lower.events);
    lower.errors.extend(borrows);
    lower.finish(params)
}

/// The type that the last `return` of a function's body has when nothing asks
/// for one, whatever the function says it returns.
#[salsa::tracked]
pub fn returned<'db>(db: &'db dyn Database, instance: Instance<'db>) -> Ty<'db> {
    let [before @ .., last] = instance.def(db).body(db) else {
        return Ty::None;
    };
    let StmtKind::Return(Some(value)) = &last.kind else {
        return Ty::None;
    };
    let mut lower = Lower::given(db, instance);
    lower.block(before);
    lower.probe(value)
}

/// Lowers a function that writes the defaults of a class's fields to its one
/// argument.
#[salsa::tracked]
pub fn default_fields<'db>(db: &'db dyn Database, class: Instance<'db>) -> Function<'db> {
    let mut lower = Lower::new(db, class.def(db).file(db), Ty::Struct(class));
    lower.fill_fields(class, &[], Span::default(), &Place::local(0));
    lower.finish(1).function
}

/// Lays the parameters that have defaults out as a C struct. Also gives where
/// each parameter is in that, if it is there.
#[salsa::tracked]
pub fn default_layout<'db>(
    db: &'db dyn Database,
    instance: Instance<'db>,
) -> (Vec<Option<u32>>, Layout) {
    let params = &signature(db, instance).params;
    let there = params.iter().filter(|param| param.default.is_some());
    let layout = struct_layout(db, there.map(|param| &param.ty));
    let mut offsets = layout.offsets.iter().copied();
    let place = |param: &Param<'db>| param.default.as_ref().and_then(|_| offsets.next());
    (params.iter().map(place).collect(), layout)
}

/// Lowers a function that writes the defaults of another's parameters to its
/// one argument.
#[salsa::tracked]
pub fn default_params<'db>(db: &'db dyn Database, instance: Instance<'db>) -> Function<'db> {
    let (offsets, layout) = default_layout(db, instance);
    let mut lower = Lower::with_out_pointer(db, instance.def(db).file(db), layout.size.size);
    lower.generics = instance.generic_bindings(db);
    let params = &signature(db, instance).params;
    for (param, offset) in params.iter().zip(offsets) {
        if let (Some(default), Some(offset)) = (&param.default, offset) {
            lower.lower_into(default, &param.ty, &Place::local(0).offset_by(*offset));
        }
    }
    lower.zero_padding(&Place::local(0), layout);
    lower.finish(1).function
}

/// Lowers a function that fills in the memory of a node, given its address.
#[salsa::tracked]
pub fn default_memory<'db>(db: &'db dyn Database, instance: Instance<'db>) -> Lowered<'db> {
    let file = instance.def(db).file(db);
    let size = node::extent(db, instance).size.size;
    let mut lower = Lower::with_out_pointer(db, file, size);
    lower.memory = Memory::Value;
    lower.fill_memory(instance, 0);
    lower.finish(1)
}

/// Checks a constant, or the defaults in a definition's head. Its function is
/// meaningless.
///
/// Each use lowers them again, but reports nothing.
#[salsa::tracked]
pub fn check_values<'db>(db: &'db dyn Database, def: Def<'db>) -> Lowered<'db> {
    let mut lower = Lower::new(db, def.file(db), Ty::None);
    lower.memory = Memory::Value;
    match def.head(db) {
        head if host_decorator(head).is_some() => return lower.finish(0),
        Head::Const { .. } => {
            lower.constant(def, None, true);
            if lower.circular {
                let message = format!("`{}` needs its own value", def.name(db));
                lower.error(Span::default(), message);
            }
        }
        Head::Function(_) => {
            for instance in checked_as(db, def) {
                lower.generics = instance.generic_bindings(db);
                let params = signature(db, *instance).params.clone();
                let before = lower.errors.len();
                for param in &params {
                    if let Some(default) = &param.default {
                        let to = lower.temp(&param.ty);
                        lower.lower_into(default, &param.ty, &to);
                    }
                }
                if lower.errors.len() > before {
                    break;
                }
            }
        }
        Head::Alias(_) => return lower.finish(0),
        Head::Class(_) => {
            let versions = checked_as(db, def).iter();
            for instance in versions.filter(|_| !reaches_itself(db, def)) {
                lower.generics = instance.generic_bindings(db);
                let before = lower.errors.len();
                let fields = class(db, *instance).fields.iter();
                for field in fields.filter(|field| field.owner == *instance) {
                    if let Some(default) = &field.default {
                        let to = lower.temp(&field.ty);
                        lower.lower_into(default, &field.ty, &to);
                    }
                }
                if lower.errors.len() > before {
                    break;
                }
            }
        }
    }
    let checker = Checker {
        db,
        roots: &lower.roots,
    };
    let borrows = checker.check(&lower.events);
    lower.errors.extend(borrows);
    lower.finish(0)
}

/// How deep constants and defaults can be inside one another, and how many can
/// be inside one.
const MAX_NESTED: usize = 256;
const MAX_EXPANSIONS: u32 = 4_096;

struct Var<'db> {
    name: String,
    ty: Ty<'db>,
    /// A view's length is in the next local.
    local: u32,
    root: u32,
    /// How it was passed, if it was.
    param: Option<Mode>,
    /// Where `borrow` or a `with` made it, if one did.
    borrow: Option<Span>,
    /// Whether it starts with no fields, and has to be given them: `self` in
    /// `__init__`, or a `new[T]`.
    needs_field_init: bool,
}

/// Identifies a field of a variable that starts uninitialized (`__init__` or `new[T]`).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct FieldSlot {
    var: usize,
    field: usize,
}

/// A lowered method receiver together with its source span and event watermark.
struct Receiver<'db> {
    loc: Loc<'db>,
    span: Span,
    events_before: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LogicOp {
    And,
    Or,
}

/// Where a call of a node that leaves its memory out can keep it.
#[derive(Clone, Copy)]
enum Memory {
    /// Nowhere, because this function is not a node.
    None,
    /// Nowhere, because this is a constant or a default.
    Value,
    /// Nowhere, because this node has parameters for what it remembers.
    Declared,
    /// Where this local points.
    Param(u32),
}

/// A `with` whose body is being lowered.
#[derive(Clone, Copy)]
struct Scope {
    /// What it entered, by index into `vars`.
    entered: usize,
    /// The `new[T]` that it has to fill in.
    new: Option<usize>,
    /// How many loops it is in.
    loops: usize,
}

/// An expression, and what its type can depend on.
#[derive(PartialEq, Eq, Hash)]
struct Probed<'db> {
    /// Where it is in memory.
    at: usize,
    span: Span,
    /// The type parameters in scope.
    generics: Vec<(String, GenericArg<'db>)>,
    /// The variables known not to be `None`, by index into `vars`.
    present: BTreeSet<usize>,
}

/// What is known at a point in the function, by index into `vars`.
#[derive(Clone, Default)]
struct Flow {
    reachable: bool,
    assigned: BTreeSet<usize>,
    /// Optional variables known not to be `None`.
    present: BTreeSet<usize>,
    /// Fields that are set, of variables that start without them.
    fields: BTreeSet<FieldSlot>,
    /// Variables that may hold what a `case` copied out of something else.
    copies: BTreeSet<usize>,
}

impl Flow {
    fn join(self, other: Flow) -> Flow {
        match (self.reachable, other.reachable) {
            (_, false) => self,
            (false, _) => other,
            _ => Flow {
                reachable: true,
                assigned: &self.assigned & &other.assigned,
                present: &self.present & &other.present,
                fields: &self.fields & &other.fields,
                copies: &self.copies | &other.copies,
            },
        }
    }
}

/// A checked expression.
#[derive(Clone)]
struct Value<'db> {
    ty: Ty<'db>,
    kind: Kind,
    /// Which variable it is in, if that matters to the borrow checker.
    path: Option<Path>,
}

#[derive(Clone)]
enum Kind {
    /// `None`, or an error's stand-in.
    Nothing,
    Scalar(Expr),
    Memory {
        place: Place,
        /// A temporary nothing else refers to.
        owned: bool,
    },
    /// An optional parameter: a pointer that is null when absent.
    Nullable(u32),
    /// A `Slice`.
    View(View),
}

#[derive(Clone)]
struct View {
    /// Its first element.
    at: Place,
    len: Expr,
    /// What holds its loans.
    root: u32,
}

impl<'db> Value<'db> {
    fn none() -> Self {
        Value {
            ty: Ty::None,
            kind: Kind::Nothing,
            path: None,
        }
    }

    fn error() -> Self {
        Value {
            ty: Ty::Error,
            kind: Kind::Nothing,
            path: None,
        }
    }

    fn scalar(ty: Ty<'db>, expr: Expr) -> Self {
        Value {
            ty,
            kind: Kind::Scalar(expr),
            path: None,
        }
    }

    fn view(ty: Ty<'db>, view: View) -> Self {
        Value {
            ty,
            kind: Kind::View(view),
            path: None,
        }
    }

    fn owned(ty: Ty<'db>, place: Place) -> Self {
        Value {
            ty,
            kind: Kind::Memory { place, owned: true },
            path: None,
        }
    }

    /// Something in memory that is not a temporary, whatever its type.
    fn memory(ty: Ty<'db>, place: Place, path: Option<Path>) -> Self {
        Value {
            ty,
            kind: Kind::Memory {
                place,
                owned: false,
            },
            path,
        }
    }
}

/// Something that can be read, and perhaps assigned.
struct Loc<'db> {
    value: Value<'db>,
    access: Access,
}

/// Whether a place can be changed, or why not.
#[derive(Clone)]
enum Access {
    Write,
    /// It is in this parameter, which is read-only.
    Param(usize),
    /// It is seen through a `Slice`.
    View,
    /// It is in this variable, which a loop lends an element at a time.
    Element(usize),
    /// It is in this variable, which a `case` copied out of something else. In
    /// Python that would change too.
    Copied(usize),
    /// It is an enum's member, or `Timestamp.MIN`.
    Attribute(String),
    /// It is a value that nothing names.
    Temp,
}

/// Code lowered apart from the code around it.
#[derive(Default)]
struct Aside<'db> {
    stmts: Vec<Stmt<'db>>,
    events: Vec<Event>,
}

impl Aside<'_> {
    fn append(&mut self, mut other: Self) {
        self.stmts.append(&mut other.stmts);
        self.events.append(&mut other.events);
    }
}

const USIZE: Scalar = Scalar::USIZE;
const U8_TY: Ty<'static> = Ty::Int(Int::U8);
const I64_TY: Ty<'static> = Ty::Int(Int::I64);
const USIZE_TY: Ty<'static> = Ty::Int(Int::Usize);
/// Where a view in memory has its length. Its address comes first.
pub(crate) const VIEW_LEN: u32 = 8;

struct Lower<'db> {
    db: &'db dyn Database,
    /// Whose names are in scope.
    file: SourceFile,
    locals: Vec<Local>,
    borrows: Vec<Borrow>,
    vars: Vec<Var<'db>>,
    returns: Ty<'db>,
    /// How it returns that, if it is a borrow that can change something.
    lends: Option<Lends>,
    out: Vec<Stmt<'db>>,
    roots: Vec<Root<'db>>,
    events: Vec<Event>,
    /// Counts calls that could change a variable.
    effects: u32,
    /// Where the value being lowered goes, for errors about using it later.
    destination: Moved,
    is_method: bool,
    flow: Flow,
    /// Per enclosing loop, what is known where it ends.
    loops: Vec<Flow>,
    /// The `with`s around this, from the outermost.
    scopes: Vec<Scope>,
    /// Whether a `with` is about to call `__enter__`, which is all that can
    /// take a `new[T]`.
    entering: bool,
    /// Roots of what calls returned as a `mut[T]`.
    lent: BTreeSet<u32>,
    /// Constants or default-argument definitions currently being expanded.
    expanding: Vec<Def<'db>>,
    /// Whether one did, which `elsewhere` would otherwise hide.
    circular: bool,
    /// How many were, inside the outermost one.
    expansions: u32,
    /// Whether that was too many.
    sprawling: bool,
    /// Whether `elsewhere` hid an error, which something else must report.
    hid: bool,
    /// Whether it is running.
    hiding: bool,
    /// Constants that are only a number.
    literals: HashMap<Def<'db>, Value<'db>>,
    errors: Vec<Error>,
    /// The type parameters in scope.
    generics: Vec<(String, GenericArg<'db>)>,
    instances: Vec<Instance<'db>>,
    memory: Memory,
    slots: Vec<Slot<'db>>,
    extent: Extent,
    #[cfg(feature = "repl")]
    shown: Option<Ty<'db>>,
    /// What `probe` found.
    probed: HashMap<Probed<'db>, (Ty<'db>, bool)>,
    /// Whether a literal just got a type that nothing asked for.
    defaulted: bool,
    /// Canonical dummy local per symbolic size parameter name (`N`), so
    /// `a[len(a)]` compares equal during generic body checking.
    symbolic_dims: HashMap<String, u32>,
}

impl<'db> Lower<'db> {
    fn new(db: &'db dyn Database, file: SourceFile, returns: Ty<'db>) -> Self {
        let mut lower = Lower {
            db,
            file,
            locals: Vec::new(),
            borrows: Vec::new(),
            vars: Vec::new(),
            returns: returns.clone(),
            lends: None,
            out: Vec::new(),
            roots: Vec::new(),
            events: Vec::new(),
            effects: 0,
            destination: Moved::Other,
            is_method: false,
            flow: Flow {
                reachable: true,
                ..Flow::default()
            },
            loops: Vec::new(),
            scopes: Vec::new(),
            entering: false,
            lent: BTreeSet::new(),
            expanding: Vec::new(),
            circular: false,
            expansions: 0,
            sprawling: false,
            hid: false,
            hiding: false,
            literals: HashMap::new(),
            errors: Vec::new(),
            generics: Vec::new(),
            instances: Vec::new(),
            memory: Memory::None,
            slots: Vec::new(),
            extent: Extent::EMPTY,
            #[cfg(feature = "repl")]
            shown: None,
            probed: HashMap::new(),
            defaulted: false,
            symbolic_dims: HashMap::new(),
        };
        if !matches!(returns, Ty::None | Ty::Error) && lower.scalar_of(&returns).is_none() {
            lower.local(Local::Pointer);
            let size = lower.size(&returns).size;
            lower.borrows.push(Borrow::Out(size));
        }
        lower
    }

    /// Creates a lowering context for a synthetic void function whose local 0 is
    /// an out-pointer of `out_size` bytes.
    fn with_out_pointer(db: &'db dyn Database, file: SourceFile, out_size: u32) -> Self {
        let mut lower = Self::new(db, file, Ty::None);
        lower.local(Local::Pointer);
        lower.borrows.push(Borrow::Out(out_size));
        lower
    }

    /// Runs `f` with `self.destination` temporarily set to `destination`.
    fn with_destination<T>(&mut self, destination: Moved, f: impl FnOnce(&mut Self) -> T) -> T {
        let outer = std::mem::replace(&mut self.destination, destination);
        let result = f(self);
        self.destination = outer;
        result
    }

    /// Merges `end` into the exit flow of the innermost enclosing loop.
    fn join_loop_exit(&mut self, end: Flow) {
        let broken = self.loops.pop().expect("called inside an enclosing loop");
        self.loops.push(broken.join(end));
    }

    /// Starts on a function's body, with its parameters in scope.
    fn given(db: &'db dyn Database, instance: Instance<'db>) -> Self {
        let def = instance.def(db);
        let sig = signature(db, instance);
        let mut lower = Lower::new(db, def.file(db), sig.returns.clone());
        lower.generics = instance.generic_bindings(db);
        lower.lends = sig.lends;
        for param in &sig.params {
            let kind = match lower.scalar_of(&param.ty) {
                Some(scalar) => Local::Scalar(scalar),
                None => Local::Pointer,
            };
            let local = lower.local(kind);
            let size = lower.size(payload(&param.ty)).size;
            lower.borrows.push(match param.mode {
                _ if param.ty.is_scalar() => Borrow::None,
                Mode::Read | Mode::Borrow => Borrow::Shared(size),
                Mode::Mut => Borrow::Exclusive(size),
                Mode::Own => Borrow::Owned(size),
                Mode::Init => Borrow::Out(size),
            });
            let kind = match &param.ty {
                ty if ty.is_view() => {
                    lower.local(Local::Scalar(USIZE));
                    let stride = lower.stride(ty);
                    lower.borrows.pop();
                    lower.borrows.extend([Borrow::View(stride), Borrow::None]);
                    RootKind::View
                }
                _ if param.is_borrow(db) || param.mode == Mode::Init => RootKind::Borrowed,
                _ => RootKind::Owned,
            };
            let root = lower.root(Label::Var(param.name.clone()), &param.ty, kind);
            if param.ty.borrows(db) && param.mode != Mode::Init {
                lower.events.push(Event::ParamLoan(root));
                if let Some(holder) = lower.roots[root as usize].inner {
                    lower
                        .events
                        .push(Event::PropagateLoans { holder, from: root });
                }
            }
            lower.flow.assigned.insert(lower.vars.len());
            lower.vars.push(Var {
                name: param.name.clone(),
                ty: param.ty.clone(),
                local,
                root,
                param: Some(param.mode),
                borrow: None,
                needs_field_init: param.mode == Mode::Init,
            });
        }
        lower.is_method = def.name(db).contains('.');
        lower.memory = if node::takes_memory(db, def) {
            // `finish` fills in how large it is.
            lower.borrows.push(Borrow::Exclusive(0));
            Memory::Param(lower.local(Local::Pointer))
        } else if node::declares_memory(db, def) {
            Memory::Declared
        } else {
            Memory::None
        };
        lower
    }

    fn finish(mut self, params: usize) -> Lowered<'db> {
        if self.sprawling {
            let message = "this needs too many constants and defaults inside one another";
            self.error(Span::default(), message);
        }
        if let Memory::Param(local) = self.memory {
            self.borrows[local as usize] = Borrow::Exclusive(self.extent.size.size);
        }
        Lowered {
            function: Function {
                result: self.scalar_of(&self.returns),
                locals: self.locals,
                borrows: self.borrows,
                param_count: params,
                body: self.out,
            },
            hid: self.hid,
            errors: self.errors,
            instances: self.instances,
            slots: self.slots,
            extent: self.extent,
            #[cfg(feature = "repl")]
            shown: self.shown,
        }
    }

    fn error(&mut self, span: Span, message: impl Into<String>) -> Value<'db> {
        self.errors.push(Error {
            span,
            message: message.into(),
        });
        Value::error()
    }

    fn mismatch(&mut self, span: Span, expected: &Ty<'db>, found: &Ty<'db>) -> Value<'db> {
        if *expected == Ty::Error || *found == Ty::Error {
            return Value::error();
        }
        let expected = expected.display(self.db);
        let found = found.display(self.db);
        self.error(span, format!("expected `{expected}`, found `{found}`"))
    }

    fn local(&mut self, local: Local) -> u32 {
        self.locals.push(local);
        self.locals.len() as u32 - 1
    }

    /// Makes a local that holds a `ty`.
    fn temp(&mut self, ty: &Ty<'db>) -> Place {
        let local = match self.scalar_of(ty) {
            Some(scalar) => Local::Scalar(scalar),
            None => {
                let size = self.size(ty);
                Local::Memory {
                    size: size.size,
                    align: size.align,
                }
            }
        };
        Place::local(self.local(local))
    }

    /// A type that contains itself has no size; its class reports that.
    fn size(&self, ty: &Ty<'db>) -> types::Size {
        size(self.db, ty).unwrap_or(types::Size::ZERO)
    }

    fn scalar_of(&self, ty: &Ty<'db>) -> Option<Scalar> {
        ty.scalar(self.db)
    }

    fn root(&mut self, label: Label, ty: &Ty<'db>, kind: RootKind) -> u32 {
        let looks_at = match ty {
            Ty::Slice(element) => element,
            ty => ty,
        };
        let inner = (kind == RootKind::View && *ty != Ty::Str && looks_at.borrows(self.db))
            .then(|| self.root(label.clone(), &Ty::Str, kind));
        self.roots.push(Root {
            label,
            ty: ty.clone(),
            kind,
            holds: kind == RootKind::View || ty.borrows(self.db),
            inner,
        });
        self.roots.len() as u32 - 1
    }

    /// What has the loans of what is read from `root`.
    fn within(&self, root: u32) -> u32 {
        self.roots[root as usize].inner.unwrap_or(root)
    }

    /// Runs `f`, returning the code it lowers instead of keeping it.
    fn aside<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> (T, Aside<'db>) {
        let outer = Aside {
            stmts: std::mem::take(&mut self.out),
            events: std::mem::take(&mut self.events),
        };
        let result = f(self);
        let stmts = std::mem::replace(&mut self.out, outer.stmts);
        let events = std::mem::replace(&mut self.events, outer.events);
        (result, Aside { stmts, events })
    }

    fn append(&mut self, mut code: Aside<'db>) {
        self.out.append(&mut code.stmts);
        self.events.append(&mut code.events);
    }

    fn push_if(&mut self, test: Expr, then: Aside<'db>, orelse: Aside<'db>) {
        self.events.push(Event::If(then.events, orelse.events));
        self.out.push(Stmt::If {
            test,
            then: then.stmts,
            orelse: orelse.stmts,
        });
    }

    /// The variable of this name, by index into `vars`.
    fn var_named(&self, name: &str) -> Option<usize> {
        self.vars.iter().position(|var| var.name == name)
    }

    /// Sets the pointer local `to` to where `place` is.
    fn point_at(&mut self, to: u32, place: Place) {
        let address = Expr::address(place);
        self.out.push(Stmt::Point { to, address });
    }

    /// Fills in what is between the fields of a class at `to`.
    fn zero_padding(&mut self, to: &Place, layout: &Layout) {
        for padding in &layout.padding {
            let at = to.offset_by(padding.offset);
            self.out.push(Stmt::Zero {
                at,
                size: padding.len,
            });
        }
    }

    /// Lowers what `later` does, and before it `freeze`, if it changes anything.
    ///
    /// Reads happen where a value is used, so in `x.n + bump(x)` the left side
    /// has to be read before the call.
    fn after<T>(
        &mut self,
        freeze: impl FnOnce(&mut Self),
        later: impl FnOnce(&mut Self) -> T,
    ) -> T {
        let effects = self.effects;
        let (result, code) = self.aside(later);
        if self.effects != effects {
            freeze(self);
        }
        self.append(code);
        result
    }

    /// Reads what `value` is now, so that nothing after this changes it.
    fn freeze(&mut self, value: &mut Value<'db>) {
        match &mut value.kind {
            Kind::Scalar(expr) => self.freeze_expr(expr),
            Kind::Memory { place, owned } if !*owned => {
                *place = self.snapshot(place.clone(), &value.ty);
                *owned = true;
            }
            Kind::View(view) => self.freeze_view(view),
            _ => {}
        }
    }

    fn freeze_expr(&mut self, expr: &mut Expr) {
        *expr = self.once(expr.clone());
    }

    /// Settles which place this is, but not what is there.
    fn freeze_place(&mut self, place: &mut Place) {
        for index in &mut place.indices {
            self.freeze_expr(&mut index.index);
        }
    }

    fn freeze_view(&mut self, view: &mut View) {
        self.freeze_place(&mut view.at);
        self.freeze_expr(&mut view.len);
    }

    /// Copies what is in memory at `from` to a temporary.
    fn snapshot(&mut self, from: Place, ty: &Ty<'db>) -> Place {
        let to = self.temp(ty);
        self.copy(&to, from, ty);
        to
    }

    /// Evaluates `value` once, for something that uses it more often.
    fn once(&mut self, value: Expr) -> Expr {
        if is_const(&value) || matches!(*value.kind, M::Load(_)) && !self.reads_memory(&value) {
            return value;
        }
        let place = Place::local(self.local(Local::Scalar(value.ty)));
        let ty = value.ty;
        self.out.push(Stmt::Assign(place.clone(), value));
        Expr::load(ty, place)
    }

    /// Whether a call could change what `value` is.
    fn reads_memory(&self, value: &Expr) -> bool {
        match &*value.kind {
            M::Int(_) | M::Float(_) | M::Bool(_) | M::Data(_) | M::NotNull(_) => false,
            M::Load(place) | M::Address(place) => {
                !matches!(self.locals[place.local as usize], Local::Scalar(_))
            }
            M::Neg(a) | M::Not(a) | M::Convert(a) | M::Sqrt(a) => self.reads_memory(a),
            M::Binary(_, a, b) | M::Compare(_, a, b) | M::And(a, b) | M::Or(a, b) => {
                self.reads_memory(a) || self.reads_memory(b)
            }
            M::If(a, b, c) => [a, b, c].into_iter().any(|e| self.reads_memory(e)),
        }
    }

    /// Records that a `Copy` value is read, or a view used.
    fn touch(&mut self, value: &Value<'db>, span: Span) {
        if let Kind::View(view) = &value.kind {
            let path = Path::root(view.root);
            self.events.push(Event::Read(path, span));
        } else if let Some(path) = &value.path
            && value.ty.is_copy(self.db)
        {
            self.events.push(Event::Read(path.clone(), span));
        }
    }

    /// Expands a value of `def` with `f`, unless that takes too many others.
    /// Without a limit, each of a chain of constants that uses the one before
    /// twice would double the work.
    fn expand<T>(&mut self, def: Def<'db>, f: impl FnOnce(&mut Self) -> T) -> Option<T> {
        if self.expanding.is_empty() {
            self.expansions = 0;
        }
        self.expansions += 1;
        if self.expanding.len() >= MAX_NESTED || self.expansions > MAX_EXPANSIONS {
            self.sprawling = true;
            return None;
        }
        self.expanding.push(def);
        let result = f(self);
        self.expanding.pop();
        Some(result)
    }

    /// Runs `f` with only `file`'s names in scope, and reports nothing: the
    /// definition being expanded reports its own errors.
    fn elsewhere<T>(&mut self, file: SourceFile, f: impl FnOnce(&mut Self) -> T) -> T {
        let outer = std::mem::replace(&mut self.file, file);
        let vars = std::mem::take(&mut self.vars);
        let generics = std::mem::take(&mut self.generics);
        let flow = self.flow.clone();
        let errors = self.errors.len();
        let hiding = std::mem::replace(&mut self.hiding, true);
        let result = f(self);
        self.hiding = hiding;
        self.hid |= self.errors.len() > errors;
        self.errors.truncate(errors);
        self.flow = flow;
        self.vars = vars;
        self.generics = generics;
        self.file = outer;
        result
    }
}

/// The type to lower a value as when a `ty` is wanted: `T` for `T | None`.
fn payload<'a, 'db>(ty: &'a Ty<'db>) -> &'a Ty<'db> {
    match ty {
        Ty::Option(inner) => inner,
        ty => ty,
    }
}

/// Storing and reading.
impl<'db> Lower<'db> {
    /// Lowers `expr` as a `ty` into `to` (which nothing in `expr` may read).
    /// Returns `true` if `ty` is `Option<T>` and `expr` is statically known to
    /// produce `Some`.
    fn lower_into(&mut self, expr: &syntax::Expr, ty: &Ty<'db>, to: &Place) -> bool {
        // Each arm may be a `T` or `None`, so each converts on its own.
        if let ExprKind::If { test, then, orelse } = &expr.kind {
            let mut then_present = false;
            let mut else_present = false;
            self.branch(
                test,
                |l| then_present = l.lower_into(then, ty, to),
                |l| else_present = l.lower_into(orelse, ty, to),
            );
            return then_present && else_present;
        }
        if ty.borrows(self.db) {
            // Only a default comes here, which has to work in any caller.
            let from = self.keep_expr(expr, ty, to);
            self.give(&from, expr.span);
            return false;
        }
        let value = self.value(expr, Some(payload(ty)), Some(to));
        let present = matches!(ty, Ty::Option(_)) && value.ty == *payload(ty);
        self.store(to, ty, value, expr.span);
        present
    }

    /// Lowers an `if` whose arms change nothing that is known.
    fn branch(
        &mut self,
        test: &syntax::Expr,
        then: impl FnOnce(&mut Self),
        orelse: impl FnOnce(&mut Self),
    ) {
        let cond = self.condition(test);
        let before = self.flow.clone();
        self.assume(test, true);
        let ((), then) = self.aside(then);
        self.flow = before.clone();
        self.assume(test, false);
        let ((), orelse) = self.aside(orelse);
        self.flow = before;
        self.push_if(cond, then, orelse);
    }

    fn set_tag(&mut self, to: &Place, inner: &Ty<'db>, present: bool) {
        let tag = to.offset_by(self.size(inner).size);
        self.out.push(Stmt::Assign(tag, Expr::bool(present)));
    }

    fn set_union_tag(&mut self, to: &Place, all: &[Ty<'db>], one: &Ty<'db>) {
        let index = all.iter().position(|ty| ty == one).unwrap_or_default();
        let tag = Expr::int(Scalar::Int(Int::U8), index as i128);
        let at = to.offset_by(union_tag(self.db, all));
        self.out.push(Stmt::Assign(at, tag));
    }

    fn store(&mut self, to: &Place, ty: &Ty<'db>, value: Value<'db>, span: Span) {
        if *ty == Ty::Error || value.ty == Ty::Error {
            return;
        }
        if ty.borrows(self.db) && value.ty != Ty::None {
            // `keep` is for these, and tells what they borrow.
            let message = format!(
                "a `{}` borrows, so it cannot be kept here",
                ty.display(self.db)
            );
            self.error(span, message);
            return;
        }
        if let Ty::Option(inner) = ty {
            if value.ty == Ty::None {
                return self.set_tag(to, inner, false);
            }
            if value.ty != *ty {
                self.store(to, inner, value, span);
                return self.set_tag(to, inner, true);
            }
        } else if let Ty::Union(all) = ty
            && all.contains(&value.ty)
        {
            let one = value.ty.clone();
            self.store(to, &one, value, span);
            return self.set_union_tag(to, all, &one);
        } else if let Ty::FrameStr(size) = ty
            && value.ty != *ty
            && value.ty.is_text()
        {
            return self.store_text(to, size, value, span);
        } else if value.ty != *ty {
            self.mismatch(span, ty, &value.ty);
            return;
        }
        self.store_same(to, value, span);
    }

    /// Stores a view as it is in memory.
    fn store_view(&mut self, to: &Place, view: View) {
        let address = Expr::address(view.at);
        self.out.push(Stmt::Assign(to.clone(), address));
        self.out
            .push(Stmt::Assign(to.offset_by(VIEW_LEN), view.len));
    }

    /// Stores a value of any type. Returns what has its loans, which whatever
    /// `to` is part of must join.
    fn keep(&mut self, to: &Place, ty: &Ty<'db>, value: Value<'db>, span: Span) -> Vec<u32> {
        if value.ty == Ty::Error || !ty.borrows(self.db) || value.ty == Ty::None {
            self.store(to, ty, value, span);
            return Vec::new();
        }
        match ty {
            _ if ty.is_view() => {
                let Some(view) = self.coerce(value, ty, span) else {
                    return Vec::new();
                };
                let root = view.root;
                self.store_view(to, view);
                vec![root]
            }
            _ if value.ty == *ty => {
                let Some(from) = self.loans(&value, span) else {
                    return Vec::new();
                };
                self.store_same(to, value, span);
                vec![from]
            }
            Ty::Option(inner) => {
                let from = self.keep(to, inner, value, span);
                self.set_tag(to, inner, true);
                from
            }
            Ty::Union(all) if all.contains(&value.ty) => {
                let one = value.ty.clone();
                let from = self.keep(to, &one, value, span);
                self.set_union_tag(to, all, &one);
                from
            }
            _ => {
                self.mismatch(span, ty, &value.ty);
                Vec::new()
            }
        }
    }

    /// Lowers `expr` as a `ty` into `to`, and returns what [`keep`](Self::keep)
    /// does.
    fn keep_expr(&mut self, expr: &syntax::Expr, ty: &Ty<'db>, to: &Place) -> Vec<u32> {
        if !ty.borrows(self.db) {
            self.lower_into(expr, ty, to);
            return Vec::new();
        }
        if let ExprKind::If { test, then, orelse } = &expr.kind {
            let root = self.root(Label::Temp, ty, RootKind::Owned);
            self.events.push(Event::ClearLoans(root));
            let arm = |arm| {
                move |l: &mut Self| {
                    let from = l.keep_expr(arm, ty, to);
                    l.hold(root, &from);
                }
            };
            self.branch(test, arm(then), arm(orelse));
            return vec![root];
        }
        let value = self.value(expr, Some(payload(ty)), Some(to));
        self.keep(to, ty, value, expr.span)
    }

    /// Lowers `expr` for a place that holds a `ty`, as that or as its payload.
    fn value_for(&mut self, expr: &syntax::Expr, ty: &Ty<'db>) -> Value<'db> {
        fn has_none(expr: &syntax::Expr) -> bool {
            match &expr.kind {
                ExprKind::If { then, orelse, .. } => has_none(then) || has_none(orelse),
                kind => *kind == ExprKind::None,
            }
        }
        // The arms of `x if c else None` have one type only once converted.
        if let (Ty::Option(_), ExprKind::If { .. }) = (ty, &expr.kind)
            && has_none(expr)
        {
            let place = self.temp(ty);
            let from = self.keep_expr(expr, ty, &place);
            return self.made(ty.clone(), place, &from, expr.span);
        }
        self.value(expr, Some(payload(ty)), None)
    }

    /// Makes `path` borrow what `from` do as well, because that is now in it.
    fn gain(&mut self, path: &Path, from: &[u32], span: Span) {
        let holder = path.root;
        let init = self.vars.iter().find(|var| var.param == Some(Mode::Init));
        if init.is_some_and(|init| init.root == holder) {
            // Whoever makes it knows what the arguments borrow, and only that.
            self.give(from, span);
        } else if self.roots[holder as usize].kind != RootKind::Owned {
            for &from in from {
                self.events.push(Event::EscapeInto { holder, from, span });
            }
            return;
        }
        for &from in from {
            self.events.push(Event::PropagateLoans { holder, from });
        }
    }

    /// Lets what `from` borrow outlive this call.
    fn give(&mut self, from: &[u32], span: Span) {
        // Where a default or a constant is defined reports this.
        if !self.hiding {
            let give = |from: &u32| Event::Escape(*from, span);
            self.events.extend(from.iter().map(give));
        }
    }

    /// What has the loans of something in memory that borrows.
    fn loans(&mut self, value: &Value<'db>, span: Span) -> Option<u32> {
        if value.path.is_none() && value.ty != Ty::Error {
            self.error(span, "what this borrows is lost; give it a name first");
        }
        value.path.as_ref().map(|path| self.within(path.root))
    }

    /// Makes `root` hold the loans that `from` have, and no others.
    fn hold(&mut self, root: u32, from: &[u32]) {
        if !from.contains(&root) {
            self.events.push(Event::ClearLoans(root));
        }
        for from in from.iter().filter(|from| **from != root) {
            self.events.push(Event::PropagateLoans {
                holder: root,
                from: *from,
            });
        }
        if let Some(inner) = self.roots[root as usize].inner {
            let from: Vec<u32> = from.iter().map(|from| self.within(*from)).collect();
            self.hold(inner, &from);
        }
    }

    /// A new `ty` at `place`, which borrows what `from` do.
    fn made(&mut self, ty: Ty<'db>, place: Place, from: &[u32], span: Span) -> Value<'db> {
        let mut value = Value::owned(ty, place);
        if value.ty.borrows(self.db) {
            let root = self.root(Label::Temp, &value.ty, RootKind::Owned);
            self.events.push(Event::Overwrite(root, span));
            self.hold(root, from);
            value.path = Some(Path::root(root));
        }
        value
    }

    fn store_same(&mut self, to: &Place, value: Value<'db>, span: Span) {
        let ty = value.ty.clone();
        self.take(&value, span);
        match value.kind {
            Kind::Nothing | Kind::View(_) => {}
            Kind::Scalar(expr) => self.out.push(Stmt::Assign(to.clone(), expr)),
            Kind::Memory { mut place, .. } => {
                if place == *to {
                    self.check_place(&mut place);
                } else {
                    self.copy(to, place.clone(), &ty);
                    self.moved(value.path.as_ref(), place, &ty);
                }
            }
            Kind::Nullable(pointer) => {
                let inner = payload(&ty).clone();
                let ((), then) = self.aside(|l| {
                    l.copy(to, Place::local(pointer), &inner);
                    l.set_tag(to, &inner, true);
                });
                let ((), orelse) = self.aside(|l| l.set_tag(to, &inner, false));
                self.push_if(Expr::not_null(pointer), then, orelse);
            }
        }
    }

    fn copy(&mut self, to: &Place, from: Place, ty: &Ty<'db>) {
        // An optional's payload can be a scalar even though it is in memory.
        if let Some(scalar) = self.scalar_of(ty) {
            let value = Expr::load(scalar, from);
            return self.out.push(Stmt::Assign(to.clone(), value));
        }
        self.out.push(Stmt::Copy {
            to: to.clone(),
            from,
            size: self.size(ty).size,
        });
    }

    /// Checks the indices of `place` now, rather than when it is used, which it
    /// may never be.
    fn check_place(&mut self, place: &mut Place) {
        for index in &mut place.indices {
            index.index = self.once(index.index.clone());
            if let Some(len) = index.len.take() {
                let test = Expr::compare(CompareOp::Lt, index.index.clone(), len);
                self.out.push(Stmt::Assert(test));
            }
        }
    }

    /// Notes that what was at `place` moved, if `path` names it.
    fn moved(&mut self, path: Option<&Path>, at: Place, ty: &Ty<'db>) {
        if path.is_some() && !ty.is_copy(self.db) {
            let size = self.size(ty).size;
            self.out.push(Stmt::Note(Note::Moved { at, size }));
        }
    }

    /// Moves `value` out of its variable, unless it is `Copy` or a temporary.
    fn take(&mut self, value: &Value<'db>, span: Span) {
        let Some(path) = &value.path else { return };
        if value.ty.is_copy(self.db) {
            return;
        }
        if self.roots[path.root as usize].kind != RootKind::Owned {
            self.error(span, "cannot move out of a borrow");
        } else if path.fields.is_empty() {
            let to = self.destination.clone();
            self.events.push(Event::Move(path.root, to, span));
        } else {
            let message = "cannot move a part out; move the whole value, or write `copy(..)`";
            self.error(span, message);
        }
    }

    /// Reads what is in memory at `place`.
    fn read(&self, ty: Ty<'db>, place: Place, path: Option<Path>) -> Value<'db> {
        match self.scalar_of(&ty) {
            Some(scalar) => Value::scalar(ty, Expr::load(scalar, place)),
            None => Value::memory(ty, place, path),
        }
    }

    /// Why `loc` cannot be changed.
    fn refusal(&self, loc: &Loc<'db>) -> Option<String> {
        if loc.value.ty == Ty::Error {
            return None;
        }
        Some(match &loc.access {
            Access::Write => return None,
            Access::Param(var) => {
                let Var { name, ty, .. } = &self.vars[*var];
                if ty.is_scalar() {
                    format!("`{name}` is a parameter")
                } else if self.is_method && name == "self" {
                    "`self` is a read-only borrow; declare it `self: mut[Self]`".into()
                } else {
                    let ty = ty.display(self.db);
                    format!("`{name}` is a read-only borrow; declare it `mut[{ty}]`")
                }
            }
            Access::View => "a `Slice` is read-only".into(),
            Access::Element(var) => {
                let name = &self.vars[*var].name;
                format!("`{name}` is a read-only borrow of an element; change a `copy({name})`")
            }
            Access::Copied(var) => {
                let name = &self.vars[*var].name;
                format!(
                    "`{name}` is a copy that a `case` made, so this would not change the \
                     original; change a `copy({name})`"
                )
            }
            Access::Attribute(name) => format!("`{name}` cannot be assigned"),
            Access::Temp => "this cannot be assigned".into(),
        })
    }

    /// Lowers an expression to the place it names, or to a temporary. The
    /// value's kind is always `Memory` or `View`, except for an optional
    /// parameter or an error. Whoever uses the place records how.
    fn loc(&mut self, e: &syntax::Expr) -> Loc<'db> {
        let Loc { value, access } = self.unread(e);
        let value = self.loaded(value, e.span);
        Loc { value, access }
    }

    /// `value`, read from memory if it is a view that something holds.
    fn loaded(&mut self, value: Value<'db>, span: Span) -> Value<'db> {
        match &value.kind {
            Kind::Memory { place, .. } if value.ty.is_view() => {
                let place = place.clone();
                self.load_view(value.ty, place, value.path, span)
            }
            _ => value,
        }
    }

    fn load_view(
        &mut self,
        ty: Ty<'db>,
        place: Place,
        path: Option<Path>,
        span: Span,
    ) -> Value<'db> {
        let Some(path) = path else {
            return self.error(span, "what this borrows is lost; give it a name first");
        };
        let view = self.new_view(Label::Temp, &ty);
        self.out.push(Stmt::Point {
            to: view.at.local,
            address: Expr::load(Scalar::Address, place.clone()),
        });
        let len = Expr::load(USIZE, place.offset_by(VIEW_LEN));
        let to = Place::local(view.at.local + 1);
        self.out.push(Stmt::Assign(to, len));
        self.hold(view.root, &[self.within(path.root)]);
        self.events.push(Event::Read(path, span));
        self.note_view(view.at.local, view.root);
        Value::view(ty, view)
    }

    /// The same, but what is a view in memory stays one.
    fn unread(&mut self, e: &syntax::Expr) -> Loc<'db> {
        match &e.kind {
            ExprKind::Name(name) => {
                if let Some(var) = self.var_named(name) {
                    return self.variable(var, e.span);
                }
            }
            ExprKind::Attr(base, name) => {
                if let Some(value) = self.attribute(base, name, e.span) {
                    let access = Access::Attribute(name.clone());
                    return Loc { value, access };
                }
                let base = match self.init_field(e) {
                    Some(slot) if self.flow.reachable && !self.flow.fields.contains(&slot) => {
                        let message =
                            format!("`{}.{name}` is not set yet", self.vars[slot.var].name);
                        Loc {
                            value: self.error(e.span, message),
                            access: Access::Write,
                        }
                    }
                    Some(slot) => self.unfilled(slot.var),
                    None => self.loc(base),
                };
                return self.field(base, name, e.span);
            }
            ExprKind::Index(base, index) => {
                if let Some(slice) = sequences::SliceOf::new(e) {
                    let value = self.slice(slice);
                    let access = Access::View;
                    return Loc { value, access };
                }
                return self.element(base, index, e.span);
            }
            _ => {}
        }
        // A temporary, or a constant's.
        let value = self.value(e, None, None);
        let value = match value.kind {
            Kind::Scalar(_) => {
                let place = self.temp(&value.ty);
                self.store(&place, &value.ty.clone(), value.clone(), e.span);
                Value::memory(value.ty, place, None)
            }
            _ => value,
        };
        // What a call lends to be changed is no temporary.
        let root = value.path.as_ref().map(|path| path.root);
        let access = if root.is_some_and(|root| self.lent.contains(&root)) {
            Access::Write
        } else {
            Access::Temp
        };
        Loc { value, access }
    }

    /// A variable that may not have all its fields, for reaching one of them.
    fn unfilled(&self, var: usize) -> Loc<'db> {
        let var = &self.vars[var];
        let path = Some(Path::root(var.root));
        Loc {
            value: Value::memory(var.ty.clone(), Place::local(var.local), path),
            access: Access::Write,
        }
    }

    fn field(&mut self, base: Loc<'db>, name: &str, span: Span) -> Loc<'db> {
        let Ty::Struct(def) = base.value.ty else {
            let value = self.no_attribute(&base.value.ty, name, span);
            return Loc { value, ..base };
        };
        let Kind::Memory { place, .. } = &base.value.kind else {
            return base;
        };
        let class = class(self.db, def);
        let Some(field) = class.field_index(name) else {
            let value = self.no_attribute(&Ty::Struct(def), name, span);
            return Loc { value, ..base };
        };
        self.check_private(class.fields[field].owner, name, span);
        let value = match layout(self.db, def).offsets.get(field) {
            Some(offset) => {
                let path = base.value.path.clone().map(|path| path.field(field));
                Value::memory(
                    class.fields[field].ty.clone(),
                    place.offset_by(*offset),
                    path,
                )
            }
            None => Value::error(),
        };
        Loc { value, ..base }
    }

    /// Reports the use of a name that starts with `_` outside the module that
    /// has its class.
    fn check_private(&mut self, class: Instance<'db>, name: &str, span: Span) {
        let def = class.def(self.db);
        if name.starts_with('_') && !name.ends_with("__") && def.file(self.db) != self.file {
            let (class, module) = (def.name(self.db), def.file(self.db).name(self.db));
            let message = format!("`{class}.{name}` is private to `{module}`");
            self.error(span, message);
        }
    }

    /// Whether a variable is only a borrow, which a loop or `borrow` made.
    fn is_borrow(&self, var: usize) -> bool {
        let Var { ty, root, .. } = &self.vars[var];
        self.roots[*root as usize].kind == RootKind::View && !ty.is_view()
    }

    fn variable(&mut self, var: usize, span: Span) -> Loc<'db> {
        let Var {
            name,
            ty,
            local,
            root,
            param,
            borrow,
            needs_field_init,
        } = &self.vars[var];
        let access = match param {
            None if borrow.is_none() && self.is_borrow(var) => Access::Element(var),
            None if self.flow.copies.contains(&var) => Access::Copied(var),
            None | Some(Mode::Mut | Mode::Own | Mode::Init) => Access::Write,
            Some(Mode::Read | Mode::Borrow) => Access::Param(var),
        };
        if self.flow.reachable && !self.flow.assigned.contains(&var) {
            let message = format!("`{name}` may not have a value here");
            let value = self.error(span, message);
            return Loc { value, access };
        }
        let present = self.flow.present.contains(&var);
        let ty = if present { payload(ty) } else { ty };
        let place = Place::local(*local);
        let path = (!ty.is_scalar()).then(|| Path::root(*root));
        let mut value = Value::memory(ty.clone(), place, path);
        match ty {
            Ty::Error => {
                return Loc {
                    value: Value::error(),
                    access,
                };
            }
            Ty::Option(_) if param.is_some() => value.kind = Kind::Nullable(*local),
            // One that is known not to be `None` is where the optional is.
            ty if ty.is_view() && !present => {
                value.kind = Kind::View(View {
                    at: Place::local(*local),
                    len: Expr::load(USIZE, Place::local(local + 1)),
                    root: *root,
                });
            }
            _ => {}
        }
        if *needs_field_init {
            self.check_filled(var, span);
        }
        Loc { value, access }
    }

    /// Lowers an attribute that is not a field: an enum member, or `Timestamp.MIN`.
    fn attribute(&mut self, base: &syntax::Expr, name: &str, span: Span) -> Option<Value<'db>> {
        let ExprKind::Name(base) = &base.kind else {
            return None;
        };
        if self.var_named(base).is_some() {
            return None;
        }
        let Some(def) = resolve(self.db, self.file, base.clone()) else {
            let is_min = base == "Timestamp" && name == "MIN";
            return is_min.then(|| {
                let min = Expr::int(Scalar::I64, i64::MIN.into());
                Value::scalar(Ty::Timestamp, min)
            });
        };
        if !matches!(def.head(self.db), Head::Class(head) if head.kind == ClassKind::Enum) {
            return None;
        }
        let ty = Ty::Enum(def);
        let class = enumeration(self.db, def);
        let Some((_, value)) = class.members.iter().find(|(member, _)| member == name) else {
            return Some(self.no_attribute(&ty, name, span));
        };
        let value = Expr::int(Scalar::Int(class.repr()), *value);
        Some(Value::scalar(ty, value))
    }

    fn no_attribute(&mut self, ty: &Ty<'db>, name: &str, span: Span) -> Value<'db> {
        match ty {
            Ty::Error => Value::error(),
            Ty::Option(_) => {
                let ty = ty.display(self.db);
                self.error(
                    span,
                    format!("this is a `{ty}`; check that it is not `None` first"),
                )
            }
            _ => {
                let message = format!("`{}` has no `{name}`", ty.display(self.db));
                self.error(span, message)
            }
        }
    }
}

/// Conditions.
impl<'db> Lower<'db> {
    fn condition(&mut self, test: &syntax::Expr) -> Expr {
        self.scalar(test, &Ty::Bool)
    }

    /// Records what is known when `test` is `truth`.
    fn assume(&mut self, test: &syntax::Expr, truth: bool) {
        match &test.kind {
            ExprKind::IsNone { value, negated } if *negated == truth => {
                if let ExprKind::Name(name) = &value.kind
                    && let Some(var) = self.var_named(name)
                {
                    self.flow.present.insert(var);
                }
            }
            ExprKind::Not(inner) => self.assume(inner, !truth),
            ExprKind::And(a, b) if truth => {
                self.assume(a, true);
                self.assume(b, true);
            }
            ExprKind::Or(a, b) if !truth => {
                self.assume(a, false);
                self.assume(b, false);
            }
            _ => {}
        }
    }

    /// Lowers `a and b`, or `a or b`. The right side runs only if needed.
    fn logical(&mut self, a: &syntax::Expr, b: &syntax::Expr, op: LogicOp) -> Value<'db> {
        let left = self.condition(a);
        let before = self.flow.clone();
        self.assume(a, op == LogicOp::And);
        let (right, stmts) = self.aside(|l| l.condition(b));
        self.flow = before;
        Value::scalar(Ty::Bool, self.join(left, right, stmts, op))
    }

    /// Joins two conditions, the second of which needs `stmts` run first.
    fn join(&mut self, left: Expr, right: Expr, stmts: Aside<'db>, op: LogicOp) -> Expr {
        if stmts.stmts.is_empty() {
            self.events.push(Event::If(stmts.events, Vec::new()));
            let join = match op {
                LogicOp::And => Expr::and,
                LogicOp::Or => Expr::or,
            };
            join(left, right)
        } else {
            let result = self.temp(&Ty::Bool);
            self.out.push(Stmt::Assign(result.clone(), left));
            let mut run = stmts;
            run.stmts.push(Stmt::Assign(result.clone(), right));
            let value = Expr::load(Scalar::Bool, result);
            let (then, orelse) = match op {
                LogicOp::And => (run, Aside::default()),
                LogicOp::Or => (Aside::default(), run),
            };
            self.push_if(value.clone(), then, orelse);
            value
        }
    }

    fn is_none(&mut self, value: &syntax::Expr, negated: bool, span: Span) -> Value<'db> {
        // Checking again what is already known is fine, so ask the variable
        // for its declared type.
        let known = match &value.kind {
            ExprKind::Name(name) => self.var_named(name),
            _ => None,
        };
        let known = known.filter(|var| self.flow.present.remove(var));
        let loc = self.loc(value).value;
        self.flow.present.extend(known);
        if let Some(path) = &loc.path {
            self.events.push(Event::Read(path.clone(), value.span));
        }
        let value = loc;
        if value.ty == Ty::Error {
            return Value::error();
        }
        let Some(is_some) = self.option_is_some_expr(&value) else {
            let message = format!("a `{}` is never `None`", value.ty.display(self.db));
            return self.error(span, message);
        };
        Value::scalar(Ty::Bool, if negated { is_some } else { Expr::not(is_some) })
    }
}

fn is_const(value: &Expr) -> bool {
    matches!(*value.kind, M::Int(_) | M::Float(_) | M::Bool(_))
}

impl<'db> Lower<'db> {
    /// Whether an expression is a number whose type comes only from where it is
    /// used. `pi` is one, as if its digits were written out.
    fn is_literal(&self, e: &syntax::Expr) -> bool {
        match &e.kind {
            ExprKind::Int(_) | ExprKind::Float(_) => true,
            ExprKind::Name(name) => self.math_constant(name).is_some(),
            ExprKind::Neg(inner) | ExprKind::Plus(inner) | ExprKind::Invert(inner) => {
                self.is_literal(inner)
            }
            ExprKind::Binary(_, a, b) => self.is_literal(a) && self.is_literal(b),
            _ => false,
        }
    }

    /// Whether a float is part of such a number.
    fn has_float(&self, e: &syntax::Expr) -> bool {
        match &e.kind {
            ExprKind::Float(_) => true,
            ExprKind::Name(name) => self.math_constant(name).is_some(),
            ExprKind::Neg(inner) | ExprKind::Plus(inner) | ExprKind::Invert(inner) => {
                self.has_float(inner)
            }
            ExprKind::Binary(_, a, b) => self.has_float(a) || self.has_float(b),
            _ => false,
        }
    }
}
