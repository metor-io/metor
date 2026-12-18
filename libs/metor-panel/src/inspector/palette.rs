//! Pull-based registry that feeds the command palette.
//!
//! Each [`Category`] registers one [`ItemProvider`] closure. On every open,
//! the palette evaluates all providers and flattens the results into the top
//! page. Pull-based means no lifecycle bookkeeping: destroyed entities
//! simply stop appearing in the next snapshot.
use std::path::Path;
use std::sync::Arc;

use gpui::{AnyEntity, App, Entity, Global, PathPromptOptions, SharedString, Window};
use metor_db::DB;

use crate::config::FontConfig;
use crate::inspector::rows::{CommandRow, DefaultActionRow, HeaderRow, InspectorRow, NavRow};
use crate::presets;
use crate::tiles::TileGroup;
use crate::views::dashboard::DashboardPanel;
use metor_gpui::inspector::LiveRows;

/// Tag shown as a pill alongside each palette row, also used to group
/// providers. `Custom` lets external subsystems add categories without
/// editing this enum.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Category {
    Panel,
    Widget,
    Command,
    Custom(SharedString),
}

impl Category {
    pub fn label(&self) -> SharedString {
        match self {
            Self::Panel => "Panel".into(),
            Self::Widget => "Widget".into(),
            Self::Command => "Command".into(),
            Self::Custom(name) => name.clone(),
        }
    }
}

/// One selectable entry returned by an [`ItemProvider`].
pub enum InspectionItem {
    /// Drill into an entity's reflected properties, read through the
    /// session of the pane it sits in.
    Entity {
        label: SharedString,
        summary: SharedString,
        entity: AnyEntity,
        session: crate::Session,
    },
    /// Run a callback and dismiss.
    Command {
        label: SharedString,
        callback: Arc<dyn Fn(&mut Window, &mut App)>,
    },
    /// Push another page of rows, built lazily on selection.
    SubMenu {
        label: SharedString,
        summary: SharedString,
        build: Arc<dyn Fn(&App) -> Vec<Box<dyn InspectorRow>>>,
    },
}

/// Closure run on every palette open to snapshot a category's items.
pub type ItemProvider = Arc<dyn Fn(&App) -> Vec<InspectionItem>>;

#[derive(Clone)]
struct PaletteTarget(gpui::WeakEntity<TileGroup>);
impl Global for PaletteTarget {}

fn palette_tiles(cx: &App) -> Option<Entity<TileGroup>> {
    match cx.try_global::<PaletteTarget>() {
        Some(target) => target.0.upgrade(),
        None => crate::workspace::active_tiles(cx),
    }
}

/// The session the palette acts in: its window's active tab's.
pub(crate) fn palette_session(cx: &App) -> Option<crate::Session> {
    palette_tiles(cx)
        .map(|tiles| tiles.read(cx).active_session(cx))
        .or_else(|| crate::Session::active(cx))
}

type PaneStamp = (gpui::EntityId, Option<(gpui::EntityId, SharedString)>);

/// Tracks the palette's owning tree so background window updates cannot retarget it.
pub(crate) struct LivePalette {
    tiles: gpui::WeakEntity<TileGroup>,
    stamp: Option<(Vec<PaneStamp>, Option<gpui::EntityId>, Vec<gpui::WindowId>)>,
}

impl LivePalette {
    pub(crate) fn new(tiles: &Entity<TileGroup>) -> Self {
        Self {
            tiles: tiles.downgrade(),
            stamp: None,
        }
    }

    /// The palette as an inspector's live root page, for
    /// [`Inspector::follow`](crate::inspector::Inspector::follow).
    pub(crate) fn into_rows(mut self) -> LiveRows {
        Box::new(move |cx| self.refresh(cx))
    }

    pub(super) fn refresh(&mut self, cx: &mut App) -> Option<Vec<Box<dyn InspectorRow>>> {
        let tiles = self.tiles.upgrade()?;
        let tree = tiles.read(cx);
        let panes = tree
            .all_panes()
            .map(|pane| {
                let item = pane.read(cx).item();
                (
                    pane.entity_id(),
                    item.map(|item| (item.entity_id(), item.tab_title(cx))),
                )
            })
            .collect();
        let active = tree.active_pane(cx).map(|pane| pane.entity_id());
        let windows = crate::workspace::panel_windows(cx)
            .iter()
            .map(|window| window.window_id())
            .collect();
        let stamp = (panes, active, windows);
        if self.stamp.as_ref() == Some(&stamp) {
            return None;
        }
        self.stamp = Some(stamp);
        Some(ItemRegistry::root_rows_for(&tiles, cx))
    }
}

