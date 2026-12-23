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
//!   copy, whenever history in memory passes a byte budget. It takes
//!   the least recently read first and spares what was read just now, so
//!   what's on screen stays.
//! - **A hydrator** on the same store brings a purged span back when a
//!   view asks for it, like a peer's hydrator does for history the session
//!   never had.
//!
//! Each session keeps its store under `metor/sessions/<page>`, and holds a Web
//! Lock of the same name while it lives. A session starting up deletes every
//! store whose lock nobody holds: ones closed tabs or closed sessions left
//! behind, never one another live session is using.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use futures_lite::future;
use js_sys::{Function, Promise, Reflect};
use metor_db::remote::Hydrator;
use metor_db::store::{NodeStore, OpfsStore};
use metor_db::tiering::{self, TieringConfig, TieringScratch};
use metor_proto::types::Timestamp;
use stellarator::util::CancelToken;
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use wasm_bindgen_futures::JsFuture;

use crate::Session;
use crate::connections::TargetId;

/// Where every session's store lives in OPFS.
const SESSIONS: &str = "metor/sessions";
/// The prefix of the Web Lock a session holds on its store.
const LOCK_PREFIX: &str = "metor-session-store:";

/// History the session keeps in memory before offloading what's sealed,
/// unless the page sets another with [`set_budget`].
const DEFAULT_BUDGET: u64 = 768 * 1024 * 1024;
static BUDGET: AtomicU64 = AtomicU64::new(DEFAULT_BUDGET);

/// Set the byte budget for history held in memory, for sessions started
/// after this.
pub fn set_budget(bytes: u64) {
    BUDGET.store(bytes, Ordering::Relaxed);
}

/// Give `session` its store: claim a directory for it, clear the ones closed
/// tabs/sessions left, then run tiering and hydration until `session` drops.
pub(crate) fn spawn(session: &Session) {
    let weak = session.downgrade();
    let name = page_id();
    stellarator::spawn(async move {
        let lock = match hold_lock(&format!("{LOCK_PREFIX}{name}")).await {
            Ok(lock) => {
                if let Err(err) = clear_abandoned().await {
                    tracing::warn!(err = %describe(&err), "couldn't clear stores closed pages left");
                }
                Some(lock)
            }
            Err(err) => {
                tracing::warn!(err = %describe(&err), "can't lock the session store; skipping cleanup");
                None
            }
        };
        let Some(live) = weak.upgrade() else {
            return;
        };
        let store: Arc<dyn NodeStore> = Arc::new(OpfsStore::new(&format!("{SESSIONS}/{name}")));
        let hydrator = Hydrator::new();
        live.hydrators()
            .insert(TargetId("browser-storage".into()), hydrator.clone());

        let cancel = CancelToken::new();
        let hydrator_cancel = cancel.clone();
        let db = live.db().clone();
        let hydrator_store = store.clone();
        drop(live);

        drop(stellarator::spawn(async move {
            future::race(hydrator.run(db, hydrator_store), hydrator_cancel.wait()).await;
        }));

        let config = TieringConfig {
            max_db_bytes: Some(BUDGET.load(Ordering::Relaxed)),
            max_age: None,
            // Long enough that a span a view is about to read isn't
            // offloaded the moment it seals.
            min_resident: Duration::from_secs(10),
            check_interval: Duration::from_secs(2),
            idle_grace: Some(Duration::from_secs(10)),
        };
        let mut scratch = TieringScratch::default();
        while let Some(live) = weak.upgrade() {
            if let Err(err) = tiering::tier_once(
                live.db(),
                Some(store.as_ref()),
                &config,
                Timestamp::now(),
                &mut scratch,
            )
            .await
            {
                tracing::warn!(?err, "tiering pass failed");
            }
            drop(live);
            stellarator::sleep(config.check_interval).await;
        }
        cancel.cancel();
        drop(lock);
        let _ = OpfsStore::remove(&format!("{SESSIONS}/{name}")).await;
    });
}

/// A name for this session's store, unique among sessions that could run at once.
fn page_id() -> String {
    let now = web_time::SystemTime::now()
        .duration_since(web_time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or_default();
    format!(
        "{now:x}{:08x}",
        (js_sys::Math::random() * u32::MAX as f64) as u32
    )
}

fn locks() -> Result<JsValue, JsValue> {
    let navigator = Reflect::get(&js_sys::global(), &"navigator".into())?;
    let locks = Reflect::get(&navigator, &"locks".into())?;
    if locks.is_undefined() {
        return Err("this browser has no Web Locks".into());
    }
    Ok(locks)
}

/// Guard releasing a held Web Lock when dropped.
struct WebLock(Option<Function>);

impl Drop for WebLock {
    fn drop(&mut self) {
        if let Some(release) = self.0.take() {
            let _ = release.call0(&JsValue::UNDEFINED);
        }
    }
}

/// Acquire the Web Lock `name` and wait until it is granted (so subsequent
/// `locks.query()` sees it in `held`), returning a guard that releases it on
/// drop. Uses `Closure::once` + `Promise::new` so it works under strict CSP
/// without `'unsafe-eval'`.
async fn hold_lock(name: &str) -> Result<WebLock, JsValue> {
    let locks = locks()?;
    let request: Function = Reflect::get(&locks, &"request".into())?.dyn_into()?;
    let (tx, rx) = tokio::sync::oneshot::channel::<Function>();
    let mut tx = Some(tx);
    let callback = Closure::once(move || -> Promise {
        Promise::new(&mut |resolve, _reject| {
            if let Some(tx) = tx.take() {
                let _ = tx.send(resolve);
            }
        })
    });
    let _: Promise = request
        .call2(&locks, &name.into(), callback.as_ref())?
        .dyn_into()?;
    let release = rx
        .await
        .map_err(|_| JsValue::from_str("Web Lock request cancelled"))?;
    // The callback has run; `callback` can now drop cleanly.
    drop(callback);
    Ok(WebLock(Some(release)))
}

/// Delete the stores whose session no longer holds its lock.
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
    let existing = OpfsStore::list_dir(SESSIONS)
        .await
        .map_err(|err| JsValue::from_str(&err.to_string()))?;
    for name in existing {
        if !live.contains(&name)
            && let Err(err) = OpfsStore::remove(&format!("{SESSIONS}/{name}")).await
        {
            tracing::warn!(%name, %err, "couldn't delete an abandoned session store");
        }
    }
    Ok(())
}

fn describe(err: &JsValue) -> String {
    err.as_string()
        .or_else(|| {
            err.dyn_ref::<js_sys::Error>()
                .map(|e| String::from(e.message()))
        })
        .unwrap_or_else(|| format!("{err:?}"))
}
