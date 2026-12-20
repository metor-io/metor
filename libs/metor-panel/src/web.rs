//! The browser entry point.
//!
//! The page loads the wasm module and this starts the panel on its canvas,
//! at the startup screen. A page can't open TCP, so every connection goes
//! through the WebSocket tunnel (`tools/panel-tunnel`): the page's
//! `?tunnel=` query parameter names it, defaulting to port 2250 on the host
//! that served the page.

use wasm_bindgen::prelude::wasm_bindgen;

/// Where the tunnel listens unless the page says otherwise.
const DEFAULT_TUNNEL_PORT: u16 = 2250;

#[wasm_bindgen(start)]
pub fn start() {
    console_error_panic_hook::set_once();
    init_tracing();
    stellarator::net::set_tunnel(tunnel_url());
    gpui_platform::web_init();
    metor_panel::PanelApp::choose_session().run();
}

/// Routes tracing to the browser console, at `warn` for the panel unless
/// the page's `?log=` names another filter.
fn init_tracing() {
    use tracing_subscriber::prelude::*;
    let filter = query_param("log").unwrap_or_else(|| "metor_panel=warn".into());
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
        let host = location.hostname().unwrap_or_else(|_| "localhost".into());
        let scheme = match location.protocol().as_deref() {
            Ok("https:") => "wss",
            _ => "ws",
        };
        format!("{scheme}://{host}:{DEFAULT_TUNNEL_PORT}/")
    })
}

fn query_param(name: &str) -> Option<String> {
    let search = web_sys::window()?.location().search().ok()?;
    web_sys::UrlSearchParams::new_with_str(&search)
        .ok()?
        .get(name)
}
