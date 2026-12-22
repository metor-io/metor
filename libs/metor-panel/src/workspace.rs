//! Free functions over the set of open panel windows.
//!
//! There is no window manager: the window list is derived from gpui's own
//! registry on demand ([`gpui::App::windows`]), so opening and closing
//! windows needs no bookkeeping that could go stale. [`open_panel_window`]
//! is the one constructor — boot, dock reopen, and tab tear-out all go
//! through it.

use gpui::{
    App, AppContext as _, Bounds, Entity, Pixels, Task, WeakEntity, Window, WindowHandle, WindowId,
    point, px, size,
};
#[cfg(not(target_family = "wasm"))]
use gpui::{TitlebarOptions, WindowBounds, WindowOptions};

use crate::app::AppRoot;
use crate::tiles::{LoadError, TileGroup, TileLayout};

/// Version of the multi-window layout document. Independent of the
/// per-window [`TileLayout`] version, which each window's tree still
/// carries and checks.
pub(crate) const WORKSPACE_LAYOUT_VERSION: u32 = 1;

/// The document written to per-target layout files: one session's tile tree
/// in each window it has tabs in, plus the window's screen bounds. Named presets and target-shipped presets
/// deliberately stay single-window [`TileLayout`] documents — a preset
/// describes an arrangement, not the user's monitor setup.
#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct WorkspaceLayout {
    pub version: u32,
    pub windows: Vec<WindowLayout>,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct WindowLayout {
    /// Screen-space `(x, y, width, height)` in gpui pixels; `None` centers.
    #[serde(default)]
    pub bounds: Option<(f32, f32, f32, f32)>,
    pub layout: TileLayout,
}

/// Every open panel window, ordered by window id so iteration (layout
/// serialization, "first window" fallbacks) is deterministic in a session.
pub(crate) fn panel_windows(cx: &App) -> Vec<WindowHandle<AppRoot>> {
    let mut windows: Vec<_> = cx
        .windows()
        .into_iter()
        .filter_map(|w| as_panel_window(w, cx))
        .collect();
    windows.sort_by_key(|w| w.window_id());
    windows
}

/// `window` as a panel window, if it is one. In the browser a panel window
/// is the startup window with its root swapped, and gpui keeps the handle
/// typed as it opened: there, a window is a panel window when it has
/// registered tiles.
pub(crate) fn as_panel_window(
    window: gpui::AnyWindowHandle,
    cx: &App,
) -> Option<WindowHandle<AppRoot>> {
    #[cfg(target_family = "wasm")]
    {
        let map = cx.try_global::<WindowTiles>()?;
        let id = window.window_id();
        map.0
            .iter()
            .any(|(wid, weak)| *wid == id && weak.upgrade().is_some())
            .then(|| WindowHandle::new(id))
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let _ = cx;
        window.downcast::<AppRoot>()
    }
}

/// Window-id-keyed tile trees, maintained by [`open_panel_window`].
///
/// This map exists because a window mid-dispatch has its gpui slot taken,
/// making its root view unreachable through `WindowHandle::read` — exactly
/// when the palette, opened from inside that window's dispatch, asks for
/// its tiles. Entities read fine regardless, so the tree is reachable by
/// window id when the root view is not. Weak entries die with their window
/// and are pruned on the next insert.
#[derive(Default)]
struct WindowTiles(Vec<(WindowId, WeakEntity<TileGroup>)>);

impl gpui::Global for WindowTiles {}

fn register_window_tiles(id: WindowId, tiles: &Entity<TileGroup>, cx: &mut App) {
    let map = cx.default_global::<WindowTiles>();
    map.0
        .retain(|(wid, weak)| *wid != id && weak.upgrade().is_some());
    map.0.push((id, tiles.downgrade()));
    cx.refresh_windows();
}

/// The tile tree of the active window, falling back to the lowest-id live
/// window. For a callback holding a `Window`, prefer [`tiles_for`] — it
/// names the window precisely instead of trusting focus.
pub(crate) fn active_tiles(cx: &App) -> Option<Entity<TileGroup>> {
    let map = cx.try_global::<WindowTiles>()?;
    let active = cx.active_window().map(|w| w.window_id());
    if let Some(tiles) = active
        .and_then(|id| map.0.iter().find(|(wid, _)| *wid == id))
        .and_then(|(_, weak)| weak.upgrade())
    {
        return Some(tiles);
    }
    map.0
        .iter()
        .filter_map(|(id, weak)| weak.upgrade().map(|tiles| (*id, tiles)))
        .min_by_key(|(id, _)| *id)
        .map(|(_, tiles)| tiles)
}

