//! `Publish`, the link that sends a target's records to its peers.

use metor_proto::types::{PacketId, table_id};

use crate::coordinator::MakeError;
use crate::def::{DefCx, DefError};
use crate::io::{Buf, Cap, Endpoint, IoInit};
use crate::log::Log;
use crate::port::{DynInputs, Output};
use crate::record::RecordSchema;
use crate::system::{PortDef, SystemDef};
use crate::{Seq, SeqError, sequence};

use super::batch::Batcher;
use super::conns::{Conns, ConnsMem};
use super::{LinkParams, LinkStatus, StatusReporter, check_conn_cap, failed, made_once, wire};

/// A link that sends every record wired into it to its peers over
/// metor-proto.
pub struct Publish {
    params: LinkParams,
    /// The connections' buffers and the batch's, until the body binds them.
    mem: Option<(ConnsMem, Buf)>,
}

impl core::fmt::Debug for Publish {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Publish")
            .field("params", &self.params)
            .finish()
    }
}

impl Publish {
    /// Allocates the connections' buffers and the batch's.
    pub fn new(params: LinkParams, io: &mut IoInit<'_>) -> Result<Self, MakeError> {
        let conns = ConnsMem::make(io, params.conns())?;
        let scratch = io.alloc(params.conn_cap)?;
        Ok(Self {
            params,
            mem: Some((conns, scratch)),
        })
    }
}

/// Runs the `Publish` link.
///
/// Each new connection is first sent the announce, which describes every
/// input port's schema. After that, each cycle the link collects the records
/// waiting on its inputs into a batch and queues it on every connection.
#[sequence]
pub async fn publish(
    #[state] s: &mut Publish,
    seq: &Seq,
    ep: &Cap<Endpoint>,
    inputs: &mut DynInputs,
    link_status: &mut Output<LinkStatus>,
    log: &mut Log,
) -> Result<(), SeqError> {
    let defs: Vec<PortDef> = inputs.iter_mut().map(|(def, _)| def.clone()).collect();
    let LinkParams {
        namespace, link, ..
    } = &s.params;
    let (announce, ids) = wire::announce(&defs, namespace.as_deref(), link);
    let (mem, scratch) = s.mem.take().ok_or_else(made_once)?;
    let mut conns = Conns::new(mem, ep, &announce, 0).map_err(failed)?;
    let mut batcher = Batcher::new(ids, scratch);
    let mut reporter = StatusReporter::default();
    loop {
        let turn = conns.poll(|_, _| {});
        if let Some(batch) = batcher.fill(inputs) {
            conns.broadcast(batch);
        }
        reporter.report(turn, &conns, 0, seq.now(), link_status, log);
        seq.next_cycle().await;
    }
}

/// Validates a `Publish`'s dynamic inputs: frame table ids must be unique and
/// every port's records must fit `conn_cap`.
pub(super) fn check_def(cx: &DefCx<'_>, def: &SystemDef) -> Result<(), DefError> {
    let start = usize::from(def.inputs.first().is_some_and(|p| p.name == "abort"));
    let end = def
        .inputs
        .iter()
        .position(PortDef::is_io)
        .unwrap_or(def.inputs.len());
    let ports = &def.inputs[start..end];
    check_table_ids(ports)?;
    check_conn_cap(cx, ports)
}

/// Rejects two frame ports whose tables share an id.
fn check_table_ids(ports: &[PortDef]) -> Result<(), DefError> {
    let mut seen: Vec<(PacketId, &str)> = Vec::with_capacity(ports.len());
    for port in ports {
        let RecordSchema::Frame { vtable, .. } = &port.schema else {
            continue;
        };
        let id = table_id(vtable);
        if let Some((_, other)) = seen.iter().find(|(known, _)| *known == id) {
            return Err(DefError::TableIdCollision {
                port: port.name.to_string(),
                other: other.to_string(),
            });
        }
        seen.push((id, &port.name));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::DefCx;
    use crate::port::Input;
    use crate::tests::utils::{Fixed, Imu};

    use super::*;

    #[test]
    fn test_reject_colliding_tables() {
        let imu = Input::<Imu>::def(&DefCx::empty(), "plant.imu");
        let fixed = Input::<Fixed>::def(&DefCx::empty(), "cmds.fixed");
        let twin = PortDef {
            name: "copy.imu".into(),
            ..imu.clone()
        };
        assert_eq!(check_table_ids(&[imu.clone(), fixed.clone()]), Ok(()));
        assert_eq!(
            check_table_ids(&[imu, fixed.clone(), twin, fixed]),
            Err(DefError::TableIdCollision {
                port: "copy.imu".into(),
                other: "plant.imu".into(),
            }),
            "messages may share an id; tables may not"
        );
    }
}
