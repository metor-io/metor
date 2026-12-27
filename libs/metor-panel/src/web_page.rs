//! What the browser page tells an app on it.
//!
//! A page can't open TCP, so every connection goes through a WebSocket tunnel
//! (`apps/panel-tunnel`, which also serves the page): the page's `?tunnel=` query parameter
//! names it, defaulting to `/tunnel` on the page's own origin.

/// Reports panics and logs to the browser console, and sends connections through the tunnel.
/// Logs are filtered by the page's `?log=`, or by `default_filter`.
pub fn init(default_filter: &str) {
    console_error_panic_hook::set_once();
    init_tracing(default_filter);
    stellarator::net::set_tunnel(tunnel_url());
}

/// The parameter `name` of the page's address.
pub fn query_param(name: &str) -> Option<String> {
    let search = web_sys::window()?.location().search().ok()?;
    web_sys::UrlSearchParams::new_with_str(&search)
        .ok()?
        .get(name)
}

fn init_tracing(default_filter: &str) {
    use tracing_subscriber::prelude::*;
    let filter = query_param("log").unwrap_or_else(|| default_filter.into());
    let fmt = tracing_subscriber::fmt::layer()
        .with_ansi(false)
        .without_time()
        .with_target(false)
        .with_writer(tracing_web::MakeWebConsoleWriter::new());
    let _ = tracing_subscriber::registry()
        .with(tracing_subscriber::EnvFilter::builder().parse_lossy(filter))
        .with(fmt)
        .try_init();
}

fn tunnel_url() -> String {
    query_param("tunnel").unwrap_or_else(|| {
        let location = web_sys::window().expect("a window").location();
        let host = location.host().unwrap_or_else(|_| "localhost:2280".into());
        let scheme = match location.protocol().as_deref() {
            Ok("https:") => "wss",
            _ => "ws",
        };
        format!("{scheme}://{host}/tunnel")
    })
}
