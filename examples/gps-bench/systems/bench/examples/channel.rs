//! Commands a channel of a running bench through its db, as a panel would.
//!
//! cargo run -p gps-bench-systems --example channel -- <db> <channel> <start|stop|abort|reset>
//!
//! Starting the `gps` channel turns the RF on.

use std::error::Error;
use std::net::SocketAddr;

use metor_proto_stellar::Client;
use metor_proto_wkt::{SequenceCommand, SequenceCommandKind};

const USAGE: &str = "channel <db> <channel> <start|stop|abort|reset>";

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [db, channel, command] = &args[..] else {
        return Err(USAGE.into());
    };
    let db: SocketAddr = db.parse()?;
    let command = match command.as_str() {
        "start" => SequenceCommandKind::Start,
        "stop" => SequenceCommandKind::Stop,
        "abort" => SequenceCommandKind::Abort,
        "reset" => SequenceCommandKind::Reset,
        _ => return Err(USAGE.into()),
    };
    let command = SequenceCommand {
        channel: channel.clone(),
        command,
    };
    stellarator::run(|| async move {
        let mut client = Client::connect(db).await?;
        client.send(&command).await.0?;
        println!("sent {command:?}");
        Ok(())
    })
}
