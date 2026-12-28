//! Functions the compiler writes itself, in MIR so that both backends share
//! them.

use salsa::{Database, SalsaValue};

use crate::db::{Def, Instance, SourceFile, defs, is_exported};
use crate::describe;
use crate::lower::{VIEW_LEN, default_layout};
#[cfg(any(feature = "native", feature = "verify"))]
use crate::lower::{default_fields, default_params, lower};
use crate::manifest;
use crate::mir::{
    Arg, Borrow, Callee, Expr, ExprKind as M, Function, Local, Op, Place, Scalar, Stmt,
};
use crate::syntax::CompareOp;
use crate::types::{Int, Ty, init, signature};

/// Bytes of the log before its records: how many are used, and how many
/// records did not fit.
pub(crate) const LOG_HEADER: u32 = 8;
/// Bytes of records it holds.
pub(crate) const LOG_SIZE: u32 = 4096 - LOG_HEADER;

fn expr(ty: Scalar, kind: M) -> Expr {
    Expr {
        ty,
        kind: Box::new(kind),
    }
}

fn int(ty: Scalar, value: i64) -> Expr {
    expr(ty, M::Int(value.into()))
}

fn load(ty: Scalar, place: Place) -> Expr {
    expr(ty, M::Load(place))
}

/// A function that a host can call.
#[derive(Clone, PartialEq, SalsaValue)]
pub(crate) struct Entry<'db> {
    /// What WebAssembly exports it as.
    pub name: String,
    pub code: EntryCode<'db>,
    /// Where errors about it go.
    pub def: Def<'db>,
}

#[derive(Clone, Copy, PartialEq, Eq, SalsaValue)]
pub(crate) enum EntryCode<'db> {
    Function(Instance<'db>),
    /// Writes the defaults of a function's parameters.
    Defaults(Instance<'db>),
    /// Makes a class whose fields all have defaults.
    Fields(Instance<'db>),
}

#[cfg(any(feature = "native", feature = "verify"))]
impl<'db> EntryCode<'db> {
    pub(crate) fn body(self, db: &'db dyn Database) -> &'db Function<'db> {
        match self {
            EntryCode::Function(instance) => &lower(db, instance).function,
            EntryCode::Defaults(def) => default_params(db, def),
            EntryCode::Fields(def) => default_fields(db, def),
        }
    }
}

/// All that a host can call, and what the manifest says of it.
#[derive(Default)]
pub(crate) struct Entries<'db> {
    pub all: Vec<Entry<'db>>,
    pub functions: Vec<manifest::Function>,
    pub constructors: Vec<manifest::Function>,
}

impl<'db> Entries<'db> {
    /// Adds what fills in the defaults of the function `def`, if it has any.
    fn add_defaults(&mut self, db: &'db dyn Database, name: &str, of: Instance<'db>) {
        if default_layout(db, of).1.size.size > 0 {
            self.all.push(Entry {
                name: format!("{name}.defaults"),
                code: EntryCode::Defaults(of),
                def: of.def(db),
            });
        }
    }
}

/// Finds what `@export` marks in these files, and what a host needs to call
/// that.
pub(crate) fn entries<'db>(db: &'db dyn Database, files: &[SourceFile]) -> Entries<'db> {
    let mut entries = Entries::default();
    let mut classes = Vec::new();
    let files = files.iter().copied();
    let exported = files.flat_map(|file| defs(db, file).iter().copied());
    for def in exported.filter(|def| is_exported(db, *def)) {
        let instance = Instance::plain(db, def);
        let name = def.name(db);
        entries.functions.push(describe::function(db, instance));
        entries.all.push(Entry {
            name: name.into(),
            code: EntryCode::Function(instance),
            def,
        });
        entries.add_defaults(db, name, instance);
        for param in &signature(db, instance).params {
            if let Ty::Struct(class) = param.ty
                && !classes.contains(&class)
            {
                classes.push(class);
            }
        }
    }
    for class in classes {
        let Some(constructor) = describe::constructor(db, class) else {
            continue;
        };
        let init = init(db, class);
        entries.all.push(Entry {
            name: constructor.name.clone(),
            code: match init {
                Some(init) => EntryCode::Function(init),
                None => EntryCode::Fields(class),
            },
            def: init.unwrap_or(class).def(db),
        });
        if let Some(init) = init {
            entries.add_defaults(db, &constructor.name, init);
        }
        entries.constructors.push(constructor);
    }
    entries
}

