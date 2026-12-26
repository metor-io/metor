//! The browser entry point.
//!
//! The page loads the wasm module and this starts the panel on its canvas,
//! at the startup screen. A page can't open TCP, so every connection goes
//! through a WebSocket tunnel (`apps/panel-tunnel`, which also serves the
//! page): the page's `?tunnel=` query parameter names it, defaulting to
//! `/tunnel` on the page's own origin.
//!
//! `?connect=ip:port` and `?preset=url` stand in for the native `--connect`
//! and `--preset`: they open a session on that peer, and restore the layout
//! served at that URL.

use wasm_bindgen::{JsCast, JsValue, prelude::wasm_bindgen};
use wasm_bindgen_futures::JsFuture;

#[wasm_bindgen(start)]
pub fn start() {
    console_error_panic_hook::set_once();
    init_tracing();
    stellarator::net::set_tunnel(tunnel_url());
    // `?memory_mb=`: resident history the session keeps before offloading.
    if let Some(mb) = query_param("memory_mb").and_then(|mb| mb.parse::<u64>().ok()) {
        metor_panel::web_storage::set_budget(mb * 1024 * 1024);
    }
    gpui_platform::web_init();
    let mut app = metor_panel::PanelApp::choose_session();
    if let Some(addr) = query_param("connect") {
        match addr.parse() {
            Ok(addr) => app = app.remote(addr),
            Err(err) => tracing::error!(%addr, %err, "?connect= takes an ip:port"),
        }
    }
    let Some(preset) = query_param("preset") else {
        app.run();
        return;
    };
    wasm_bindgen_futures::spawn_local(async move {
        let app = match fetch_text(&preset).await {
            Ok(json) => app.layout(json),
            Err(err) => {
                tracing::error!(%preset, ?err, "couldn't load the preset");
                app
            }
        };
        app.run();
    });
}

/// The body of a same-origin `url`: a layout can bind commands to buttons,
/// so a link mustn't be able to bring in one from elsewhere.
async fn fetch_text(url: &str) -> Result<String, JsValue> {
    let window = web_sys::window().expect("a window");
    let options = web_sys::RequestInit::new();
    options.set_mode(web_sys::RequestMode::SameOrigin);
    let response = JsFuture::from(window.fetch_with_str_and_init(url, &options)).await?;
    let response: web_sys::Response = response.dyn_into()?;
    if !response.ok() {
        return Err(format!("HTTP {}", response.status()).into());
    }
    let text = JsFuture::from(response.text()?).await?;
    text.as_string().ok_or_else(|| "not text".into())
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
        let host = location.host().unwrap_or_else(|_| "localhost:2280".into());
        let scheme = match location.protocol().as_deref() {
            Ok("https:") => "wss",
            _ => "ws",
        };
        format!("{scheme}://{host}/tunnel")
    })
}

fn query_param(name: &str) -> Option<String> {
    let search = web_sys::window()?.location().search().ok()?;
    web_sys::UrlSearchParams::new_with_str(&search)
        .ok()?
        .get(name)
}
