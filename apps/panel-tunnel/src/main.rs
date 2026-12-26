//! Serves the browser build of metor-panel and tunnels its TCP connections.
//!
//! A page can't open sockets, so the panel's `TcpStream::connect(addr)`
//! opens a WebSocket to `/tunnel?target=addr` here instead; this dials
//! `addr` and relays bytes both ways, one binary message per read. Anything
//! else is a file from `--serve`, so the page and its tunnel share an origin
//! and the page needs no configuration.
//!
//! The tunnel dials on behalf of whoever can reach it, so by default it only
//! dials loopback addresses; `--allow` widens that.

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;

use axum::{
    Router,
    extract::{
        Query, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use clap::Parser;
use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tower_http::services::ServeDir;

#[derive(Parser)]
#[command(version, about)]
struct Args {
    /// Address to listen on.
    #[arg(long, default_value = "127.0.0.1:2280")]
    listen: SocketAddr,
    /// Directory holding the built page (`just panel-web`), served at `/`.
    #[arg(long)]
    serve: Option<PathBuf>,
    /// Also allow dialing this IP (any port) or `ip:port`; `any` allows
    /// everything. Repeatable. Loopback is always allowed.
    #[arg(long = "allow", value_name = "ADDR")]
    allow: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Allow {
    Any,
    Ip(IpAddr),
    Addr(SocketAddr),
}

impl Allow {
    fn parse(text: &str) -> Result<Self, String> {
        if text == "any" {
            return Ok(Allow::Any);
        }
        if let Ok(addr) = text.parse::<SocketAddr>() {
            return Ok(Allow::Addr(addr));
        }
        text.parse::<IpAddr>()
            .map(Allow::Ip)
            .map_err(|_| format!("--allow {text}: expected `any`, an IP or an ip:port"))
    }

    fn permits(&self, addr: SocketAddr) -> bool {
        match self {
            Allow::Any => true,
            Allow::Ip(ip) => *ip == addr.ip(),
            Allow::Addr(allowed) => *allowed == addr,
        }
    }
}

fn permitted(allow: &[Allow], addr: SocketAddr) -> bool {
    addr.ip().is_loopback() || allow.iter().any(|a| a.permits(addr))
}

#[derive(serde::Deserialize)]
struct TunnelQuery {
    target: String,
}

fn origin_allowed(origin: Option<&str>, host: Option<&str>) -> bool {
    let Some(origin) = origin else {
        return true;
    };
    let origin_host = origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"))
        .map(|rest| rest.trim_end_matches('/'));
    origin_host.is_some() && origin_host == host
}

async fn tunnel(
    ws: WebSocketUpgrade,
    headers: HeaderMap,
    Query(query): Query<TunnelQuery>,
    State(allow): State<Arc<Vec<Allow>>>,
) -> Response {
    let origin = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok());
    let host = headers.get(header::HOST).and_then(|v| v.to_str().ok());
    if !origin_allowed(origin, host) {
        tracing::warn!(?origin, ?host, "refused: cross-origin WebSocket upgrade");
        return (StatusCode::FORBIDDEN, "cross-origin tunnel request refused").into_response();
    }
    let addrs = match tokio::net::lookup_host(&query.target).await {
        Ok(addrs) => addrs.collect::<Vec<_>>(),
        Err(err) => {
            return (StatusCode::BAD_REQUEST, format!("{}: {err}", query.target)).into_response();
        }
    };
    let permitted_addrs: Vec<SocketAddr> = addrs
        .into_iter()
        .filter(|addr| permitted(&allow, *addr))
        .collect();
    if permitted_addrs.is_empty() {
        tracing::warn!(target = %query.target, "refused: not an allowed address");
        return (
            StatusCode::FORBIDDEN,
            format!("{} is not allowed (see --allow)", query.target),
        )
            .into_response();
    }
    let mut connected = None;
    let mut last_err = None;
    for addr in permitted_addrs {
        match TcpStream::connect(addr).await {
            Ok(stream) => {
                connected = Some((addr, stream));
                break;
            }
            Err(err) => {
                tracing::info!(%addr, %err, "dial failed");
                last_err = Some((addr, err));
            }
        }
    }
    let Some((addr, stream)) = connected else {
        let (addr, err) = last_err.expect("non-empty permitted_addrs");
        return (StatusCode::BAD_GATEWAY, format!("{addr}: {err}")).into_response();
    };
    let _ = stream.set_nodelay(true);
    tracing::info!(%addr, "tunnel open");
    ws.on_upgrade(move |socket| relay(socket, stream, addr))
}

/// Pumps bytes between the page and `stream` until either side closes.
async fn relay(socket: WebSocket, stream: TcpStream, addr: SocketAddr) {
    let (mut ws_tx, mut ws_rx) = socket.split();
    let (mut tcp_rx, mut tcp_tx) = stream.into_split();
    let up = async {
        while let Some(Ok(msg)) = ws_rx.next().await {
            match msg {
                Message::Binary(bytes) => {
                    if tcp_tx.write_all(&bytes).await.is_err() {
                        break;
                    }
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
        let _ = tcp_tx.shutdown().await;
    };
    let down = async {
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            match tcp_rx.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if ws_tx
                        .send(Message::Binary(buf[..n].to_vec().into()))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            }
        }
        let _ = ws_tx.close().await;
    };
    tokio::select! {
        _ = up => {}
        _ = down => {}
    }
    tracing::info!(%addr, "tunnel closed");
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "panel_tunnel=info".into()),
        )
        .init();
    let args = Args::parse();
    let allow = match args.allow.iter().map(|a| Allow::parse(a)).collect() {
        Ok(allow) => Arc::new(allow),
        Err(err) => {
            eprintln!("{err}");
            std::process::exit(2);
        }
    };
    let mut app = Router::new()
        .route("/tunnel", get(tunnel))
        .with_state(allow);
    if let Some(dir) = &args.serve {
        // `js-profiling` lets the page sample itself (wasm frames included)
        // with the JS Self-Profiling API, to see what blocks a slow load.
        app = app.fallback_service(ServeDir::new(dir)).layer(
            tower_http::set_header::SetResponseHeaderLayer::overriding(
                axum::http::header::HeaderName::from_static("document-policy"),
                axum::http::HeaderValue::from_static("js-profiling"),
            ),
        );
    }
    let listener = match tokio::net::TcpListener::bind(args.listen).await {
        Ok(listener) => listener,
        Err(err) => {
            eprintln!("bind {}: {err}", args.listen);
            std::process::exit(1);
        }
    };
    match &args.serve {
        Some(dir) => tracing::info!("serving {} at http://{}/", dir.display(), args.listen),
        None => tracing::info!("tunnel at ws://{}/tunnel", args.listen),
    }
    if let Err(err) = axum::serve(listener, app).await {
        eprintln!("serve: {err}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_is_always_allowed_and_others_need_allow() {
        let local: SocketAddr = "127.0.0.1:2240".parse().unwrap();
        let remote: SocketAddr = "10.0.0.5:2240".parse().unwrap();
        assert!(permitted(&[], local));
        assert!(!permitted(&[], remote));
        assert!(permitted(&[Allow::parse("10.0.0.5").unwrap()], remote));
        assert!(!permitted(&[Allow::parse("10.0.0.5:9").unwrap()], remote));
        assert!(permitted(&[Allow::parse("any").unwrap()], remote));
        assert!(Allow::parse("nonsense").is_err());
    }

    #[test]
    fn origin_must_match_host_when_present() {
        assert!(origin_allowed(None, Some("127.0.0.1:2280")));
        assert!(origin_allowed(
            Some("http://127.0.0.1:2280"),
            Some("127.0.0.1:2280")
        ));
        assert!(origin_allowed(
            Some("https://panel.example.com"),
            Some("panel.example.com")
        ));
        assert!(!origin_allowed(
            Some("https://evil.example.com"),
            Some("127.0.0.1:2280")
        ));
        assert!(!origin_allowed(Some("null"), Some("127.0.0.1:2280")));
    }
}
