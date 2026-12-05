//! [`InSet`] and [`OutSet`], the bound ports of a fn system.

use core::sync::atomic::AtomicU32;
use std::sync::Arc;

use metor_proto::types::Timestamp;

use crate::coordinator::MakeError;
use crate::def::{DefCx, DefError};
use crate::log::LogPort;
use crate::port::Output;
use crate::system::{BindCx, InputBinding, OutputBinding, PortDef, Ports, SystemDef};

use super::FnSignature;
use super::param::{Defs, Param, Views, Writers};
use super::path::ParamPath;

/// The output that every fn system writes its log events to.
pub const LOG_PORT: &str = "log";

/// The bound inputs of a fn system's parameters.
pub struct InSet<S: FnSignature> {
    pub(crate) ins: <S::Params as Param<S::Wake>>::In,
}

impl<S: FnSignature> core::fmt::Debug for InSet<S> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("InSet").finish()
    }
}

/// The bound outputs of a fn system's parameters, plus its `log` output.
///
/// Failed writes on any of the outputs are counted and reported together on
/// `log`.
pub struct OutSet<S: FnSignature> {
    pub(crate) outs: <S::Params as Param<S::Wake>>::Out,
    pub(crate) log: LogPort,
    pub(crate) dropped: Arc<AtomicU32>,
}

impl<S: FnSignature> core::fmt::Debug for OutSet<S> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("OutSet")
            .field("log", &self.log)
            .finish()
    }
}

impl<S: FnSignature> OutSet<S> {
    /// Reports the writes that failed since the last report.
    ///
    /// Writes at most one fault on `log`.
    pub(crate) fn report_failed_writes(&mut self, now: Timestamp) {
        self.log.report_failed_writes(&self.dropped, now);
    }
}

impl<S: FnSignature> Ports<InputBinding<S::Wake>> for InSet<S> {
    fn defs(cx: &DefCx<'_>) -> Result<Vec<PortDef>, DefError> {
        Ok(Defs::of::<S>(cx)?.inputs)
    }

    fn bind(inputs: Vec<InputBinding<S::Wake>>, _cx: &BindCx) -> Result<Self, MakeError> {
        let defs = Defs::declared::<S>();
        let mut views = Views::new(inputs, defs.param_inputs());
        let ins = S::Params::bind_in(&mut views);
        // PANIC Safety: the coordinator binds one list per port of the
        // definition these parameters produced.
        assert!(views.is_empty(), "more bindings than input params");
        Ok(Self { ins })
    }

    fn takes_config_ports() -> bool {
        Defs::declared::<S>().takes_inputs
    }
}

impl<S: FnSignature> Ports<OutputBinding> for OutSet<S> {
    fn defs(cx: &DefCx<'_>) -> Result<Vec<PortDef>, DefError> {
        let mut defs = Defs::of::<S>(cx)?;
        defs.push_log(cx);
        Ok(defs.outputs)
    }

    /// Binds the outputs, then `log`, handing `cx`'s queue to the `Cap`s.
    fn bind(outputs: Vec<OutputBinding>, cx: &BindCx) -> Result<Self, MakeError> {
        let defs = Defs::declared::<S>();
        let mut writers = Writers::new(
            outputs,
            defs.param_outputs() + 1,
            cx.instance.clone(),
            cx.io.clone(),
        );
        let outs = S::Params::bind_out(&ParamPath::Args(S::NAMES), &mut writers)?;
        // PANIC Safety: `defs` always appends the log as the last output.
        let log = writers
            .bindings
            .next()
            .expect("one writer for the log output");
        assert!(
            writers.bindings.is_empty(),
            "more bindings than output params"
        );
        Ok(Self {
            outs,
            log: LogPort::new(Output::new(log.writer)),
            dropped: writers.dropped,
        })
    }

    fn takes_config_ports() -> bool {
        Defs::declared::<S>().takes_outputs
    }
}

/// Returns fn system `S`'s definition, which records its `log` output and
/// its queue pair's ports.
pub(crate) fn system_def<S: FnSignature>(cx: &DefCx<'_>) -> Result<SystemDef, DefError> {
    let mut defs = Defs::of::<S>(cx)?;
    let log = defs.push_log(cx);
    Ok(SystemDef {
        name: S::NAME.into(),
        inputs: defs.inputs,
        outputs: defs.outputs,
        log: Some(log),
        grants: defs.grants,
        io: defs.io,
    })
}
