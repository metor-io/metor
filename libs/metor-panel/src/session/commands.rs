use super::*;
use crate::Session;
use crate::inspector::{
    palette::{Category, InspectionItem, ItemRegistry},
    rows::{CommandRow, InspectorRow, TextRow},
};
use gpui::{AppContext as _, Entity, Global, PromptLevel, SharedString, Window, actions};
use std::{
    sync::atomic::{AtomicU64, Ordering},
    thread::JoinHandle,
};

actions!(
    metor_session,
    [SaveSnapshot, SaveSnapshotAs, OpenRecording, QuitPanel]
);
pub(crate) type OpenHandler = std::rc::Rc<dyn Fn(PathBuf) -> io::Result<()>>;
struct Export {
    cancel: Arc<AtomicBool>,
    progress: Arc<AtomicU64>,
    worker: JoinHandle<io::Result<Saved>>,
}
struct Saved {
    path: PathBuf,
    captured_at: i64,
    destination: archive::Destination,
}

/// Where a session's database lives, and the snapshots saved from it.
pub(crate) struct SessionFiles {
    /// `None` when the embedding application owns the database.
    pub(super) storage: Option<SessionStorage>,
    selecting: bool,
    export: Option<Export>,
    saved: Option<Saved>,
    message: SharedString,
    pub(super) usage: super::usage::SharedUsage,
}

impl SessionFiles {
    pub(crate) fn new(cx: &mut App) -> Entity<Self> {
        cx.new(|_| Self {
            storage: None,
            selecting: false,
            export: None,
            saved: None,
            message: "No snapshot saved".into(),
            usage: Default::default(),
        })
    }
}

/// What every session's files share: how a recording opens, and where the
/// per-peer caches live (`None` when caching has no directory).
pub(super) struct Archives {
    open: OpenHandler,
    pub(super) peer_cache: Option<metor_db::peer_cache::PeerCache>,
}
impl Global for Archives {}