/// Global holding the category-keyed provider list.
pub struct ItemRegistry {
    providers: Vec<(Category, ItemProvider)>,
}

impl Global for ItemRegistry {}

impl ItemRegistry {
    pub(crate) fn root_rows_for(
        tiles: &Entity<TileGroup>,
        cx: &mut App,
    ) -> Vec<Box<dyn InspectorRow>> {
        let previous = cx.try_global::<PaletteTarget>().cloned();
        cx.set_global(PaletteTarget(tiles.downgrade()));
        let rows = Self::root_rows(cx);
        match previous {
            Some(previous) => cx.set_global(previous),
            None => {
                cx.remove_global::<PaletteTarget>();
            }
        }
        rows
    }
    pub fn init(cx: &mut App) {
        cx.set_global(Self {
            providers: Vec::new(),
        });
    }

    pub fn register(cx: &mut App, category: Category, provider: ItemProvider) {
        cx.global_mut::<Self>().providers.push((category, provider));
    }

    /// Evaluate every provider and return its fresh items.
    pub fn snapshot(cx: &App) -> Vec<(Category, Vec<InspectionItem>)> {
        cx.global::<Self>()
            .providers
            .iter()
            .map(|(c, p)| (c.clone(), p(cx)))
            .collect()
    }

    /// Build the row list the palette renders on open, grouped under a
    /// section header per [`Category`].
    ///
    /// Categories follow a fixed usage-frequency order ([`category_rank`])
    /// and items sort by usage priority ([`item_rank`]) with an
    /// alphabetical tiebreak, so the unfiltered list is deterministic
    /// regardless of provider registration order and the most-used entries
    /// ("New Panel") surface first. Rows still carry their category as a
    /// tag pill, which stays useful once a query hides the headers.
    pub fn root_rows(cx: &App) -> Vec<Box<dyn InspectorRow>> {
        let snapshot = Self::snapshot(cx);

        // Providers may share a category, so merge into one group each
        // rather than assume a single provider per category.
        let mut groups: Vec<(Category, Vec<Box<dyn InspectorRow>>)> = Vec::new();
        for (category, items) in snapshot {
            if items.is_empty() {
                continue;
            }
            let tag = category.label();
            let built: Vec<Box<dyn InspectorRow>> = items
                .into_iter()
                .map(|item| item_to_row(item, tag.clone()))
                .collect();
            match groups.iter_mut().find(|(c, _)| *c == category) {
                Some((_, rows)) => rows.extend(built),
                None => groups.push((category, built)),
            }
        }

        for (_, rows) in groups.iter_mut() {
            rows.sort_by_key(|r| (item_rank(r.label()), r.label().to_lowercase()));
        }
        groups.sort_by_key(|(category, _)| category_rank(category));

        let mut rows: Vec<Box<dyn InspectorRow>> = Vec::new();
        for (category, group) in groups {
            rows.push(Box::new(HeaderRow::new(category.label())));
            rows.extend(group);
        }
        rows
    }
}

/// Ordering key for palette section headers: built-ins by expected usage
/// frequency (Command holds "New Panel", the most common entry point),
/// then any custom categories alphabetically.
fn category_rank(category: &Category) -> (u8, String) {
    match category {
        Category::Command => (0, String::new()),
        Category::Panel => (1, String::new()),
        Category::Widget => (2, String::new()),
        Category::Custom(name) => (3, name.to_lowercase()),
    }
}

/// Static usage priority for well-known items: lower ranks sort ahead of
/// the alphabetical tiebreak within their category. Deliberately a fixed
/// table, not tracked frecency — the palette order should never surprise
/// by reshuffling between opens.
fn item_rank(label: &str) -> u8 {
    match label {
        "New Panel" => 0,
        "Plot Component" => 1,
        "Update Component" => 2,
        _ => u8::MAX,
    }
}

