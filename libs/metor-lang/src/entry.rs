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
use crate::types::{self, Int, Size, Ty, is_frame, output_frames, signature, size};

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
/// `step(state, now, params, inputs, outputs) -> status`, on a machine whose
/// pointers have this many bytes. [`Input`](crate::manifest::Input) and
/// [`Output`](crate::manifest::Output) say what the last two point to.
pub(crate) fn step<'db>(db: &'db dyn Database, def: Def<'db>, pointer: u32) -> Function<'db> {
    let [state, now, params, inputs, outputs] = [0, 1, 2, 3, 4];
    let mut locals = vec![Local::Pointer; 5];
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
    let mut body = Vec::new();
    let published = types::outputs(db, sig);
    let mut queues = Vec::with_capacity(published.len());
    for slot in (0_u32..).take(published.len()) {
        let queue = local(Local::Pointer);
        body.push(Stmt::Point {
            to: queue,
            address: load(Scalar::Address, Place::local(outputs).at(slot * pointer)),
        });
        for count in [0, 4] {
            let count = Place::local(queue).at(count);
            body.push(Stmt::Assign(count, int(Scalar::U32, 0)));
        }
        queues.push(queue);
    }
    let returned = match published.last() {
        Some(output) if output.name.is_none() => queues.pop().zip(Some(output.frame)),
        _ => None,
    };
    let mut queues = queues.into_iter();
    let mut args = Vec::new();
    if sig.ctx.as_ref().is_some_and(|ctx| ctx.state.is_some()) {
        args.push(Arg::Pointer(state));
    }
    args.push(Arg::Value(load(Scalar::I64, Place::local(now))));
    let mut slot = 0;
    for param in &sig.params {
        if let Ty::Output(..) = param.ty {
            args.extend(queues.next().map(Arg::Pointer));
            continue;
        }
        if let Ty::Input(_) = param.ty {
            let queue = local(Local::Pointer);
            body.push(Stmt::Point {
                to: queue,
                address: load(Scalar::Address, Place::local(inputs).at(slot * pointer)),
            });
            slot += 1;
            args.push(Arg::Pointer(queue));
            continue;
        }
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

    let result = returned.map(|(queue, frame)| {
        let size = |ty| size(db, ty).expect("a checked result has a size");
        let Size { size: bytes, align } = size(&sig.returns);
        let result = Place::local(local(Local::Memory { size: bytes, align }));
        (result, queue, size(frame))
    });
    body.push(Stmt::Call {
        to: result.as_ref().map(|(result, ..)| result.clone()),
        callee: Callee::Def(instance),
        args,
    });
    if let Some((result, queue, frame)) = result {
        let publish = vec![
            Stmt::Copy {
                to: Place::local(queue).at(output_frames(frame)),
                from: result.clone(),
                size: frame.size,
            },
            Stmt::Assign(Place::local(queue), int(Scalar::U32, 1)),
        ];
        if let Ty::Option(_) = sig.returns {
            body.push(Stmt::If {
                test: load(Scalar::Bool, result.at(frame.size)),
                then: publish,
                orelse: Vec::new(),
            });
        } else {
            body.extend(publish);
        }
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
