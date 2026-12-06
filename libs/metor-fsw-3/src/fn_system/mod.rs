//! Systems written as a single `#[system]` fn.
//!
//! Each parameter of the fn is a port, or another value the system reads
//! each cycle, such as the cycle time. [`FnSystem`] turns the fn into a
//! [`System`] or an [`AsyncSystem`].

mod array;
mod ctor;
mod param;
mod path;
mod set;

use core::marker::PhantomData;

use metor_proto::types::Timestamp;

use metor_fsw_3_ring::{NoWake, Notifier};

use crate::async_system::{AsyncSystem, Stop};
use crate::def::{DefCx, DefError};
use crate::port::InputWake;
use crate::{
    log,
    system::{System, SystemDef},
};

pub use array::ArrayParam;
pub use ctor::{Bound, Ctor, WithDef, WithIo};
pub(crate) use param::Instance;
pub use param::{Cycle, Defs, Param, Refresh, Views, Writers};
pub use path::ParamPath;
pub use set::{InSet, LOG_PORT, OutSet};

/// Describes the parameters of a system written as a fn.
pub trait FnSignature: Sized + 'static {
    /// The type of the `#[state]` parameter, or `()` if there is none.
    type State: 'static;
    /// The wake sink the fn's inputs use: `NoWake` for a cyclic fn or a
    /// sequence, `Notifier` for an async fn.
    type Wake: InputWake;
    type Params: Param<Self::Wake>;
    const NAME: &'static str;
    /// The name of each parameter, in order.
    const NAMES: &'static [&'static str];
    /// The fn's doc comment, with its lines joined by newlines.
    const DOC: &'static str = "";
}

/// A cyclic system written as a fn.
pub trait SystemFn: FnSignature<Wake = NoWake> {
    /// Runs one cycle.
    fn call(state: &mut Self::State, items: <Self::Params as Param<NoWake>>::Item<'_>);
}

/// An async system written as a fn.
///
/// Besides its ports, the fn receives a [`Stop`] that tells it when to end.
#[allow(async_fn_in_trait)]
pub trait AsyncSystemFn: FnSignature<Wake = Notifier> {
    /// Runs the system until `stop` resolves.
    async fn call(
        state: &mut Self::State,
        items: <Self::Params as Param<Notifier>>::Item<'_>,
        stop: Stop,
    );
}

/// Fails to compile unless `P` implements [`Param<W>`].
///
/// `#[system]` calls this once per parameter.
#[doc(hidden)]
#[inline(always)]
pub fn assert_param<P: Param<W>, W: InputWake>() {}

/// Runs a fn system as a [`System`] or an [`AsyncSystem`].
///
/// A [`SystemFn`] becomes a `System`, and an [`AsyncSystemFn`] becomes an
/// `AsyncSystem`.
pub struct FnSystem<S>(PhantomData<S>);

impl<S> core::fmt::Debug for FnSystem<S> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("FnSystem").finish()
    }
}

impl<S> Default for FnSystem<S> {
    fn default() -> Self {
        Self(PhantomData)
    }
}

impl<S: AsyncSystemFn> AsyncSystem for FnSystem<S> {
    type State = S::State;
    type Inputs = InSet<S>;
    type Outputs = OutSet<S>;

    fn def(cx: &DefCx<'_>) -> Result<SystemDef, DefError> {
        set::system_def::<S>(cx)
    }

    /// Runs the system, sending its log lines to its own `log` output.
    async fn run(
        &self,
        state: &mut S::State,
        inputs: &mut InSet<S>,
        outputs: &mut OutSet<S>,
        stop: Stop,
    ) {
        let mut cx = Cycle::new(Timestamp(0));
        let items = S::Params::get(&mut inputs.ins, &mut outputs.outs, &mut cx);
        let mut call = core::pin::pin!(S::call(state, items, stop));
        let log = &mut outputs.log;
        let dropped = &outputs.dropped;
        core::future::poll_fn(|cx| {
            let now = Timestamp::now();
            let poll = log::with_log_port(log, now, || call.as_mut().poll(cx));
            log.report_failed_writes(dropped, now);
            poll
        })
        .await;
    }
}

impl<S: SystemFn> System for FnSystem<S> {
    type State = S::State;
    type Inputs = InSet<S>;
    type Outputs = OutSet<S>;

    fn def(cx: &DefCx<'_>) -> Result<SystemDef, DefError> {
        set::system_def::<S>(cx)
    }

    /// Runs one cycle, sending its log lines to the system's own `log` output.
    ///
    /// Samples are refreshed before the fn runs. Failed writes are reported as a
    /// fault afterward.
    fn execute(
        &self,
        now: Timestamp,
        state: &mut S::State,
        inputs: &mut InSet<S>,
        outputs: &mut OutSet<S>,
    ) {
        log::with_log_port(&mut outputs.log, now, || {
            S::Params::refresh(&mut inputs.ins);
            let mut cx = Cycle::new(now);
            S::call(
                state,
                S::Params::get(&mut inputs.ins, &mut outputs.outs, &mut cx),
            );
        });
        outputs.report_failed_writes(now);
    }

    /// Logs a panic as a fault on the system's own `log` output.
    fn fault(&self, now: Timestamp, outputs: &mut OutSet<S>, message: &str) {
        outputs.log.fault(now, "panic", message.to_string());
    }
}

#[cfg(all(test, feature = "host"))]
mod tests;