fn item_to_row(item: InspectionItem, category: SharedString) -> Box<dyn InspectorRow> {
    match item {
        InspectionItem::Entity {
            label,
            summary,
            entity,
            session,
        } => {
            let identity = format!("entity:{}:{:?}", category, entity.entity_id()).into();
            Box::new(
                NavRow::new(
                    label,
                    summary,
                    Box::new(move |cx| {
                        crate::inspector::reflect::rows_for_any_entity(&entity, &session, cx)
                            .unwrap_or_default()
                    }),
                )
                .with_identity(identity),
            )
        }
        InspectionItem::Command { label, callback } => {
            Box::new(CommandRow::new(label, callback).with_identity(category))
        }
        InspectionItem::SubMenu {
            label,
            summary,
            build,
        } => {
            let identity = format!("submenu:{}:{}", category, label).into();
            Box::new(
                NavRow::new(label, summary, Box::new(move |cx| build(cx))).with_identity(identity),
            )
        }
    }
}

/// Register the built-in Panel, Widget, and Command providers.
///
/// Call once at boot, after [`ItemRegistry::init`]. Providers resolve the
/// active window's tile tree on every evaluation — the palette always opens
/// inside the window it describes, so its snapshot follows the window it
/// was opened in rather than capturing any one tree.
pub fn register_builtin_providers(cx: &mut App) {
    register_panel_provider(cx);
    register_pane_settings_provider(cx);
    register_widget_provider(cx);
    register_preset_provider(cx);
    register_command_provider(cx);
}

/// Reachable even when the tab bar is hidden.
fn register_pane_settings_provider(cx: &mut App) {
    let provider: ItemProvider = Arc::new(move |cx: &App| {
        let Some(tiles) = palette_tiles(cx) else {
            return Vec::new();
        };
        let panes: Vec<_> = tiles.read(cx).all_panes().cloned().collect();
        panes
            .iter()
            .enumerate()
            .map(|(ix, pane)| {
                let label = match pane.read(cx).item() {
                    Some(item) => SharedString::from(format!("Pane: {}", item.tab_title(cx))),
                    None => SharedString::from(format!("Pane {}", ix + 1)),
                };
                InspectionItem::Entity {
                    label,
                    summary: SharedString::new_static(""),
                    entity: pane.clone().into_any(),
                    session: pane.read(cx).session().clone(),
                }
            })
            .collect()
    });
    ItemRegistry::register(cx, Category::Custom("Pane".into()), provider);
}

fn register_panel_provider(cx: &mut App) {
    let provider: ItemProvider = Arc::new(move |cx: &App| {
        let Some(tiles) = palette_tiles(cx) else {
            return Vec::new();
        };
        let panes: Vec<_> = tiles.read(cx).all_panes().cloned().collect();
        let multi_pane = panes.len() > 1;
        let mut items = Vec::new();
        for (pane_ix, pane) in panes.iter().enumerate() {
            if let Some(item) = pane.read(cx).item() {
                let label = item.tab_title(cx);
                let summary = if multi_pane {
                    SharedString::from(format!("Pane {}", pane_ix + 1))
                } else {
                    SharedString::new_static("")
                };
                items.push(InspectionItem::Entity {
                    label,
                    summary,
                    entity: item.entity_any(cx),
                    session: pane.read(cx).session().clone(),
                });
            }
        }
        items
    });
    ItemRegistry::register(cx, Category::Panel, provider);
}

fn register_widget_provider(cx: &mut App) {
    let provider: ItemProvider = Arc::new(move |cx: &App| {
        let Some(tiles) = palette_tiles(cx) else {
            return Vec::new();
        };
        let panes: Vec<_> = tiles.read(cx).all_panes().cloned().collect();
        let mut items = Vec::new();
        for pane in panes.iter() {
            if let Some(item) = pane.read(cx).item() {
                let entity = item.entity_any(cx);
                let Ok(dashboard) = entity.downcast::<DashboardPanel>() else {
                    continue;
                };
                let dashboard_title = dashboard.read(cx).title();
                for (_id, widget_entity, label) in dashboard.read(cx).inspectable_widgets(cx) {
                    items.push(InspectionItem::Entity {
                        label,
                        summary: dashboard_title.clone(),
                        entity: widget_entity,
                        session: pane.read(cx).session().clone(),
                    });
                }
            }
        }
        items
    });
    ItemRegistry::register(cx, Category::Widget, provider);
}