/// Hand `session` the storage it was opened on, and install the snapshot
/// commands.
pub(crate) fn init(
    session: &Session,
    storage: Option<SessionStorage>,
    open: Option<OpenHandler>,
    peer_cache: Option<metor_db::peer_cache::PeerCache>,
    cx: &mut App,
) {
    session.files().update(cx, |files, _| {
        if storage.as_ref().is_some_and(|s| s.source.is_some()) {
            files.message = "offline".into();
        }
        files.storage = storage;
    });
    if cx.has_global::<Archives>() {
        return;
    }
    cx.set_global(Archives {
        open: open.unwrap_or_else(|| {
            std::rc::Rc::new(|path| {
                std::process::Command::new(std::env::current_exe()?)
                    .arg("--open")
                    .arg(path)
                    .spawn()?;
                Ok(())
            })
        }),
        peer_cache,
    });
    ItemRegistry::register(
        cx,
        Category::Command,
        Arc::new(|cx| {
            let Some(session) = crate::inspector::palette::palette_session(cx) else {
                return Vec::new();
            };
            let (save, save_as) = (session.clone(), session.clone());
            vec![
                InspectionItem::SubMenu {
                    label: "Session database".into(),
                    summary: storage_summary(&session, cx),
                    build: Arc::new({
                        let session = session.clone();
                        move |cx| rows(&session, cx)
                    }),
                },
                InspectionItem::SubMenu {
                    label: "Storage".into(),
                    summary: super::usage::summary(&session, cx),
                    build: Arc::new({
                        let session = session.clone();
                        move |cx| super::usage::rows(&session, cx)
                    }),
                },
                InspectionItem::Command {
                    label: "Save snapshot…".into(),
                    callback: Arc::new(move |window, cx| choose_save(&save, false, window, cx)),
                },
                InspectionItem::Command {
                    label: "Save snapshot as…".into(),
                    callback: Arc::new(move |window, cx| choose_save(&save_as, true, window, cx)),
                },
                InspectionItem::Command {
                    label: "Open recording…".into(),
                    callback: Arc::new(open_recording),
                },
            ]
        }),
    );
}
/// The peer `session`'s DB caches, when it is a peer cache: the only peer it
/// may mirror.
pub(crate) fn cached_peer(session: &Session, cx: &App) -> Option<super::CachedPeer> {
    match &session.files().read(cx).storage.as_ref()?.directory {
        StorageDirectory::Cached(_, peer) => Some(*peer),
        _ => None,
    }
}
pub(crate) fn take(session: &Session, cx: &mut App) -> Option<SessionStorage> {
    session.files().update(cx, |files, _| files.storage.take())
}
fn storage_summary(session: &Session, cx: &App) -> SharedString {
    match session.files().read(cx).storage.as_ref() {
        Some(storage) if storage.source.is_some() => {
            format!("Offline: {}", storage.source.as_ref().unwrap().display()).into()
        }
        Some(SessionStorage {
            directory: StorageDirectory::Recording { path, .. },
            ..
        }) => format!("Recording to {}", path.display()).into(),
        Some(SessionStorage {
            directory: StorageDirectory::Cached(cached, _),
            ..
        }) => format!("Peer cache {}", cached.path().display()).into(),
        Some(_) => "Temporary session".into(),
        None => "Caller-owned database".into(),
    }
}
pub(crate) fn status(session: &Session, cx: &App) -> SharedString {
    let files = session.files().read(cx);
    if let Some(export) = &files.export {
        format!(
            "Saving snapshot · {:.1} MiB",
            export.progress.load(Ordering::Relaxed) as f64 / 1048576.
        )
        .into()
    } else {
        files.message.clone()
    }
}
pub(crate) fn rows(session: &Session, cx: &App) -> Vec<Box<dyn InspectorRow>> {
    let mut rows: Vec<Box<dyn InspectorRow>> = vec![
        Box::new(TextRow::readonly(
            "Storage".into(),
            storage_summary(session, cx),
        )),
        Box::new(TextRow::readonly("Snapshot".into(), status(session, cx))),
    ];
    let gaps = session.db().snapshot_gaps().len();
    if gaps > 0 {
        rows.push(Box::new(TextRow::readonly(
            "Unavailable history".into(),
            format!("{gaps} remote ranges; snapshots include local data only").into(),
        )));
    }
    let (save, save_as) = (session.clone(), session.clone());
    rows.push(Box::new(CommandRow::new(
        "Save snapshot…",
        Arc::new(move |window, cx| choose_save(&save, false, window, cx)),
    )));
    rows.push(Box::new(CommandRow::new(
        "Save snapshot as…",
        Arc::new(move |window, cx| choose_save(&save_as, true, window, cx)),
    )));
    rows.push(Box::new(CommandRow::new(
        "Open recording…",
        Arc::new(open_recording),
    )));
    if session.files().read(cx).export.is_some() {
        let files = session.files().clone();
        rows.push(Box::new(CommandRow::new(
            "Cancel snapshot",
            Arc::new(move |_, cx| {
                if let Some(export) = &files.read(cx).export {
                    export.cancel.store(true, Ordering::Relaxed);
                }
            }),
        )));
    }
    rows
}
/// Save a snapshot of the session `window` shows.
pub(crate) fn save(window: &mut Window, cx: &mut App) {
    if let Some(session) = Session::of_window(window, cx) {
        choose_save(&session, false, window, cx);
    }
}
pub(crate) fn save_as(window: &mut Window, cx: &mut App) {
    if let Some(session) = Session::of_window(window, cx) {
        choose_save(&session, true, window, cx);
    }
}
fn choose_save(session: &Session, save_as: bool, window: &mut Window, cx: &mut App) {
    let files = session.files().clone();
    let state = files.read(cx);
    if state.selecting || state.export.is_some() {
        return;
    }
    let previous = (!save_as)
        .then(|| {
            state
                .saved
                .as_ref()
                .map(|s| (s.path.clone(), s.destination.clone()))
        })
        .flatten();
    let parent = state
        .saved
        .as_ref()
        .and_then(|s| s.path.parent())
        .map(Path::to_owned)
        .or_else(|| {
            cx.try_global::<crate::config::PanelConfig>()
                .and_then(|s| s.recording_parent.as_ref())
                .map(PathBuf::from)
        })
        .or_else(dirs::home_dir)
        .unwrap_or_else(metor_db::fs::temp_dir);
    files.update(cx, |files, _| files.selecting = true);
    let receiver = previous
        .is_none()
        .then(|| cx.prompt_for_new_path(&parent, Some("snapshot.metor")));
    let handle = window.window_handle();
    let session = session.clone();
    let stop_selecting = move |cx: &mut App| files.update(cx, |files, _| files.selecting = false);
    cx.spawn(async move |cx| {
        let path = if let Some(receiver) = receiver {
            match receiver.await {
                Ok(Ok(Some(path))) => Some(path),
                Ok(Err(error)) => {
                    cx.update(|cx| {
                        session
                            .files()
                            .update(cx, |files, _| files.message = error.to_string().into())
                    });
                    None
                }
                _ => None,
            }
        } else {
            previous.as_ref().map(|s| s.0.clone())
        };
        let Some(path) = path else {
            cx.update(stop_selecting);
            return;
        };
        let prepared = cx.update(|cx| prepare_destination(&session, path, cx));
        let (path, expected, gaps) = match prepared {
            Ok(value) => value,
            Err(error) => {
                cx.update(|cx| {
                    stop_selecting(cx);
                    show_error(Some(&session), &handle, &error.to_string(), cx);
                });
                return;
            }
        };
        let replace = !matches!(expected, archive::Destination::Missing)
            && previous.as_ref().is_none_or(|(_, old)| old != &expected);
        if replace || gaps > 0 {
            let detail = format!(
                "{}{}Snapshots capture each stream independently. Data still queued for persistence is included in a later snapshot.",
                if replace {
                    "This replaces the existing file. "
                } else {
                    ""
                },
                if gaps > 0 {
                    format!("{gaps} remote history ranges are unavailable and will be omitted. ")
                } else {
                    String::new()
                }
            );
            let prompt = handle.update(cx, |_, window, cx| {
                window.prompt(
                    PromptLevel::Warning,
                    "Save snapshot?",
                    Some(&detail),
                    &["Save", "Cancel"],
                    cx,
                )
            });
            if match prompt {
                Ok(prompt) => prompt.await.ok() != Some(0),
                Err(_) => true,
            } {
                cx.update(stop_selecting);
                return;
            }
        }
        if handle
            .update(cx, |_, window, cx| {
                begin_export(&session, path, expected, window, cx)
            })
            .is_err()
        {
            cx.update(stop_selecting);
        }
    })
    .detach();
}
fn prepare_destination(
    session: &Session,
    path: PathBuf,
    cx: &App,
) -> io::Result<(PathBuf, archive::Destination, usize)> {
    let path = bundle_path(path)?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let path = parent.canonicalize()?.join(path.file_name().unwrap());
    let storage = session.files().read(cx).storage.as_ref();
    let storage_path = storage
        .map(|s| s.directory.path())
        .unwrap_or(&session.db().path)
        .canonicalize()?;
    if path.starts_with(storage_path) {
        return Err(io::Error::other(
            "Save the snapshot outside the session database",
        ));
    }
    if storage
        .and_then(|s| s.source.as_ref())
        .is_some_and(|source| source == &path)
    {
        return Err(io::Error::other(
            "Choose a new filename to preserve the opened recording",
        ));
    }
    let expected = archive::Destination::inspect(&path)?;
    Ok((path, expected, session.db().snapshot_gaps().len()))
}
#[cfg(target_family = "wasm")]
fn begin_export(
    session: &Session,
    _path: PathBuf,
    _expected: archive::Destination,
    _window: &mut Window,
    cx: &mut App,
) {
    session.files().update(cx, |files, cx| {
        files.selecting = false;
        files.message = "Saving snapshots to disk is not supported in the browser".into();
        cx.notify();
    });
}