/// The tile tree owned by `window`'s root, when it is a panel window.
pub(crate) fn tiles_for(window: &Window, cx: &App) -> Option<Entity<TileGroup>> {
    // The root may already be leased by WindowHandle::update (e.g. Open
    // restoring a recording). Use its registered tile entity directly.
    let id = window.window_handle().window_id();
    cx.try_global::<WindowTiles>()?
        .0
        .iter()
        .find(|(window_id, _)| *window_id == id)?
        .1
        .upgrade()
}

/// Whether any panel window holds an item: the multi-window blank-slate
/// test consent checks use before replacing what's on screen.
pub(crate) fn any_window_has_items(cx: &App) -> bool {
    let Some(map) = cx.try_global::<WindowTiles>() else {
        return false;
    };
    map.0
        .iter()
        .filter_map(|(_, weak)| weak.upgrade())
        .any(|tiles| tiles.read(cx).has_items(cx))
}

/// Open one panel window. `bounds` places it in screen coordinates
/// (sanitized against the live displays); `tiles` seeds it with an existing
/// tree — a torn-out tab, a restored layout — instead of a fresh empty
/// pane. `show_picker_if_disconnected` greets a fresh session with the
/// connection picker, wanted at boot and dock reopen but not for a window
/// that exists only to hold content.
///
/// gpui opens windows asynchronously: the task ends once it is open, or with `None` if it
/// couldn't be, and dropping the task cancels it.
#[cfg_attr(target_family = "wasm", allow(unused_variables))]
pub(crate) fn open_panel_window(
    session: crate::Session,
    bounds: Option<Bounds<Pixels>>,
    tiles: Option<Entity<TileGroup>>,
    show_picker_if_disconnected: bool,
    cx: &mut App,
) -> Task<Option<WindowHandle<AppRoot>>> {
    #[cfg(target_family = "wasm")]
    return take_over_window(session, tiles, show_picker_if_disconnected, cx);
    #[cfg(not(target_family = "wasm"))]
    open_native_window(session, bounds, tiles, show_picker_if_disconnected, cx)
}

#[cfg(not(target_family = "wasm"))]
fn open_native_window(
    session: crate::Session,
    bounds: Option<Bounds<Pixels>>,
    tiles: Option<Entity<TileGroup>>,
    show_picker_if_disconnected: bool,
    cx: &mut App,
) -> Task<Option<WindowHandle<AppRoot>>> {
    let bounds = bounds
        .filter(|b| bounds_visible(b, &display_bounds(cx)))
        .unwrap_or_else(|| Bounds::centered(None, size(px(1024.), px(600.)), cx));
    // `METOR_FOREGROUND=1`: open maximized above other apps' windows and take
    // focus, so a run started from a terminal (a benchmark, a profile) draws
    // without anyone bringing it forward. macOS stops drawing covered windows.
    let foreground = std::env::var_os("METOR_FOREGROUND").is_some_and(|v| v != "0");
    let opened = cx.open_window(
        WindowOptions {
            window_bounds: Some(if foreground {
                WindowBounds::Maximized(bounds)
            } else {
                WindowBounds::Windowed(bounds)
            }),
            kind: if foreground {
                gpui::WindowKind::Floating
            } else {
                gpui::WindowKind::Normal
            },
            // `appears_transparent` hides the native titlebar on macOS
            // (leaving the traffic lights) and on Windows (leaving nothing —
            // the app draws its own controls).
            titlebar: Some(TitlebarOptions {
                appears_transparent: true,
                traffic_light_position: Some(point(px(12.0), px(8.0))),
                ..Default::default()
            }),
            // Linux-only: request client-side decorations; the window root
            // wraps itself in resize borders and a shadow via
            // `window_controls::client_side_decorations`.
            window_decorations: Some(gpui::WindowDecorations::Client),
            // macOS would otherwise drag the window from anywhere in the
            // titlebar strip, taking the pointer from the tabs that live
            // there. The window root moves the window itself instead.
            app_owns_titlebar_drag: true,
            // The side tabs show the desktop blurred through; everything
            // else paints opaque over it.
            window_background: if cfg!(target_os = "macos") {
                gpui::WindowBackgroundAppearance::Transparent
            } else {
                gpui::WindowBackgroundAppearance::Opaque
            },
            app_id: Some("metor-panel".into()),
            ..Default::default()
        },
        move |window, cx| {
            let root = cx.new(|cx| AppRoot::new(session, tiles, show_picker_if_disconnected, cx));
            install_panel_root(&root, window, cx);
            root
        },
    );
    cx.spawn(async move |cx| {
        let handle = opened
            .await
            .inspect_err(|err| tracing::error!(%err, "open panel window failed"))
            .ok()?;
        if foreground {
            cx.update(|cx| cx.activate(true));
        }
        Some(handle)
    })
}