/// Where every window's tabs sit, as one row per placement.
pub(crate) fn tab_placement_rows() -> Vec<Box<dyn InspectorRow>> {
    use crate::config::TabPlacement;
    [
        ("Tabs on top", TabPlacement::Top),
        ("Tabs in sidebar", TabPlacement::Side),
    ]
    .into_iter()
    .map(|(label, placement)| {
        Box::new(CommandRow::new(
            label,
            Arc::new(move |_, cx| crate::tiles::tab_bar::set_placement(placement, cx)),
        )) as Box<dyn InspectorRow>
    })
    .collect()
}

/// One row per image component, each opening an image view.
fn open_image_rows(db: &DB) -> Vec<Box<dyn InspectorRow>> {
    let images = crate::views::image_view::list_image_components(db);
    if images.is_empty() {
        return vec![Box::new(HeaderRow::new("No image components"))];
    }
    images
        .into_iter()
        .map(|(component_id, name)| {
            Box::new(CommandRow::new(
                name,
                Arc::new(move |window, cx| {
                    window.dispatch_action(
                        Box::new(crate::tiles::OpenImageAction { component_id }),
                        cx,
                    );
                }),
            )) as Box<dyn InspectorRow>
        })
        .collect()
}

fn register_command_provider(cx: &mut App) {
    let provider: ItemProvider = Arc::new(move |cx: &App| {
        let mut items: Vec<InspectionItem> = Vec::new();
        let tiles = palette_tiles(cx);
        // The component commands act on the palette's window's session.
        let session = palette_session(cx);
        let on_open_inspector = crate::inspector::open_inspector(cx);

        // New Panel targets the current pane so palette-created panels land in
        // the tile the user last interacted with (falling back to the first).
        if let Some(pane) = tiles.and_then(|tiles| tiles.read(cx).active_pane(cx)) {
            let new_open = on_open_inspector.clone();
            items.push(InspectionItem::SubMenu {
                label: "New Panel".into(),
                summary: SharedString::new_static(""),
                build: Arc::new(move |cx| {
                    crate::tiles::panels::new_panel_rows(
                        pane.read(cx).session().clone(),
                        pane.clone(),
                        new_open.clone(),
                    )
                }),
            });
        }

        if let Some(tiles) = palette_tiles(cx) {
            items.push(InspectionItem::Command {
                label: SharedString::new_static("New Tab"),
                callback: Arc::new(move |_window, cx| {
                    tiles.update(cx, |tiles, cx| {
                        tiles.new_tab(cx);
                    });
                }),
            });
        }

        items.push(InspectionItem::Command {
            label: SharedString::new_static("New Window"),
            callback: Arc::new(move |window, cx| {
                let Some(session) = crate::workspace::tiles_for(window, cx)
                    .map(|tiles| tiles.read(cx).active_session(cx))
                    .or_else(|| crate::Session::active(cx))
                else {
                    return;
                };
                // Deferred: opening a window mid-dispatch re-enters the
                // platform layer.
                cx.defer(move |cx| {
                    crate::workspace::open_panel_window(session, None, None, false, cx).detach();
                });
            }),
        });

        if let Some(session) = &session {
            let db = session.db().clone();
            let update_session = session.clone();
            items.push(InspectionItem::SubMenu {
                label: "Update Component".into(),
                summary: SharedString::new_static(""),
                build: Arc::new(move |_cx| {
                    crate::inspector::edits::update_component_rows(update_session.clone())
                }),
            });

            let plot_session = session.clone();
            items.push(InspectionItem::SubMenu {
                label: "Plot Component".into(),
                summary: SharedString::new_static(
                    "Pick traces \u{2192} preview without leaving the palette",
                ),
                build: Arc::new(move |_cx| {
                    let preview_session = plot_session.clone();
                    crate::inspector::trace_picker::select_traces_wizard_view(
                        plot_session.db().clone(),
                        Arc::new(|_| 0),
                        Arc::new(move |traces, cx| {
                            crate::inspector::plot_preview::build_plot_preview(
                                preview_session.clone(),
                                traces,
                                cx,
                            )
                        }),
                    )
                }),
            });

            let image_db = db.clone();
            items.push(InspectionItem::SubMenu {
                label: "Open Image".into(),
                summary: SharedString::new_static("A live view of an image component"),
                build: Arc::new(move |_cx| open_image_rows(&image_db)),
            });

            let pending_count = crate::inspector::edits::pending_edits(session, cx)
                .edits
                .len();
            if let Some(review_open) = on_open_inspector.filter(|_| pending_count > 0) {
                let review_session = session.clone();
                items.push(InspectionItem::Command {
                    label: SharedString::from(format!("Review Edits ({})", pending_count)),
                    callback: Arc::new(move |window, cx| {
                        let rows = crate::inspector::edits::review_rows(review_session.clone(), cx);
                        review_open(
                            crate::inspector::InspectorRequest {
                                rows,
                                mode: crate::inspector::InspectorMode::Centered,
                            },
                            window,
                            cx,
                        );
                    }),
                });
            }
        }

        items.push(InspectionItem::SubMenu {
            label: "Theme".into(),
            summary: SharedString::new_static(""),
            build: Arc::new(theme_rows),
        });

        items.push(InspectionItem::SubMenu {
            label: "Font".into(),
            summary: SharedString::new_static("Pick the UI font"),
            build: Arc::new(font_rows),
        });

        items.push(InspectionItem::SubMenu {
            label: "Tabs".into(),
            summary: "Along the titlebar, or down a sidebar".into(),
            build: Arc::new(|_| tab_placement_rows()),
        });

        items.push(InspectionItem::SubMenu {
            label: "Motion".into(),
            summary: "Short fades and tab movement, or reduced motion".into(),
            build: Arc::new(|_| {
                use metor_gpui::MotionPreference;
                [
                    ("Standard motion", MotionPreference::Full),
                    ("Reduced motion", MotionPreference::Reduced),
                ]
                .into_iter()
                .map(|(label, preference)| {
                    Box::new(CommandRow::new(
                        label,
                        Arc::new(move |_, cx| {
                            metor_gpui::motion::set_preference(preference, cx);
                        }),
                    )) as Box<dyn InspectorRow>
                })
                .collect()
            }),
        });

        if let Some(session) = session {
            items.push(InspectionItem::Command {
                label: if crate::inspector::edits::pending_edits(&session, cx).locked {
                    "Unlock Editing".into()
                } else {
                    "Lock Editing".into()
                },
                callback: Arc::new(move |_window, cx| {
                    crate::inspector::edits::toggle_lock(&session, cx);
                }),
            });
        }

        items
    });
    ItemRegistry::register(cx, Category::Command, provider);
}

