use std::net::SocketAddr;
use std::path::PathBuf;

use clap::Parser;
use metor_notebook::document::Document;
use metor_notebook::{file, view};
use metor_panel::PanelApp;

/// Notebooks over metor-db.
#[derive(Parser)]
#[command(version, about)]
struct Args {
    /// The metor-db server to query and show. Without one, the notebook has an empty database.
    #[arg(long, value_name = "ADDR")]
    connect: Option<SocketAddr>,
    /// The notebook to open. It is created if it isn't there.
    file: Option<PathBuf>,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()),
        )
        .init();
    let args = Args::parse();
    let mut saved = None;
    let mut document = Document::default();
    if let Some(path) = &args.file
        && path.exists()
    {
        let text = std::fs::read_to_string(path)?;
        document = file::read(&text).map_err(|err| format!("{}: {err}", path.display()))?;
        saved = Some(text);
    }
    // The copy the panel's views draw from is temporary: the notebook's file is what lasts.
    let app = PanelApp::temporary()?;
    let app = match args.connect {
        Some(addr) => app.remote(addr),
        None => app,
    };
    app.run_with(move |session, cx| {
        let file = view::File {
            path: args.file,
            saved,
        };
        view::open(session, args.connect, document, file, cx);
    });
    Ok(())
}
