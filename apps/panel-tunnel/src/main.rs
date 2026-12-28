//! Serves the browser build of metor-panel and tunnels its TCP connections.
//!
//! A page can't open sockets, so the panel's `TcpStream::connect(addr)`
//! opens a WebSocket to `/tunnel?target=addr` here instead; this dials
//! `addr` and relays bytes both ways, one binary message per read. Anything
//! else is a file from `--serve`, so the page and its tunnel share an origin
//! and the page needs no configuration.
//!
//! The tunnel dials on behalf of whoever can reach it, so by default it only
//! dials loopback addresses; `--allow` widens that. `--map` dials another address
//! in place of one the page asks for, such as a service name behind a fixed
//! loopback address.

use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::{
    Router,
    extract::{
        Query, RawQuery, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Redirect, Response},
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
    /// Dial `TO` (host:port) when the page asks for exactly `FROM` (ip:port),
    /// which needs no `--allow`. Repeatable.
    #[arg(long = "map", value_name = "FROM=TO")]
    map: Vec<String>,
    /// Redirect a request for `/` with no query to `/?QUERY`, so the bare
    /// address opens a session, e.g. `connect=127.0.0.1:2250`.
    #[arg(long, value_name = "QUERY", requires = "serve")]
    open: Option<String>,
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

/// A target the page asks for, and the host:port dialed in its place.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Mapping {
    from: SocketAddr,
    to: String,
}

impl Mapping {
    fn parse(text: &str) -> Result<Self, String> {
        let bad = || format!("--map {text}: expected ip:port=host:port");
        let (from, to) = text.split_once('=').ok_or_else(bad)?;
        let from = from.parse().map_err(|_| bad())?;
        let (host, port) = to.rsplit_once(':').ok_or_else(bad)?;
        if host.is_empty() || port.parse::<u16>().is_err() {
            return Err(bad());
        }
        let to = to.to_string();
        Ok(Self { from, to })
    }
}

/// What the tunnel may dial.
#[derive(Debug, Default)]
struct Targets {
    allow: Vec<Allow>,
    map: Vec<Mapping>,
}

impl Targets {
    fn parse(allow: &[String], map: &[String]) -> Result<Self, String> {
        Ok(Self {
            allow: allow
                .iter()
                .map(|a| Allow::parse(a))
                .collect::<Result<_, _>>()?,
            map: map
                .iter()
                .map(|m| Mapping::parse(m))
                .collect::<Result<_, _>>()?,
        })
    }

    /// The address dialed in place of `target`, if it is mapped.
    fn mapped(&self, target: &str) -> Option<&str> {
        let target: SocketAddr = target.parse().ok()?;
        let mapping = self.map.iter().find(|m| m.from == target)?;
        Some(&mapping.to)
    }
}

#[derive(serde::Deserialize)]
struct TunnelQuery {
    target: String,
}

/// The files of `dir`. A `.br` or `.gz` beside a file is sent in its place
/// to a browser that accepts it.
fn files(dir: &Path) -> ServeDir {
    ServeDir::new(dir).precompressed_br().precompressed_gzip()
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
    State(targets): State<Arc<Targets>>,
) -> Response {
    let origin = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok());
    let host = headers.get(header::HOST).and_then(|v| v.to_str().ok());
    if !origin_allowed(origin, host) {
        tracing::warn!(?origin, ?host, "refused: cross-origin WebSocket upgrade");
        return (StatusCode::FORBIDDEN, "cross-origin tunnel request refused").into_response();
    }
    let mapped = targets.mapped(&query.target);
    let dial = mapped.unwrap_or(&query.target);
    let addrs = match tokio::net::lookup_host(dial).await {
        Ok(addrs) => addrs.collect::<Vec<_>>(),
        Err(err) => {
            return (StatusCode::BAD_REQUEST, format!("{dial}: {err}")).into_response();
        }
    };
    let permitted_addrs: Vec<SocketAddr> = addrs
        .into_iter()
        .filter(|addr| mapped.is_some() || permitted(&targets.allow, *addr))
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