/// Read a preset file and apply it to `tiles`. Errors are logged and the
/// layout is left untouched, so a bad file can't take the app down.
fn read_and_load(path: &Path, tiles: &Entity<TileGroup>, cx: &mut App) {
    match std::fs::read_to_string(path) {
        Ok(json) => presets::load_into_tiles(&json, tiles, cx),
        Err(e) => tracing::error!(path = %path.display(), %e, "read preset failed"),
    }
}

/// Register the "Preset" category with two entries: **Save preset** and
/// **Load preset**. Each opens a submenu listing the built-in directory
/// items alongside a `Save to file…` / `Load from file…` row, so the OS
/// file dialog is reachable without a separate top-level command.
fn register_preset_provider(cx: &mut App) {
    let provider: ItemProvider = Arc::new(move |cx: &App| {
        let Some(tiles) = palette_tiles(cx) else {
            return Vec::new();
        };
        let mut items: Vec<InspectionItem> = Vec::new();

        // Save preset
        let tiles_for_save = tiles.clone();
        items.push(InspectionItem::SubMenu {
            label: SharedString::new_static("Save preset"),
            summary: SharedString::new_static("Type a name, or pick \"Save to file…\""),
            build: Arc::new(move |_cx| preset_save_rows(tiles_for_save.clone())),
        });

        // Load preset
        let tiles_for_load = tiles.clone();
        items.push(InspectionItem::SubMenu {
            label: SharedString::new_static("Load preset"),
            summary: SharedString::new_static(""),
            build: Arc::new(move |cx| preset_load_rows(tiles_for_load.clone(), cx)),
        });

        items
    });
    ItemRegistry::register(cx, Category::Custom("Preset".into()), provider);
}

