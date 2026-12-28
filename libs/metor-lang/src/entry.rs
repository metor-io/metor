//! Functions the compiler writes itself, in MIR so that both backends share
//! them.

use salsa::Database;

use crate::db::{Def, Instance};
use crate::lower::system_params;
use crate::manifest::{RAN, WAITING};
use crate::mir::{
    Arg, Borrow, Callee, Expr, ExprKind as M, Function, Local, Op, Place, Scalar, Stmt,
};
use crate::syntax::CompareOp;
use crate::types::{self, Int, Ty, is_frame, signature, size};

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

/// Writes a system's `step`, which unpacks the host's pointers for its body.
///
/// `step(state, now, params, inputs, outputs, written) -> status`, on a machine
/// whose pointers have this many bytes. Bit `i` of `written` says whether it
/// wrote output `i`.
pub(crate) fn step<'db>(db: &'db dyn Database, def: Def<'db>, pointer: u32) -> Function<'db> {
    let [state, now, params, inputs, outputs, written] = [0, 1, 2, 3, 4, 5];
    let mut locals = vec![Local::Pointer; 6];
    locals[now as usize] = Local::Scalar(Scalar::I64);
    let count = locals.len();
    let mut local = |kind| {
        locals.push(kind);
        locals.len() as u32 - 1
    };
    let status = |status: i32| Stmt::Return(Some(int(Scalar::Int(Int::I32), status.into())));

    let instance = Instance::plain(db, def);
    let sig = signature(db, instance);
    let (names, layout) = system_params(db, def);
    let mut body = vec![Stmt::Assign(Place::local(written), int(Scalar::U32, 0))];
    let mut args = Vec::new();
    if sig.ctx.as_ref().is_some_and(|ctx| ctx.state.is_some()) {
        args.push(Arg::Pointer(state));
    }
    args.push(Arg::Value(load(Scalar::I64, Place::local(now))));
    let mut slot = 0;
    for param in &sig.params {
        if is_frame(db, &param.ty) {
            let sample = local(Local::Pointer);
            body.push(Stmt::Point {
                to: sample,
                address: load(Scalar::Address, Place::local(inputs).at(slot * pointer)),
            });
            slot += 1;
            if !matches!(param.ty, Ty::Option(_)) {
                body.push(Stmt::If {
                    test: expr(Scalar::Bool, M::NotNull(sample)),
                    then: Vec::new(),
                    orelse: vec![status(WAITING)],
                });
            }
            args.push(Arg::Pointer(sample));
            continue;
        }
        let index = names
            .iter()
            .position(|p| p.name == param.name)
            .expect("system parameter is present in layout");
        let place = Place::local(params).at(layout.offsets[index]);
        let scalar = param.ty.scalar(db);
        args.push(match scalar {
            Some(scalar) => Arg::Value(load(scalar, place)),
            None => Arg::Address(place),
        });
    }

    let returned = types::outputs(db, &sig.returns).expect("the head was checked");
    let result = (!returned.is_empty()).then(|| {
        let size = size(db, &sig.returns).expect("a checked result has a size");
        let (size, align) = (size.size, size.align);
        Place::local(local(Local::Memory { size, align }))
    });
    body.push(Stmt::Call {
        to: result.clone(),
        callee: Callee::Def(instance),
        args,
    });
    if let Some(result) = result {
        // Whether the optional value at `at`, whose payload is a `ty`, is there.
        let is_there = |at: &Place, ty: &Ty<'db>| {
            let payload = size(db, ty).expect("a checked result has a size").size;
            load(Scalar::Bool, at.at(payload))
        };
        let mask = Place::local(local(Local::Scalar(Scalar::U32)));
        let mut publish = Vec::new();
        for (slot, output) in (0_u32..).zip(&returned) {
            let from = result.at(output.offset);
            let to = local(Local::Pointer);
            let bit = int(Scalar::U32, 1 << slot);
            let bits = M::Binary(Op::Or, load(Scalar::U32, mask.clone()), bit);
            let write = vec![
                Stmt::Point {
                    to,
                    address: load(Scalar::Address, Place::local(outputs).at(slot * pointer)),
                },
                Stmt::Copy {
                    to: Place::local(to),
                    from: from.clone(),
                    size: size(db, &output.frame).expect("a frame has a size").size,
                },
                Stmt::Assign(mask.clone(), expr(Scalar::U32, bits)),
            ];
            if output.optional {
                publish.push(Stmt::If {
                    test: is_there(&from, &output.frame),
                    then: write,
                    orelse: Vec::new(),
                });
            } else {
                publish.extend(write);
            }
        }
        body.push(Stmt::Assign(mask.clone(), int(Scalar::U32, 0)));
        if let Ty::Option(inner) = &sig.returns {
            body.push(Stmt::If {
                test: is_there(&result, inner),
                then: publish,
                orelse: Vec::new(),
            });
        } else {
            body.extend(publish);
        }
        // Last, so that a trap publishes nothing.
        let mask = load(Scalar::U32, mask);
        body.push(Stmt::Assign(Place::local(written), mask));
    }
    body.push(status(RAN));
    Function {
        locals,
        params: count,
        borrows: vec![Borrow::None; count],
        result: Some(Scalar::Int(Int::I32)),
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