/// Serves `/`: a redirect to `/?{open}`, or the page once there is a query.
async fn landing(
    State((dir, open)): State<(PathBuf, String)>,
    RawQuery(query): RawQuery,
) -> Response {
    if query.is_none_or(|q| q.is_empty()) {
        return Redirect::temporary(&format!("/?{open}")).into_response();
    }
    match tokio::fs::read_to_string(dir.join("index.html")).await {
        Ok(page) => Html(page).into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Completes on SIGINT or SIGTERM. A container's first process ignores both
/// unless it handles them.
async fn terminated() {
    use tokio::signal::unix::{SignalKind, signal};
    let wait = async |kind| match signal(kind) {
        Ok(mut signal) => drop(signal.recv().await),
        Err(_) => std::future::pending().await,
    };
    tokio::select! {
        () = wait(SignalKind::interrupt()) => {}
        () = wait(SignalKind::terminate()) => {}
    }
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
    let targets = match Targets::parse(&args.allow, &args.map) {
        Ok(targets) => Arc::new(targets),
        Err(err) => {
            eprintln!("{err}");
            std::process::exit(2);
        }
    };
    let mut app = Router::new()
        .route("/tunnel", get(tunnel))
        .with_state(targets);
    if let Some(dir) = &args.serve {
        if let Some(open) = &args.open {
            let state = (dir.clone(), open.clone());
            app = app.route("/", get(landing).with_state(state));
        }
        // `js-profiling` lets the page sample itself (wasm frames included)
        // with the JS Self-Profiling API, to see what blocks a slow load.
        app = app.fallback_service(files(dir)).layer(
            tower_http::set_header::SetResponseHeaderLayer::overriding(
                axum::http::header::HeaderName::from_static("document-policy"),
                axum::http::HeaderValue::from_static("js-profiling"),
            ),
        );
        // Browsers ask whether each file is still the same. Otherwise one may keep the script of an
        // earlier build, which calls the wrong functions of a new module.
        app = app.layer(tower_http::set_header::SetResponseHeaderLayer::overriding(
            axum::http::header::CACHE_CONTROL,
            axum::http::HeaderValue::from_static("no-cache"),
        ));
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
    let served = tokio::select! {
        served = async { axum::serve(listener, app).await } => served,
        () = terminated() => Ok(()),
    };
    if let Err(err) = served {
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
    fn only_the_exact_mapped_target_is_replaced() {
        let map = ["127.0.0.1:2250=k8s-telemetry:2250".to_string()];
        let targets = Targets::parse(&[], &map).unwrap();
        assert_eq!(targets.mapped("127.0.0.1:2250"), Some("k8s-telemetry:2250"));
        assert_eq!(targets.mapped("127.0.0.1:2251"), None);
        assert_eq!(targets.mapped("k8s-telemetry:2250"), None);
        for bad in [
            "127.0.0.1:2250",
            "db:1=db:2",
            "127.0.0.1:1=db",
            "127.0.0.1:1=:2",
        ] {
            assert!(Mapping::parse(bad).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn the_bare_page_redirects_to_its_query() {
        let dir = std::env::temp_dir().join(format!("panel-tunnel-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("index.html"), "page").unwrap();
        let get = |query: Option<&str>| {
            landing(
                State((dir.clone(), "connect=127.0.0.1:1".into())),
                RawQuery(query.map(String::from)),
            )
        };
        let bare = get(None).await;
        assert_eq!(bare.status(), StatusCode::TEMPORARY_REDIRECT);
        assert_eq!(bare.headers()[header::LOCATION], "/?connect=127.0.0.1:1");
        assert_eq!(get(Some("log=info")).await.status(), StatusCode::OK);
        std::fs::remove_dir_all(&dir).unwrap();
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