/// Rows for the **Theme** submenu: one per registered theme, applied on select.
/// Shared by the command palette and the transient chord menu.
pub(crate) fn theme_rows(cx: &App) -> Vec<Box<dyn InspectorRow>> {
    metor_gpui::themes(cx)
        .into_iter()
        .map(|theme| {
            Box::new(CommandRow::new(
                theme.name.clone(),
                Arc::new(move |_window, cx| {
                    metor_gpui::set_theme(cx, theme.clone());
                }),
            )) as Box<dyn InspectorRow>
        })
        .collect()
}

/// Rows for the **Font** submenu: an `Auto` entry plus every installed family.
pub(crate) fn font_rows(cx: &App) -> Vec<Box<dyn InspectorRow>> {
    let mut rows: Vec<Box<dyn InspectorRow>> = Vec::new();
    rows.push(Box::new(CommandRow::new(
        SharedString::new_static("Auto (Berkeley Mono, else bundled)"),
        Arc::new(move |_window, cx| {
            crate::theme::set_font(cx, FontConfig::Auto);
        }),
    )));
    for name in cx.text_system().all_font_names() {
        rows.push(Box::new(CommandRow::new(
            name.clone(),
            Arc::new(move |_window, cx| {
                crate::theme::set_font(cx, FontConfig::Family(name.clone()));
            }),
        )) as Box<dyn InspectorRow>);
    }
    rows
}

/// Rows for the **Save preset** submenu: a name prompt plus a "Save to file…"
/// OS dialog. Shared by the command palette and the transient chord menu.
pub(crate) fn preset_save_rows(tiles: Entity<TileGroup>) -> Vec<Box<dyn InspectorRow>> {
    let mut rows: Vec<Box<dyn InspectorRow>> = Vec::new();
    let tiles_for_name = tiles.clone();
    rows.push(Box::new(DefaultActionRow::new(
        SharedString::new_static("Type a name and press Enter"),
        Arc::new(move |name, _window, cx| {
            let json = tiles_for_name.read(cx).to_json(cx);
            if let Err(e) = presets::save_preset(&name, &json) {
                tracing::error!(%name, %e, "save preset failed");
            }
        }),
    )));
    rows.push(Box::new(CommandRow::new(
        SharedString::new_static("Save to file…"),
        Arc::new(move |_window, cx| {
            let initial_dir = dirs::home_dir().unwrap_or_else(std::env::temp_dir);
            let receiver = cx.prompt_for_new_path(&initial_dir, Some("metor-layout.json"));
            let tiles = tiles.clone();
            // Snapshot the layout *after* the user confirms the path,
            // so any in-flight edits land in the saved file.
            cx.spawn(async move |cx| {
                let Ok(Ok(Some(path))) = receiver.await else {
                    return;
                };
                let json = cx.update(|cx| tiles.read(cx).to_json(cx));
                if let Err(e) = std::fs::write(&path, json) {
                    tracing::error!(path = %path.display(), %e, "save preset failed");
                }
            })
            .detach();
        }),
    )));
    rows
}

/// Rows for the **Load preset** submenu: the saved presets plus a "Load from
/// file…" OS dialog. Shared by the command palette and the transient chord menu.
pub(crate) fn preset_load_rows(tiles: Entity<TileGroup>, cx: &App) -> Vec<Box<dyn InspectorRow>> {
    let mut rows: Vec<Box<dyn InspectorRow>> = Vec::new();
    // Target-shipped presets first: on a fresh connection they're the rows
    // the operator came for, and the local list below can grow long.
    let session = tiles.read(cx).active_session(cx);
    for preset in session.presets().read(cx).presets() {
        let tiles = tiles.clone();
        let layout = preset.layout.clone();
        rows.push(Box::new(CommandRow::new(
            SharedString::from(format!("{} — from target", preset.name)),
            Arc::new(move |_window, cx| presets::load_into_tiles(&layout, &tiles, cx)),
        )));
    }
    for (name, path) in presets::list_presets() {
        let tiles = tiles.clone();
        rows.push(Box::new(CommandRow::new(
            SharedString::from(name),
            Arc::new(move |_window, cx| read_and_load(&path, &tiles, cx)),
        )));
    }
    rows.push(Box::new(CommandRow::new(
        SharedString::new_static("Load from file…"),
        Arc::new(move |_window, cx| {
            let receiver = cx.prompt_for_paths(PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: Some(SharedString::new_static("Open layout preset")),
            });
            let tiles = tiles.clone();
            cx.spawn(async move |cx| {
                let Ok(Ok(Some(paths))) = receiver.await else {
                    return;
                };
                let Some(path) = paths.into_iter().next() else {
                    return;
                };
                cx.update(|cx| read_and_load(&path, &tiles, cx));
            })
            .detach();
        }),
    )));
    rows
}