/// The browser has one window for good: the startup screen's. A panel
/// window takes it over by swapping its root.
#[cfg(target_family = "wasm")]
fn take_over_window(
    session: crate::Session,
    tiles: Option<Entity<TileGroup>>,
    show_picker_if_disconnected: bool,
    cx: &mut App,
) -> Task<Option<WindowHandle<AppRoot>>> {
    let Some(window) = cx.windows().into_iter().next() else {
        tracing::error!("open panel window failed: the page has no window");
        return Task::ready(None);
    };
    // Callers are often inside that window's own update (the startup
    // screen starting a session), which leases it: swap once that ends.
    cx.spawn(async move |cx| {
        cx.update_window(window, |_, window, cx| {
            let root = window.replace_root(cx, |_, cx| {
                AppRoot::new(session, tiles, show_picker_if_disconnected, cx)
            });
            install_panel_root(&root, window, cx);
        })
        .inspect_err(|err| tracing::error!(%err, "open panel window failed"))
        .ok()
        .map(|()| WindowHandle::new(window.window_id()))
    })
}

/// Wire a freshly built panel root into its window: the should-close
/// snapshot, the macOS backdrop, and the window's tile registration.
fn install_panel_root(root: &Entity<AppRoot>, window: &mut Window, cx: &mut App) {
    // Snapshot the layout while the closing window still counts:
    // this is the only hook that runs before gpui drops it, and it
    // is what lets closing the last window behave like quitting.
    window.on_window_should_close(cx, |window, cx| {
        crate::connections::flush_layout_including(window, cx);
        crate::session::save_workspace(window_in_hand(window, cx).as_ref(), cx);
        true
    });
    #[cfg(target_os = "macos")]
    {
        if let Err(error) = crate::backdrop::install(window, &metor_gpui::theme(cx)) {
            tracing::warn!(%error, "could not install the tab sidebar's backdrop");
        }
        root.update(cx, |_, cx| {
            cx.observe_global_in::<metor_gpui::ActiveTheme>(window, |_, window, cx| {
                crate::backdrop::retheme(window, &metor_gpui::theme(cx))
            })
            .detach()
        });
    }
    cx.observe_release(root, |_, cx| cx.refresh_windows())
        .detach();
    let tiles = root.read(cx).tiles().clone();
    register_window_tiles(window.window_handle().window_id(), &tiles, cx);
}

/// A panel window a caller holds, which gpui can't reach through its
/// handle while it dispatches (closing, or running the caller's own
/// update): its tiles and where it sits.
pub(crate) struct WindowInHand {
    id: WindowId,
    bounds: Bounds<Pixels>,
    tiles: Entity<TileGroup>,
}

/// Take `window` in hand, when it is a panel window.
pub(crate) fn window_in_hand(window: &Window, cx: &App) -> Option<WindowInHand> {
    Some(WindowInHand {
        id: window.window_handle().window_id(),
        bounds: window.bounds(),
        tiles: tiles_for(window, cx)?,
    })
}

/// Serialize `session`'s part of every open panel window into a
/// [`WorkspaceLayout`] JSON document, or `None` when it has a tab in none —
/// the caller keeps its previous snapshot rather than persisting emptiness.
///
/// `extra` carries a window that can't be reached through its handle (see
/// [`WindowInHand`]).
pub(crate) fn serialize_workspace(
    session: &crate::Session,
    extra: Option<&WindowInHand>,
    cx: &mut App,
) -> Option<String> {
    let mut windows: Vec<(WindowId, Bounds<Pixels>, Entity<TileGroup>)> = panel_windows(cx)
        .into_iter()
        .filter_map(|handle| {
            let (bounds, tiles) = handle
                .update(cx, |root, window, _| {
                    (window.bounds(), root.tiles().clone())
                })
                .ok()?;
            Some((handle.window_id(), bounds, tiles))
        })
        .collect();
    if let Some(extra) = extra
        && !windows.iter().any(|(existing, ..)| *existing == extra.id)
    {
        windows.push((extra.id, extra.bounds, extra.tiles.clone()));
    }
    windows.sort_by_key(|(id, ..)| *id);
    let windows: Vec<WindowLayout> = windows
        .into_iter()
        .filter_map(|(_, bounds, tiles)| {
            Some(WindowLayout {
                bounds: Some(bounds_tuple(bounds)),
                layout: tiles.read(cx).serialize_session(session, cx)?,
            })
        })
        .collect();
    if windows.is_empty() {
        return None;
    }
    let workspace = WorkspaceLayout {
        version: WORKSPACE_LAYOUT_VERSION,
        windows,
    };
    Some(serde_json::to_string(&workspace).expect("workspace layout always serializes"))
}