/// Writes a function that makes a direct call from addresses.
///
/// `(result, args)`, where `args` points to the address of each argument, on a
/// machine whose addresses have `pointer` bytes.
pub(crate) fn invoke<'db>(
    db: &'db dyn Database,
    instance: Instance<'db>,
    pointer: u32,
) -> Function<'db> {
    let [result, list] = [0, 1];
    let mut locals = vec![Local::Pointer; 2];
    let mut body = Vec::new();
    let mut args = Vec::new();
    let mut read = |body: &mut Vec<Stmt<'db>>, place: Place| {
        locals.push(Local::Pointer);
        let to = locals.len() as u32 - 1;
        let address = load(Scalar::Address, place);
        body.push(Stmt::Point { to, address });
        to
    };
    let sig = signature(db, instance);
    for (slot, param) in (0..).zip(&sig.params) {
        let at = read(&mut body, Place::local(list).at(slot * pointer));
        if param.ty.is_view() {
            let len = Place::local(at).at(VIEW_LEN);
            args.push(Arg::Pointer(read(&mut body, Place::local(at))));
            args.push(Arg::Value(load(Scalar::Int(Int::Usize), len)));
        } else {
            args.push(match param.ty.scalar(db) {
                Some(scalar) => Arg::Value(load(scalar, Place::local(at))),
                None => Arg::Pointer(at),
            });
        }
    }
    let result = Place::local(result);
    let scalar = sig.returns.scalar(db).map(|scalar| {
        locals.push(Local::Scalar(scalar));
        (scalar, Place::local(locals.len() as u32 - 1))
    });
    body.push(Stmt::Call {
        to: match &scalar {
            Some((_, place)) => Some(place.clone()),
            None => (sig.returns != Ty::None).then(|| result.clone()),
        },
        callee: Callee::Def(instance),
        args,
    });
    if let Some((scalar, place)) = scalar {
        body.push(Stmt::Assign(result, load(scalar, place)));
    }
    Function {
        locals,
        params: 2,
        borrows: vec![Borrow::None; 2],
        result: None,
        body,
    }
}

/// Generates MIR for [`Callee::Record`]: `(log, site, size) -> address`.
pub(crate) fn record<'db>() -> Function<'db> {
    let [log, site, size, used, at] = [0, 1, 2, 3, 4];
    let load_u32 = |local| load(Scalar::U32, Place::local(local));
    let add = |a, b| expr(Scalar::U32, M::Binary(Op::Add, a, b));
    let sub = |a, b| expr(Scalar::U32, M::Binary(Op::Sub, a, b));
    let dropped = Place::local(log).at(4);
    let end = add(load_u32(used), load_u32(size));
    // Check `used > LOG_SIZE || size > LOG_SIZE - used` to prevent wrapping `used + size`.
    let limit = int(Scalar::U32, LOG_SIZE.into());
    let used_oob = expr(
        Scalar::Bool,
        M::Compare(CompareOp::Gt, load_u32(used), limit.clone()),
    );
    let remaining = sub(limit, load_u32(used));
    let too_large = expr(
        Scalar::Bool,
        M::Compare(CompareOp::Gt, load_u32(size), remaining),
    );
    let full = M::Or(used_oob, too_large);
    let mut start = Place::local(log).at(LOG_HEADER);
    start.indices.push(crate::mir::Index {
        index: load_u32(used),
        stride: 1,
        len: None,
    });
    Function {
        locals: vec![
            Local::Pointer,
            Local::Scalar(Scalar::U32),
            Local::Scalar(Scalar::U32),
            Local::Scalar(Scalar::U32),
            Local::Pointer,
        ],
        params: 3,
        borrows: vec![Borrow::None; 3],
        result: Some(Scalar::Address),
        body: vec![
            Stmt::Assign(Place::local(used), load(Scalar::U32, Place::local(log))),
            Stmt::If {
                test: expr(Scalar::Bool, full),
                then: vec![
                    Stmt::Assign(
                        dropped.clone(),
                        add(load(Scalar::U32, dropped), int(Scalar::U32, 1)),
                    ),
                    Stmt::Return(Some(int(Scalar::Address, 0))),
                ],
                orelse: Vec::new(),
            },
            Stmt::Point {
                to: at,
                address: expr(Scalar::Address, M::Address(start)),
            },
            Stmt::Assign(Place::local(log), end),
            Stmt::Assign(Place::local(at), load_u32(site)),
            Stmt::Return(Some(expr(Scalar::Address, M::Address(Place::local(at))))),
        ],
    }
}
