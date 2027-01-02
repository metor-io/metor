//! Functions the compiler writes itself, in MIR so that both backends share
//! them.

use salsa::{Database, SalsaValue};

use crate::db::{Def, Instance, SourceFile, defs, is_exported};
use crate::describe;
use crate::lower::{VIEW_LEN, default_layout};
#[cfg(any(feature = "native", feature = "verify"))]
use crate::lower::{default_fields, default_memory, default_params, lower};
use crate::manifest;
use crate::mir::{Arg, Borrow, Callee, Expr, Function, Index, Local, Op, Place, Scalar, Stmt};
use crate::node;
use crate::syntax::CompareOp;
use crate::types::{Ty, init, signature};

/// Bytes of the log before its records: how many are used, and how many
/// records did not fit.
pub(crate) const LOG_HEADER: u32 = 8;
/// Bytes of records it holds.
pub(crate) const LOG_SIZE: u32 = 4096 - LOG_HEADER;

/// A host-callable entry point.
#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) struct Entry<'db> {
    /// Export name in WebAssembly.
    pub name: String,
    pub code: EntryCode<'db>,
    /// Definition where diagnostics for this entry point are reported.
    pub def: Def<'db>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, SalsaValue)]
pub(crate) enum EntryCode<'db> {
    Function(Instance<'db>),
    /// Writes default values of a function's parameters.
    Defaults(Instance<'db>),
    /// Initializes a class whose fields all have defaults.
    Fields(Instance<'db>),
    /// Initializes the memory of a node.
    Memory(Instance<'db>),
}

#[cfg(any(feature = "native", feature = "verify"))]
impl<'db> EntryCode<'db> {
    pub(crate) fn body(self, db: &'db dyn Database) -> &'db Function<'db> {
        match self {
            EntryCode::Function(instance) => &lower(db, instance).function,
            EntryCode::Defaults(instance) => default_params(db, instance),
            EntryCode::Fields(instance) => default_fields(db, instance),
            EntryCode::Memory(instance) => &default_memory(db, instance).function,
        }
    }
}

/// All host-callable entry points and their manifest descriptors.
#[derive(Debug, Default)]
pub(crate) struct Entries<'db> {
    pub all: Vec<Entry<'db>>,
    pub functions: Vec<manifest::Function>,
    pub constructors: Vec<manifest::Function>,
}

impl<'db> Entries<'db> {
    /// Adds a `<name>.defaults` entry point if `instance` has any parameter defaults.
    fn add_defaults(&mut self, db: &'db dyn Database, name: &str, instance: Instance<'db>) {
        if default_layout(db, instance).1.size.size > 0 {
            self.all.push(Entry {
                name: format!("{name}.defaults"),
                code: EntryCode::Defaults(instance),
                def: instance.def(db),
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
        let described = describe::function(db, instance);
        if let Some(memory) = &described.memory {
            entries.all.push(Entry {
                name: memory.constructor.clone(),
                code: EntryCode::Memory(instance),
                def,
            });
        }
        entries.functions.push(described);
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
        let init_fn = init(db, class);
        entries.all.push(Entry {
            name: constructor.name.clone(),
            code: match init_fn {
                Some(init_fn) => EntryCode::Function(init_fn),
                None => EntryCode::Fields(class),
            },
            def: init_fn.unwrap_or(class).def(db),
        });
        if let Some(init_fn) = init_fn {
            entries.add_defaults(db, &constructor.name, init_fn);
        }
        entries.constructors.push(constructor);
    }
    entries
}

/// Generates an indirect wrapper calling `instance` from an array of argument
/// pointers: `(result_ptr, args_ptr)` for targets with `pointer_size`-byte pointers.
pub(crate) fn invoke<'db>(
    db: &'db dyn Database,
    instance: Instance<'db>,
    pointer_size: u32,
) -> Function<'db> {
    let [result_local, args_ptr] = [0, 1];
    let mut locals = vec![Local::Pointer; 2];
    let mut body = Vec::new();
    let mut args = Vec::new();
    let mut load_ptr = |body: &mut Vec<Stmt<'db>>, place: Place| {
        locals.push(Local::Pointer);
        let to = locals.len() as u32 - 1;
        let address = Expr::load(Scalar::Address, place);
        body.push(Stmt::Point { to, address });
        to
    };
    let sig = signature(db, instance);
    for (slot, param) in sig.params.iter().enumerate() {
        let arg_ptr = load_ptr(
            &mut body,
            Place::local(args_ptr).offset_by(slot as u32 * pointer_size),
        );
        if param.ty.is_view() {
            let len = Place::local(arg_ptr).offset_by(VIEW_LEN);
            args.push(Arg::Pointer(load_ptr(&mut body, Place::local(arg_ptr))));
            args.push(Arg::Value(Expr::load(Scalar::USIZE, len)));
        } else {
            args.push(match param.ty.scalar(db) {
                Some(scalar) => Arg::Value(Expr::load(scalar, Place::local(arg_ptr))),
                None => Arg::Pointer(arg_ptr),
            });
        }
    }
    if node::takes_memory(db, instance.def(db)) {
        let slot = sig.params.len() as u32 * pointer_size;
        let at = Place::local(args_ptr).offset_by(slot);
        args.push(Arg::Pointer(load_ptr(&mut body, at)));
    }
    let result_place = Place::local(result_local);
    let scalar_ret = sig.returns.scalar(db).map(|scalar| {
        locals.push(Local::Scalar(scalar));
        (scalar, Place::local(locals.len() as u32 - 1))
    });
    body.push(Stmt::Call {
        to: match &scalar_ret {
            Some((_, place)) => Some(place.clone()),
            None => (sig.returns != Ty::None).then(|| result_place.clone()),
        },
        callee: Callee::Def(instance),
        args,
    });
    if let Some((scalar, place)) = scalar_ret {
        body.push(Stmt::Assign(result_place, Expr::load(scalar, place)));
    }
    Function {
        locals,
        param_count: 2,
        borrows: vec![Borrow::None; 2],
        result: None,
        body,
    }
}

/// Generates MIR for [`Callee::Record`]: `(log, site, size) -> address`.
pub(crate) fn record<'db>() -> Function<'db> {
    let [log, site, record_size, used, record_ptr] = [0, 1, 2, 3, 4];
    let load_u32 = |local| Expr::load(Scalar::U32, Place::local(local));
    let add = |a, b| Expr::binary(Op::Add, a, b);
    let sub = |a, b| Expr::binary(Op::Sub, a, b);
    let dropped = Place::local(log).offset_by(4);
    let next_used = add(load_u32(used), load_u32(record_size));
    // Check `used > LOG_SIZE || record_size > LOG_SIZE - used` to prevent wrapping `used + record_size`.
    let limit = Expr::int(Scalar::U32, LOG_SIZE.into());
    let used_oob = Expr::compare(CompareOp::Gt, load_u32(used), limit.clone());
    let remaining = sub(limit, load_u32(used));
    let too_large = Expr::compare(CompareOp::Gt, load_u32(record_size), remaining);
    let full = Expr::or(used_oob, too_large);
    let mut start = Place::local(log).offset_by(LOG_HEADER);
    start.indices.push(Index {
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
        param_count: 3,
        borrows: vec![Borrow::None; 3],
        result: Some(Scalar::Address),
        body: vec![
            Stmt::Assign(
                Place::local(used),
                Expr::load(Scalar::U32, Place::local(log)),
            ),
            Stmt::If {
                test: full,
                then: vec![
                    Stmt::Assign(
                        dropped.clone(),
                        add(Expr::load(Scalar::U32, dropped), Expr::int(Scalar::U32, 1)),
                    ),
                    Stmt::Return(Some(Expr::int(Scalar::Address, 0))),
                ],
                orelse: Vec::new(),
            },
            Stmt::Point {
                to: record_ptr,
                address: Expr::address(start),
            },
            Stmt::Assign(Place::local(log), next_used),
            Stmt::Assign(Place::local(record_ptr), load_u32(site)),
            Stmt::Return(Some(Expr::address(Place::local(record_ptr)))),
        ],
    }
}
