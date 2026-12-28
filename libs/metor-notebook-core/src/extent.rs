//! When a server's telemetry begins and ends.

use std::net::SocketAddr;
use std::ops::Range;

use metor_proto::types::{IntoLenPacket, Timestamp};
use metor_proto_wkt::{DumpMetadata, GetNodeManifest, NodeManifestResp};

use crate::sql::{Failure, connect};

/// How many components are asked for before their answers are read.
const AT_ONCE: usize = 32;

/// From the first sample to the last, both included. `None` if there are none.
///
/// The time a server says it was last updated is no use here: messages count for it, and a
/// notebook is kept in those.
pub async fn fetch(addr: SocketAddr) -> Result<Option<Range<Timestamp>>, Failure> {
    let mut client = connect(addr).await?;
    let known = client.request(&DumpMetadata).await?.component_metadata;
    let mut extent: Option<Range<Timestamp>> = None;
    for some in known.chunks(AT_ONCE) {
        for component in some {
            let component_id = component.component_id;
            let ask = (&GetNodeManifest { component_id }).with_request_id(1);
            client.send(ask).await.0.map_err(unreached)?;
        }
        for _ in some {
            let NodeManifestResp { nodes, head, .. } = client.recv(1).await?;
            let nodes = nodes.iter().map(|node| node.start_ts..node.end_ts);
            let head = head.map(|head| head.start_ts..head.end_ts);
            let all = extent.into_iter().chain(nodes).chain(head);
            extent = all.reduce(|a, b| a.start.min(b.start)..a.end.max(b.end));
        }
    }
    Ok(extent)
}

fn unreached(err: impl ToString) -> Failure {
    Failure::Unreached(err.to_string())
}

#[cfg(test)]
mod tests {
    use futures_lite::future::block_on;
    use stellarator::struc_con::{self, Joinable};

    use super::*;
    use crate::testing::{database, serve};

    #[test]
    fn messages_are_no_telemetry() {
        for (count, extent) in [(10, Some(Timestamp(0)..Timestamp(9_000_000))), (0, None)] {
            let (_dir, db) = database(count);
            let (addr, server) = serve(db.clone());
            db.push_msg(Timestamp::now(), [7; 8], b"hello").unwrap();
            let found = block_on(struc_con::stellar(move || fetch(addr)).join()).unwrap();
            assert_eq!(found.unwrap().unwrap(), extent);
            block_on(server.cancel()).unwrap();
        }
    }
}