/// Parse a layout file: the multi-window document, or — for files written
/// before multi-window — a bare single-tree [`TileLayout`], wrapped as one
/// centered window. Per-window tree versions are checked on restore.
pub(crate) fn parse_workspace(json: &str) -> Result<WorkspaceLayout, LoadError> {
    if let Ok(workspace) = serde_json::from_str::<WorkspaceLayout>(json) {
        if workspace.version != WORKSPACE_LAYOUT_VERSION {
            return Err(LoadError::UnsupportedVersion(workspace.version));
        }
        return Ok(workspace);
    }
    let layout: TileLayout = serde_json::from_str(json)?;
    Ok(WorkspaceLayout {
        version: WORKSPACE_LAYOUT_VERSION,
        windows: vec![WindowLayout {
            bounds: None,
            layout,
        }],
    })
}

/// Restore `session`'s workspace document by position: the first saved
/// window's tree replaces the session's tabs in the first open panel
/// window, the second in the second, and every saved window past the open
/// ones opens at its saved bounds. Other sessions' tabs stay where they are.
/// `first`, when given, takes the first saved window in place of the
/// first open one. Returns whether the first tree loaded.
pub(crate) fn restore_workspace(
    json: &str,
    session: crate::Session,
    first: Option<&Entity<TileGroup>>,
    cx: &mut App,
) -> bool {
    let workspace = match parse_workspace(json) {
        Ok(workspace) => workspace,
        Err(err) => {
            tracing::error!(%err, "failed to load workspace layout");
            return false;
        }
    };
    // Through the window-id map, not window handles: a caller restoring
    // from inside a window's dispatch has that window's root leased.
    let mut open: Vec<(WindowId, Entity<TileGroup>)> = cx
        .try_global::<WindowTiles>()
        .map(|map| {
            map.0
                .iter()
                .filter_map(|(id, weak)| Some((*id, weak.upgrade()?)))
                .collect()
        })
        .unwrap_or_default();
    open.sort_by_key(|(id, _)| *id);
    if let Some(first) = first
        && let Some(at) = open.iter().position(|(_, tiles)| tiles == first)
    {
        let first = open.remove(at);
        open.insert(0, first);
    }
    let mut loaded = false;
    for (n, saved) in workspace.windows.into_iter().enumerate() {
        if let Some((_, tiles)) = open.get(n) {
            let restored = tiles.update(cx, |tiles, cx| {
                tiles
                    .restore_session(&session, saved.layout, cx)
                    .inspect_err(|err| tracing::error!(%err, "failed to load layout"))
                    .is_ok()
            });
            loaded |= n == 0 && restored;
            continue;
        }
        let session = session.clone();
        // Deferred: the caller may be mid-dispatch inside a window.
        cx.defer(move |cx| {
            if saved.layout.version != crate::tiles::SUPPORTED_LAYOUT_VERSION {
                tracing::error!(
                    version = saved.layout.version,
                    "skipping saved window with unsupported layout version"
                );
                return;
            }
            let registry = cx.global::<crate::tiles::ItemRegistry>().clone();
            let tiles =
                cx.new(|cx| TileGroup::deserialize(saved.layout, &registry, session.clone(), cx));
            let bounds = saved.bounds.map(|(x, y, w, h)| Bounds {
                origin: point(px(x), px(y)),
                size: size(px(w), px(h)),
            });
            open_panel_window(session, bounds, Some(tiles), false, cx).detach();
        });
    }
    loaded
}

fn bounds_tuple(bounds: Bounds<Pixels>) -> (f32, f32, f32, f32) {
    (
        bounds.origin.x.into(),
        bounds.origin.y.into(),
        bounds.size.width.into(),
        bounds.size.height.into(),
    )
}

#[cfg_attr(target_family = "wasm", allow(dead_code))]
fn display_bounds(cx: &App) -> Vec<Bounds<Pixels>> {
    cx.displays().iter().map(|d| d.bounds()).collect()
}