#[cfg(test)]
mod live_tests {
    use super::*;
    use crate::inspector::{Inspector, InspectorMode};
    use crate::tiles::item::PaneItem;
    use gpui::{AppContext as _, Context, Render, div, prelude::*};

    struct Item(SharedString);
    impl Render for Item {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }
    impl PaneItem for Item {
        type Config = ();
        fn tab_title(&self, _: &App) -> SharedString {
            self.0.clone()
        }
        fn serialization_key() -> &'static str {
            "live-palette-test"
        }
        fn to_config(&self, _: &App) {}
    }

    #[gpui::test]
    fn live_palette_keeps_query_and_entity_selection_through_tab_changes(
        cx: &mut gpui::TestAppContext,
    ) {
        let (tiles, first, second) = cx.update(|cx| {
            metor_gpui::set_theme(cx, Arc::new(metor_gpui::DARK.clone()));
            ItemRegistry::init(cx);
            register_panel_provider(cx);
            let first = cx.new(|_| Item("Same".into()));
            let second = cx.new(|_| Item("Same".into()));
            let tiles = cx.new(|cx| {
                TileGroup::new(
                    vec![Box::new(first.clone()), Box::new(second.clone())],
                    crate::Session::for_tests(cx),
                    cx,
                )
            });
            (tiles, first, second)
        });
        let (inspector, cx) = cx.add_window_view(|_, cx| {
            let mut inspector = Inspector::new(vec![], InspectorMode::Centered, cx);
            inspector.follow(LivePalette::new(&tiles).into_rows());
            inspector
        });
        cx.refresh().unwrap();
        let selected = cx.update(|_, cx| {
            inspector.update(cx, |inspector, _| {
                inspector.search_field_mut().set_text("Same");
                inspector.select(1);
                inspector.selected_row().unwrap().identity()
            })
        });
        cx.update(|_, cx| {
            second.update(cx, |item, cx| {
                item.0 = "Same renamed".into();
                cx.notify();
            });
            let pane = tiles.read(cx).panes()[0].clone();
            pane.update(cx, |pane, cx| pane.close(cx));
            let other = cx.new(|cx| {
                TileGroup::new(
                    vec![Box::new(first.clone())],
                    crate::Session::for_tests(cx),
                    cx,
                )
            });
            let _ = ItemRegistry::root_rows_for(&other, cx);
        });
        cx.refresh().unwrap();
        cx.update(|_, cx| {
            let inspector = inspector.read(cx);
            assert_eq!(inspector.query(), "Same");
            assert_eq!(inspector.visible_labels().len(), 1);
            let row = inspector.selected_row().unwrap();
            assert_eq!(row.identity(), selected);
            assert_eq!(row.label(), "Same renamed");
        });
    }

    #[gpui::test]
    fn consumer_theme_is_offered_after_the_builtins(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let mission = metor_gpui::Theme {
                name: "Mission".into(),
                ..metor_gpui::DARK.clone()
            };
            metor_gpui::install_themes(cx, vec![mission], None);
            let labels: Vec<String> = theme_rows(cx)
                .iter()
                .map(|row| row.label().to_owned())
                .collect();
            let builtins = metor_gpui::builtin_themes();
            assert_eq!(labels.len(), builtins.len() + 1);
            assert_eq!(labels[0], "Dark");
            assert_eq!(labels.last().unwrap(), "Mission");
        });
    }
}
