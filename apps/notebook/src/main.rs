// The browser build starts from `web::start` instead of `main`.
#![cfg_attr(target_family = "wasm", no_main)]

#[cfg(not(target_family = "wasm"))]
use std::{net::SocketAddr, path::PathBuf};

#[cfg(not(target_family = "wasm"))]
use metor_notebook::{store::Place, view};
#[cfg(not(target_family = "wasm"))]
use metor_panel::PanelApp;
#[cfg(not(target_family = "wasm"))]
use metor_proto_wkt::MsgSource;

/// Notebooks over metor-db.
#[cfg(not(target_family = "wasm"))]
#[derive(clap::Parser)]
#[command(version, about)]
struct Args {
    /// The metor-db server to query and show. Without one, the notebook has an empty database.
    #[arg(long, value_name = "ADDR")]
    connect: Option<SocketAddr>,
    /// The notebook of that server to open. It is created if it isn't there.
    #[arg(long, value_name = "NAME", requires = "connect")]
    notebook: Option<String>,
    /// The notebook file to open. It is created if it isn't there.
    #[arg(conflicts_with = "notebook")]
    file: Option<PathBuf>,
}

#[cfg(not(target_family = "wasm"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()),
        )
        .init();
    let args = <Args as clap::Parser>::parse();
    let place = match (args.file, args.connect, args.notebook) {
        (Some(path), ..) => Some(Place::File(path)),
        (None, Some(_), Some(name)) => Some(Place::Server(name)),
        _ => None,
    };
    // The copy the panel's views draw from is temporary: the notebook is what lasts.
    let app = PanelApp::temporary()?;
    let app = match args.connect {
        Some(addr) => app.remote(addr).msg_source(MsgSource::Storage),
        None => app,
    };
    app.run_with(move |session, cx| view::open(session, args.connect, place, cx));
    Ok(())
}

/// The browser entry point.
///
/// `?connect=ip:port` names the metor-db to use, and `?notebook=name` one of its notebooks.
#[cfg(target_family = "wasm")]
mod web {
    use metor_notebook::{store::Place, view};
    use metor_panel::{PanelApp, web_page};
    use metor_proto_wkt::MsgSource;
    use wasm_bindgen::prelude::wasm_bindgen;

    /// Where `metor-db run` listens.
    const DEFAULT_SERVER: &str = "127.0.0.1:2240";

    unsafe extern "C" {
        /// Made by the linker: runs the constructors that a native program runs before `main`.
        safe fn __wasm_call_ctors();
    }

    #[wasm_bindgen(start)]
    pub fn start() {
        // metor-lang's compiler registers its queries in constructors, and a page runs none.
        __wasm_call_ctors();
        web_page::init("metor_notebook=warn,metor_panel=warn");
        gpui_platform::web_init();
        let addr = web_page::query_param("connect").unwrap_or_else(|| DEFAULT_SERVER.into());
        let addr = match addr.parse() {
            Ok(addr) => addr,
            Err(err) => {
                tracing::error!(%addr, %err, "?connect= takes an ip:port");
                return;
            }
        };
        let place = web_page::query_param("notebook").map(|name| Place::Server(name));
        PanelApp::choose_session()
            .remote(addr)
            .msg_source(MsgSource::Storage)
            .run_with(move |session, cx| view::open(session, Some(addr), place, cx));
    }
}
