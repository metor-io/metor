//! Commands a channel of a running bench through its database, as a panel would.
//!
//! ```text
//! cargo run -p gps-bench-systems --example channel -- <db> <channel> <start|stop|abort|reset>
//! ```
//!
//! Starting the `gps` channel turns the RF on.

use std::error::Error;
use std::net::SocketAddr;

use metor_proto_stellar::Client;
use metor_proto_wkt::{SequenceCommand, SequenceCommandKind};

const USAGE: &str = "usage: channel <db> <channel> <start|stop|abort|reset>";

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [db_arg, channel, action]: [String; 3] = args.try_into().map_err(|_| USAGE)?;
    let addr: SocketAddr = db_arg.parse()?;
    let kind = match action.as_str() {
        "start" => SequenceCommandKind::Start,
        "stop" => SequenceCommandKind::Stop,
        "abort" => SequenceCommandKind::Abort,
        "reset" => SequenceCommandKind::Reset,
        other => return Err(format!("unknown command `{other}` ({USAGE})").into()),
    };
    let message = SequenceCommand {
        channel,
        command: kind,
    };
    stellarator::run(|| async move {
        let mut client = Client::connect(addr).await?;
        client.send(&message).await.0?;
        println!("sent {message:?}");
        Ok(())
    })
}