#[cfg(not(target_family = "wasm"))]
fn begin_export(
    session: &Session,
    path: PathBuf,
    expected: archive::Destination,
    window: &mut Window,
    cx: &mut App,
) {
    let workspace = crate::workspace::serialize_workspace(
        session,
        crate::workspace::window_in_hand(window, cx).as_ref(),
        cx,
    );
    let db = session.db().clone();
    let cancel = Arc::new(AtomicBool::new(false));
    let worker_cancel = cancel.clone();
    let progress = Arc::new(AtomicU64::new(0));
    let worker_progress = progress.clone();
    let worker = std::thread::spawn(move || {
        let snapshot = db.snapshot().map_err(io::Error::other)?;
        archive::save(
            &snapshot,
            workspace.as_deref(),
            &path,
            &expected,
            &worker_cancel,
            &worker_progress,
        )?;
        let destination = archive::Destination::inspect(&path)?;
        Ok(Saved {
            path,
            captured_at: snapshot.captured_at.0,
            destination,
        })
    });
    session.files().update(cx, |files, _| {
        files.selecting = false;
        files.export = Some(Export {
            cancel,
            progress,
            worker,
        });
    });
    let session = session.clone();
    cx.spawn(async move |cx| {
        loop {
            futures_lite::future::yield_now().await;
            cx.background_executor()
                .timer(std::time::Duration::from_millis(100))
                .await;
            let keep_polling = cx.update(|cx| {
                let Some(export) = &session.files().read(cx).export else {
                    return false;
                };
                if export.worker.is_finished() {
                    finish_export(&session, cx);
                    return false;
                }
                cx.refresh_windows();
                true
            });
            if !keep_polling {
                break;
            }
        }
    })
    .detach();
    cx.refresh_windows();
}
/// Quit observers run synchronously: wait for the exporter before any source
/// directory is removed, regardless of GPUI's async quit timeout.
pub(crate) fn finish_export(session: &Session, cx: &mut App) {
    session.files().update(cx, |files, _| {
        let Some(export) = files.export.take() else {
            return;
        };
        match export
            .worker
            .join()
            .map_err(|_| io::Error::other("Snapshot worker panicked"))
            .and_then(|r| r)
        {
            Ok(saved) => {
                let when = jiff::Timestamp::from_microsecond(saved.captured_at)
                    .map(|t| t.to_string())
                    .unwrap_or_else(|_| saved.captured_at.to_string());
                files.message =
                    format!("Snapshot saved at {when} · {}", saved.path.display()).into();
                files.saved = Some(saved);
            }
            Err(error) => {
                tracing::error!(%error, "snapshot save failed");
                files.message = format!("Snapshot: {error}").into();
            }
        }
    });
    cx.refresh_windows();
}
/// Quit, unless a snapshot is still being saved: then ask whether to wait
/// for it, cancel it, or keep working.
pub(crate) fn request_quit(window: &mut Window, cx: &mut App) {
    let exporting: Vec<Session> = Session::all(cx)
        .into_iter()
        .filter(|session| session.files().read(cx).export.is_some())
        .collect();
    if exporting.is_empty() {
        cx.quit();
        return;
    }
    let prompt = window.prompt(
        PromptLevel::Info,
        "A snapshot is being saved",
        Some("Wait for the save to finish, or cancel it before quitting."),
        &["Wait and quit", "Cancel save and quit", "Keep working"],
        cx,
    );
    cx.spawn(async move |cx| {
        let Ok(answer) = prompt.await else {
            return;
        };
        cx.update(|cx| {
            if answer == 2 {
                return;
            }
            if answer == 1 {
                for session in &exporting {
                    if let Some(export) = &session.files().read(cx).export {
                        export.cancel.store(true, Ordering::Relaxed);
                    }
                }
            }
            cx.quit();
        });
    })
    .detach();
}
pub(crate) fn open_recording(window: &mut Window, cx: &mut App) {
    let receiver = cx.prompt_for_paths(open_recording_prompt());
    let handle = window.window_handle();
    cx.spawn(async move |cx| {
        let Ok(Ok(Some(paths))) = receiver.await else {
            return;
        };
        let Some(path) = paths.into_iter().next() else {
            return;
        };
        cx.update(|cx| {
            let Some(open) = cx.try_global::<Archives>().map(|a| a.open.clone()) else {
                return;
            };
            if let Err(error) = open(path) {
                show_error(None, &handle, &error.to_string(), cx);
            }
        });
    })
    .detach();
}
/// Report `detail` in a dialog over `window`, and on `session`'s snapshot
/// line when it was that session's save that failed.
fn show_error(
    session: Option<&Session>,
    window: &gpui::AnyWindowHandle,
    detail: &str,
    cx: &mut App,
) {
    if let Some(session) = session {
        session
            .files()
            .update(cx, |files, _| files.message = detail.to_owned().into());
    }
    let _ = window.update(cx, |_, window, cx| {
        drop(window.prompt(
            PromptLevel::Critical,
            "Could not save or open recording",
            Some(detail),
            &["OK"],
            cx,
        ));
    });
    cx.refresh_windows();
}
/// Write each recording session's workspace into its directory, so a
/// recording reopens the way it was left.
pub(crate) fn save_workspace(extra: Option<&crate::workspace::WindowInHand>, cx: &mut App) {
    let recordings: Vec<(Session, PathBuf)> = Session::all(cx)
        .into_iter()
        .filter_map(|session| {
            let path = match &session.files().read(cx).storage.as_ref()?.directory {
                StorageDirectory::Recording { path, .. } => path.clone(),
                _ => return None,
            };
            Some((session, path))
        })
        .collect();
    for (session, path) in recordings {
        let Some(workspace) = crate::workspace::serialize_workspace(&session, extra, cx) else {
            continue;
        };
        let result = (|| -> io::Result<()> {
            use std::io::Write as _;
            let mut staging = tempfile::NamedTempFile::new_in(&path)?;
            staging.write_all(workspace.as_bytes())?;
            staging.as_file().sync_all()?;
            staging
                .persist(path.join("workspace.json"))
                .map_err(|e| e.error)?;
            sync_directory(&path)
        })();
        if let Err(error) = result {
            tracing::error!(%error, "could not save recording workspace");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::tests::populate;

    #[gpui::test]
    fn cancelling_save_keeps_the_live_session_and_no_destination(cx: &mut gpui::TestAppContext) {
        let (storage, db) = SessionStorage::create().unwrap();
        let session = cx.update(|cx| {
            ItemRegistry::init(cx);
            let session = Session::new(db.clone(), cx);
            session.install(cx);
            init(&session, Some(storage), None, None, cx);
            session
        });
        let visual = cx.add_empty_window();
        visual.update(save);
        assert!(visual.did_prompt_for_new_path());
        visual.simulate_new_path_selection(|_| None);
        visual.run_until_parked();
        cx.update(|cx| {
            let state = session.files().read(cx);
            assert!(!state.selecting);
            assert!(state.export.is_none());
            assert!(state.saved.is_none());
        });
        assert!(db.path.exists());
    }

    #[gpui::test]
    fn quit_joins_export_before_cleaning_source_and_save_reuses_its_destination(
        cx: &mut gpui::TestAppContext,
    ) {
        let target = tempfile::tempdir().unwrap();
        let destination = target.path().join("snapshot.metor");
        let (storage, db) = SessionStorage::create().unwrap();
        populate(&db);
        db.flush().unwrap();
        let session = cx.update(|cx| {
            ItemRegistry::init(cx);
            let session = Session::new(db.clone(), cx);
            session.install(cx);
            init(&session, Some(storage), None, None, cx);
            crate::app::register_shutdown(Default::default(), cx);
            session
        });
        let visual = cx.add_empty_window();
        visual.update(save);
        visual.simulate_new_path_selection(|_| Some(destination.clone()));
        visual.run_until_parked();
        visual.update(|_, cx| finish_export(&session, cx));
        visual.update(|_, cx| {
            assert_eq!(
                session.files().read(cx).saved.as_ref().unwrap().path,
                destination.canonicalize().unwrap()
            );
        });
        visual.update(save);
        visual.run_until_parked();
        visual.update(|_, cx| {
            assert!(session.files().read(cx).export.is_some());
        });
        cx.update(|cx| cx.shutdown());
        assert!(!db.path.exists());
        let (copy, copy_db, _) =
            SessionStorage::import(destination, &AtomicBool::new(false)).unwrap();
        assert_eq!(
            copy_db.with_state(|s| s
                .get_component(metor_proto::types::ComponentId(42))
                .unwrap()
                .time_series
                .latest()
                .unwrap()
                .timestamp()
                .0),
            123
        );
        copy.finish(&copy_db, Ok(())).unwrap();
    }

    #[test]
    fn imported_runtime_stops_before_an_abandoned_working_copy_is_removed() {
        let root = tempfile::tempdir().unwrap();
        let db = Arc::new(DB::create(root.path().join("db")).unwrap());
        populate(&db);
        db.flush().unwrap();
        let (copy, copy_db, _) =
            SessionStorage::import(db.path.clone(), &AtomicBool::new(false)).unwrap();
        let path = copy.directory.path().to_owned();
        drop(copy);
        drop(copy_db);
        assert!(!path.exists());
        assert!(db.path.exists());
    }
}
