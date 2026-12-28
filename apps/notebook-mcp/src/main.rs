use std::net::{IpAddr, SocketAddr, ToSocketAddrs};

use clap::Parser;
use metor_notebook_mcp::Notebooks;
use rmcp::ServiceExt;

/// Lets an agent take part in the notebooks of a metor-db server, over MCP on stdin and stdout.
#[derive(Parser)]
#[command(version, about)]
struct Args {
    /// The metor-db server that keeps the notebooks, such as 127.0.0.1:2240.
    #[arg(long, value_name = "ADDR", value_parser = resolve)]
    connect: SocketAddr,
}

fn resolve(addr: &str) -> Result<SocketAddr, String> {
    if addr.parse::<IpAddr>().is_ok() || !addr.contains(':') {
        return Err(format!("it needs a port too, as in {addr}:2240"));
    }
    let mut found = addr.to_socket_addrs().map_err(|err| err.to_string())?;
    found.next().ok_or_else(|| "it has no address".into())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Stdout is the protocol's.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()),
        )
        .init();
    let notebooks = Notebooks::new(Args::parse().connect);
    let serve = async {
        let service = notebooks.clone().serve(rmcp::transport::stdio()).await?;
        service.waiting().await?;
        Ok(())
    };
    let result: Result<(), Box<dyn std::error::Error>> = tokio::select! {
        result = serve => result,
        () = stopped() => Ok(()),
    };
    // The others see it go, and what it changed last is stored.
    notebooks.close().await;
    // Reading stdin holds a thread that would keep the process.
    if let Err(err) = &result {
        eprintln!("{err}");
    }
    std::process::exit(i32::from(result.is_err()))
}

/// Waits until the process is asked to stop.
async fn stopped() {
    let interrupted = tokio::signal::ctrl_c();
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut terminated) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = interrupted => {}
                _ = terminated.recv() => {}
            }
            return;
        }
    }
    let _ = interrupted.await;
}
