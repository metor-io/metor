//! The step that runs a sequence.

use core::future::{Future, poll_fn};
use core::pin::{Pin, pin};
use core::sync::atomic::AtomicU32;
use core::task::{Context, Poll, Waker};
use std::rc::Rc;
use std::sync::Arc;

use metor_fsw_3_ring::NoWake;
use metor_proto::types::Timestamp;

use crate::channel::{Abort, AbortRequest};
use crate::coordinator::{EndReason, Step, StepCx};
use crate::fn_system::{Cycle, InSet, OutSet, Param, Refresh};
use crate::log::{self, LogPort};
use crate::port::Input;

use super::{Seq, SeqError, SeqOutputs, SequenceFn};

/// A sequence's body, boxed as a future.
type Run = Pin<Box<dyn Future<Output = Result<(), SeqError>>>>;

/// Where a sequence's body is.
enum Body {
    Running(Run),
    Ended(EndReason),
}

/// Runs one sequence, polling its body once per cycle until it ends.
pub(crate) struct SequenceStep {
    /// Declared first so `body` drops while `log` and `seq` are still live.
    body: Body,
    seq: Rc<Seq<'static>>,
    abort: Option<Abort>,
    log: LogPort,
    /// Counts failed writes on the outputs the body owns.
    dropped: Arc<AtomicU32>,
}

impl Drop for SequenceStep {
    fn drop(&mut self) {
        if matches!(self.body, Body::Running(_)) {
            self.finish(self.seq.now(), EndReason::Completed);
        }
    }
}

impl SequenceStep {
    /// Replaces the running body with `end`, dropping the future with `log` active.
    fn finish(&mut self, now: Timestamp, end: EndReason) {
        let done = core::mem::replace(&mut self.body, Body::Ended(end));
        log::with_log_port(&mut self.log, now, || drop(done));
        self.abort = None;
    }

    /// Creates the sequence's body over its bound ports.
    ///
    /// The body does not start running until it is first polled.
    pub(crate) fn new<S: SequenceFn>(
        state: S::State,
        abort: Input<AbortRequest>,
        inputs: InSet<S>,
        outputs: SeqOutputs<S>,
    ) -> Self {
        let InSet { ins } = inputs;
        let SeqOutputs { outs, alarms } = outputs;
        let OutSet { outs, log, dropped } = outs;
        let seq = Rc::new(Seq::with_alarms(alarms));
        Self {
            body: Body::Running(Box::pin(run::<S>(state, ins, outs, seq.clone()))),
            seq,
            abort: Some(Abort::new(abort)),
            log,
            dropped,
        }
    }

    /// How a body that returned `result` ended.
    fn end_reason(result: Result<(), SeqError>) -> EndReason {
        match result {
            Ok(()) => EndReason::Completed,
            Err(SeqError::Aborted) => EndReason::Aborted,
            Err(SeqError::TimedOut) => EndReason::Failed("timed out".into()),
            Err(SeqError::Failed(reason)) => EndReason::Failed(reason),
        }
    }
}

/// Runs the sequence's body.
///
/// The parameters are created inside the same future, so they can borrow
/// the state and ports it holds across `.await` points. Each poll refreshes
/// the samples, unless the sequence is aborted, then advances the body.
async fn run<S: SequenceFn>(
    mut state: S::State,
    mut ins: <S::Params as Param<NoWake>>::In,
    mut outs: <S::Params as Param<NoWake>>::Out,
    seq: Rc<Seq<'static>>,
) -> Result<(), SeqError> {
    let mut cx = Cycle::with_seq(seq.now(), &seq);
    let (items, mut samples) = S::Params::get_sampled(&mut ins, &mut outs, &mut cx);
    let mut body = pin!(S::call(&mut state, items));
    poll_fn(|cx| {
        if seq.aborted() {
            return Poll::Ready(Err(SeqError::Aborted));
        }
        samples.refresh();
        if let Err(err) = seq.step_watches() {
            return Poll::Ready(Err(err));
        }
        seq.poll_body(body.as_mut(), cx)
    })
    .await
}

impl Step for SequenceStep {
    fn execute(&mut self, now: Timestamp, _cx: &mut StepCx<'_>) {
        self.seq.set_now(now);
        if self.abort.as_mut().is_some_and(Abort::requested) {
            let _ = self.seq.abort();
        }
        let Body::Running(run) = &mut self.body else {
            return;
        };
        let polled = log::with_log_port(&mut self.log, now, || {
            run.as_mut().poll(&mut Context::from_waker(Waker::noop()))
        });
        let failed = if let Poll::Ready(result) = polled {
            let end = Self::end_reason(result);
            let reason = match &end {
                EndReason::Failed(reason) => Some(reason.clone()),
                _ => None,
            };
            self.finish(now, end);
            reason
        } else {
            None
        };
        self.log.report_failed_writes(&self.dropped, now);
        // A failure's reason is logged too, since that line is the only way a
        // pack's host sees it.
        if let Some(reason) = failed {
            self.log.fault(now, "failed", reason);
        }
    }

    fn fault(&mut self, now: Timestamp, message: &str) {
        self.log.fault(now, "panic", message.to_string());
        let _ = self.seq.abort();
        self.finish(now, EndReason::Panicked);
        self.log.report_failed_writes(&self.dropped, now);
    }

    fn ended(&self) -> Option<&EndReason> {
        match &self.body {
            Body::Running(_) => None,
            Body::Ended(end) => Some(end),
        }
    }
}
