//! Where a browser session keeps the history it can't hold in memory.
//!
//! Natively the session DB is mmapped files, and the kernel keeps what's
//! read in memory and the rest on disk. The browser has no such paging: the
//! whole DB is wasm heap, which a busy peer fills to wasm32's 4 GB and the
//! page dies. So here the session does its paging itself, with machinery the
//! DB already has:
//!
//! - **Tiering** offloads sealed spans to an [`OpfsStore`] (the origin's
//!   private file system) and purges them once the store holds a verified
//!   copy, whenever resident sealed history passes a byte budget. It takes
//!   the least recently read first and spares what was read just now, so
//!   what's on screen stays.
//! - **A hydrator** on the same store brings a purged span back when a
//!   view asks for it, like a peer's hydrator does for history the session
//!   never had.
//!
//! Each page keeps its store under `metor/sessions/<page>`, and holds a Web
//! Lock of the same name while it lives. A page starting up deletes every
//! store whose lock nobody holds: ones closed pages left behind, but never
//! one another open tab is using.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use js_sys::{Function, Promise, Reflect};
use metor_db::remote::Hydrator;
use metor_db::store::{NodeStore, OpfsStore};
use metor_db::tiering::{self, TieringConfig};
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;

use crate::Session;
use crate::connections::TargetId;

/// Where every page's store lives in OPFS.
const SESSIONS: &str = "metor/sessions";
/// The prefix of the Web Lock a page holds on its store.
const LOCK_PREFIX: &str = "metor-session-store:";

/// Resident sealed history the session keeps before offloading, unless the
/// page sets another with [`set_budget`].
const DEFAULT_BUDGET: u64 = 768 * 1024 * 1024;
static BUDGET: AtomicU64 = AtomicU64::new(DEFAULT_BUDGET);

/// Set the byte budget for resident sealed history, for sessions started
/// after this.
pub fn set_budget(bytes: u64) {
    BUDGET.store(bytes, Ordering::Relaxed);
}

/// Give `session` its store: claim a directory for this page, clear the ones
/// closed pages left, then start tiering into it and hydrating from it.
pub(crate) fn spawn(session: &Session) {
    let db = session.db().clone();
    let hydrators = session.hydrators().clone();
    let page = page_id();
    stellarator::spawn(async move {
        let name = page;
        if let Err(err) = hold_lock(&format!("{LOCK_PREFIX}{name}")) {
            tracing::warn!(err = %describe(&err), "can't lock the session store; skipping cleanup");
        } else if let Err(err) = clear_abandoned().await {
            tracing::warn!(err = %describe(&err), "couldn't clear stores closed pages left");
        }
        let store: Arc<dyn NodeStore> = Arc::new(OpfsStore::new(&format!("{SESSIONS}/{name}")));
        let hydrator = Hydrator::new();
        stellarator::spawn(hydrator.clone().run(db.clone(), store.clone()));
        hydrators.insert(TargetId("browser-storage".into()), hydrator);
        tiering::spawn(
            db,
            Some(store),
            TieringConfig {
                max_db_bytes: Some(BUDGET.load(Ordering::Relaxed)),
                max_age: None,
                // Long enough that a span a view is about to read isn't
                // offloaded the moment it seals.
                min_resident: Duration::from_secs(10),
                check_interval: Duration::from_secs(2),
                idle_grace: Some(Duration::from_secs(10)),
            },
        );
    });
}

/// A name for this page's store, unique among pages that could run at once.
fn page_id() -> String {
    let now = web_time::SystemTime::now()
        .duration_since(web_time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or_default();
    format!("{now:x}{:08x}", (js_sys::Math::random() * u32::MAX as f64) as u32)
}

fn locks() -> Result<JsValue, JsValue> {
    let navigator = Reflect::get(&js_sys::global(), &"navigator".into())?;
    let locks = Reflect::get(&navigator, &"locks".into())?;
    if locks.is_undefined() {
        return Err("this browser has no Web Locks".into());
    }
    Ok(locks)
}

/// Hold the Web Lock `name` until the page goes away.
fn hold_lock(name: &str) -> Result<(), JsValue> {
    let locks = locks()?;
    let request: Function = Reflect::get(&locks, &"request".into())?.dyn_into()?;
    // The lock is held until the promise the callback returns settles,
    // and this one never does.
    let forever = Function::new_no_args("return new Promise(() => {})");
    // The request's own promise settles only with the lock, which never
    // ends; nothing waits on it.
    let _: Promise = request.call2(&locks, &name.into(), &forever)?.dyn_into()?;
    Ok(())
}

/// Delete the stores whose page no longer holds its lock.
async fn clear_abandoned() -> Result<(), JsValue> {
    let locks = locks()?;
    let query: Function = Reflect::get(&locks, &"query".into())?.dyn_into()?;
    let snapshot = JsFuture::from(query.call0(&locks)?.dyn_into::<Promise>()?).await?;
    let held: js_sys::Array = Reflect::get(&snapshot, &"held".into())?.dyn_into()?;
    let live: Vec<String> = held
        .iter()
        .filter_map(|lock| Reflect::get(&lock, &"name".into()).ok()?.as_string())
        .filter_map(|name| name.strip_prefix(LOCK_PREFIX).map(str::to_owned))
        .collect();
    for name in store_names().await? {
        if !live.contains(&name)
            && let Err(err) = OpfsStore::remove(&format!("{SESSIONS}/{name}")).await
        {
            tracing::warn!(%name, %err, "couldn't delete an abandoned session store");
        }
    }
    Ok(())
}

/// The names of the stores under [`SESSIONS`].
async fn store_names() -> Result<Vec<String>, JsValue> {
    let navigator = Reflect::get(&js_sys::global(), &"navigator".into())?;
    let storage = Reflect::get(&navigator, &"storage".into())?;
    let get_directory: Function = Reflect::get(&storage, &"getDirectory".into())?.dyn_into()?;
    let mut dir = JsFuture::from(get_directory.call0(&storage)?.dyn_into::<Promise>()?).await?;
    for part in SESSIONS.split('/') {
        let get: Function = Reflect::get(&dir, &"getDirectoryHandle".into())?.dyn_into()?;
        dir = match JsFuture::from(get.call1(&dir, &part.into())?.dyn_into::<Promise>()?).await {
            Ok(dir) => dir,
            // Nothing stored yet.
            Err(_) => return Ok(Vec::new()),
        };
    }
    let keys: Function = Reflect::get(&dir, &"keys".into())?.dyn_into()?;
    let iter = keys.call0(&dir)?;
    let next: Function = Reflect::get(&iter, &"next".into())?.dyn_into()?;
    let mut names = Vec::new();
    loop {
        let step = JsFuture::from(next.call0(&iter)?.dyn_into::<Promise>()?).await?;
        if Reflect::get(&step, &"done".into())?.is_truthy() {
            return Ok(names);
        }
        if let Some(name) = Reflect::get(&step, &"value".into())?.as_string() {
            names.push(name);
        }
    }
}

fn describe(err: &JsValue) -> String {
    err.as_string()
        .or_else(|| {
            err.dyn_ref::<js_sys::Error>()
                .map(|e| String::from(e.message()))
        })
        .unwrap_or_else(|| format!("{err:?}"))
}