/// Whether any display shows at least part of `bounds` — the test that
/// keeps a window saved on a since-unplugged monitor from restoring
/// off-screen.
#[cfg_attr(target_family = "wasm", allow(dead_code))]
fn bounds_visible(bounds: &Bounds<Pixels>, displays: &[Bounds<Pixels>]) -> bool {
    displays.iter().any(|d| d.intersects(bounds))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tiles::serial::{TileNode, TilePane, TileTab};
    use gpui::{point, px, size};

    fn bounds(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds {
            origin: point(px(x), px(y)),
            size: size(px(w), px(h)),
        }
    }

    fn minimal_layout(version: u32) -> TileLayout {
        TileLayout {
            version,
            global_time_range: String::new(),
            temporal: None,
            tabs: vec![TileTab {
                root: TileNode::Pane(TilePane::default()),
            }],
            active_tab: 0,
            top_dock: None,
            bottom_dock: None,
            collapsed: false,
        }
    }

    #[test]
    fn workspace_documents_round_trip() {
        let json = serde_json::to_string(&WorkspaceLayout {
            version: WORKSPACE_LAYOUT_VERSION,
            windows: vec![WindowLayout {
                bounds: Some((10.0, 20.0, 800.0, 600.0)),
                layout: minimal_layout(crate::tiles::SUPPORTED_LAYOUT_VERSION),
            }],
        })
        .unwrap();
        let parsed = parse_workspace(&json).unwrap();
        assert_eq!(parsed.windows.len(), 1);
        assert_eq!(parsed.windows[0].bounds, Some((10.0, 20.0, 800.0, 600.0)));
    }

    /// A layout file written before multi-window is a bare tile tree; it
    /// loads as one centered window with its own version intact.
    #[test]
    fn a_bare_single_tree_layout_wraps_as_one_window() {
        let json =
            serde_json::to_string(&minimal_layout(crate::tiles::SUPPORTED_LAYOUT_VERSION)).unwrap();
        let parsed = parse_workspace(&json).unwrap();
        assert_eq!(parsed.windows.len(), 1);
        assert!(parsed.windows[0].bounds.is_none());
        assert_eq!(
            parsed.windows[0].layout.version,
            crate::tiles::SUPPORTED_LAYOUT_VERSION
        );
    }

    #[test]
    fn an_unsupported_workspace_version_is_refused() {
        let json = serde_json::to_string(&WorkspaceLayout {
            version: 999,
            windows: vec![],
        })
        .unwrap();
        assert!(matches!(
            parse_workspace(&json),
            Err(LoadError::UnsupportedVersion(999))
        ));
    }

    #[test]
    fn bounds_on_a_live_display_are_visible() {
        let displays = [bounds(0.0, 0.0, 1920.0, 1080.0)];
        assert!(bounds_visible(
            &bounds(100.0, 100.0, 800.0, 600.0),
            &displays
        ));
        // Partially off-screen still counts — the user can drag it back.
        assert!(bounds_visible(
            &bounds(1800.0, 900.0, 800.0, 600.0),
            &displays
        ));
    }

    #[test]
    fn bounds_on_a_vanished_display_are_not() {
        let displays = [bounds(0.0, 0.0, 1920.0, 1080.0)];
        // A window saved on a second monitor that's gone.
        assert!(!bounds_visible(
            &bounds(2000.0, 0.0, 800.0, 600.0),
            &displays
        ));
        assert!(!bounds_visible(&bounds(0.0, 0.0, 800.0, 600.0), &[]));
    }
    #[gpui::test]
    fn restoring_and_saving_layout_inside_a_root_update_does_not_reborrow_root(
        cx: &mut gpui::TestAppContext,
    ) {
        use metor_db::DB;
        use std::sync::Arc;
        let directory = tempfile::tempdir().unwrap();
        let db = Arc::new(DB::create(directory.path().join("db")).unwrap());
        let session = cx.update(|cx| crate::Session::new(db.clone(), cx));
        let opened = cx.update(|cx| {
            cx.set_global(crate::config::PanelConfig::default());
            cx.set_global(metor_gpui::UiSettings {
                font_family: "monospace".into(),
                ..Default::default()
            });
            cx.set_global(metor_gpui::ActiveTheme(Arc::new(metor_gpui::DARK.clone())));
            cx.set_global(crate::tiles::ItemRegistry::default());
            open_panel_window(session.clone(), None, None, false, cx)
        });
        let window = cx.foreground_executor().block_test(opened).unwrap();
        cx.update(|cx| {
            let json =
                serde_json::to_string(&minimal_layout(crate::tiles::SUPPORTED_LAYOUT_VERSION))
                    .unwrap();
            window
                .update(cx, |root, window, cx| {
                    // This is exactly the lease held by recording-open startup.
                    assert!(restore_workspace(&json, session.clone(), None, cx));
                    assert_eq!(tiles_for(window, cx).unwrap(), root.tiles().clone());
                    assert!(window_in_hand(window, cx).is_some());
                })
                .unwrap();
            cx.shutdown();
        });
    }
}
