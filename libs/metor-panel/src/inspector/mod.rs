//! The unified inspector: command palette and right-click property editor.
//!
//! The inspector is a row-list backed by a page stack. Any action that needs
//! to "drill into" another view pushes a new page instead of opening a
//! separate window, giving the palette and the property inspector a single
//! implementation and a consistent keyboard model. [`InspectorMode`]
//! controls whether the panel anchors to a point or centers in the window.
//!
//! The inspector itself and its generic rows live in
//! [`metor_gpui::inspector`]; this module adds the panel's own rows,
//! providers and the window-level plumbing for opening an inspector.
use std::sync::Arc;

use gpui::{App, Pixels, Point, Window};

pub mod completion;
pub mod edits;
pub mod palette;
pub mod plot_preview;
pub mod reflect;
pub mod registry;
pub mod rows;
pub mod target;
pub mod trace_picker;

pub use metor_gpui::inspector::{EditInspectorQuery, Inspector, InspectorMode};
use rows::InspectorRow;

/// gpui action that asks the root view to inspect `entity` anchored at
/// `position`. Dispatched from deep in the view tree so inspection can reach
/// across pane boundaries without threading callbacks.
#[derive(Clone, PartialEq, gpui::Action)]
#[action(no_json)]
pub struct InspectEntity {
    pub entity: gpui::AnyEntity,
    pub position: Point<Pixels>,
}

/// Inputs needed to open an inspector from a callback.
pub struct InspectorRequest {
    pub rows: Vec<Box<dyn InspectorRow>>,
    pub mode: InspectorMode,
}

/// Callback installed by subsystems that want the ability to open an
/// inspector without holding a direct reference to the root view.
pub type OpenInspectorCallback = Arc<dyn Fn(InspectorRequest, &mut Window, &mut App) + 'static>;

/// App-wide handle to the current window's inspector opener.
///
/// Populated by [`AppRoot::new`] so leaf views can reach the inspector
/// without threading the callback through every constructor. Overwritten
/// by each new window; single-window apps see exactly one installation.
pub struct OpenInspectorGlobal(pub OpenInspectorCallback);

impl gpui::Global for OpenInspectorGlobal {}

/// Grab the registered callback, if any. `None` during early startup
/// before any window has been opened.
pub fn open_inspector(cx: &App) -> Option<OpenInspectorCallback> {
    cx.try_global::<OpenInspectorGlobal>().map(|g| g.0.clone())
}

#[cfg(test)]
mod temporal_tests {
    use super::*;
    use crate::temporal::{self, picker::Target};
    use gpui::{KeyDownEvent, prelude::*, px};

    #[gpui::test]
    fn timeline_accessory_draws_below_anchored_menu_and_applies_time_edits(
        cx: &mut gpui::TestAppContext,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let db = Arc::new(metor_db::DB::create(temp.path().join("db")).unwrap());
        let session = cx.update(|cx| crate::Session::new(db.clone(), cx));
        cx.update(|cx| {
            metor_gpui::set_theme(cx, Arc::new(metor_gpui::DARK.clone()));
            cx.set_global(crate::config::PanelConfig::default());
            cx.set_global(metor_gpui::UiSettings {
                font_family: "monospace".into(),
                ..Default::default()
            });
            temporal::dispatch(
                &session,
                temporal::TimeAction::Seek(temporal::TimeExpr::fixed(
                    metor_proto::types::Timestamp(50_000_000),
                )),
                cx,
            )
            .unwrap();
            temporal::dispatch(
                &session,
                temporal::TimeAction::Range(temporal::TimeRangeSpec::fixed(
                    metor_proto::types::Timestamp(0)..metor_proto::types::Timestamp(100_000_000),
                )),
                cx,
            )
            .unwrap();
        });
        let (inspector, cx) = cx.add_window_view(|_, cx| {
            let rows = temporal::picker::editor(Target::Range, &session, cx);
            Inspector::new(
                rows,
                InspectorMode::Anchored(gpui::point(px(40.0), px(40.0))),
                cx,
            )
        });
        cx.refresh().unwrap();
        cx.run_until_parked();
        let (area, before) = cx.update(|_, cx| {
            let i = inspector.read(cx);
            let accessory = i.accessory().expect("time page has a companion");
            let timeline = accessory
                .view
                .clone()
                .downcast::<crate::views::Timeline>()
                .ok()
                .unwrap();
            let area = timeline
                .read(cx)
                .content_bounds()
                .expect("timeline painted");
            assert!(area.origin.y >= i.bounds().unwrap().bottom());
            assert!(f32::from(area.size.height) <= 31.0);
            (area, temporal::config(&session, cx))
        });
        // An immediate readout must also draw inside the inspector's deferred
        // layer, before a range drag takes ownership of the pointer.
        cx.simulate_mouse_move(
            area.origin + gpui::point(px(10.0), px(20.0)),
            None,
            gpui::Modifiers::default(),
        );
        cx.refresh().unwrap();
        cx.simulate_event(gpui::MouseDownEvent {
            button: gpui::MouseButton::Left,
            position: area.origin + gpui::point(px(2.0), px(4.0)),
            click_count: 1,
            ..Default::default()
        });
        cx.simulate_event(gpui::MouseMoveEvent {
            position: area.origin + gpui::point(px(80.0), px(4.0)),
            pressed_button: Some(gpui::MouseButton::Left),
            ..Default::default()
        });
        cx.simulate_event(gpui::MouseUpEvent {
            button: gpui::MouseButton::Left,
            position: area.origin + gpui::point(px(80.0), px(4.0)),
            ..Default::default()
        });
        cx.update(|_, cx| {
            let i = inspector.read(cx);
            assert!(
                !i.dismissed,
                "clicking the companion stays within the menu group"
            );
            assert_ne!(temporal::config(&session, cx).range, before.range);
            assert_eq!(temporal::config(&session, cx).view, before.view);
            assert!(!i.query().contains("+00:00"));
            assert_eq!(
                temporal::model::parse_range(i.query(), &temporal::model::ParseContext::utc())
                    .unwrap(),
                temporal::config(&session, cx).range,
            );
        });
    }

    #[gpui::test]
    fn time_editor_keyboard_contract_is_identical_in_both_hosts(cx: &mut gpui::TestAppContext) {
        let temp = tempfile::tempdir().unwrap();
        let db = Arc::new(metor_db::DB::create(temp.path().join("db")).unwrap());
        let cx = cx.add_empty_window();
        cx.update(|window, cx| {
            metor_gpui::set_theme(cx, Arc::new(metor_gpui::DARK.clone()));
            let session = crate::Session::new(db, cx);
            for mode in [
                InspectorMode::Centered,
                InspectorMode::Anchored(gpui::point(px(20.0), px(20.0))),
            ] {
                temporal::dispatch(
                    &session,
                    temporal::TimeAction::Range(temporal::TimeRangeSpec::fixed(
                        metor_proto::types::Timestamp(0)
                            ..metor_proto::types::Timestamp(100_000_000),
                    )),
                    cx,
                )
                .unwrap();
                let rows = temporal::picker::editor(Target::Range, &session, cx);
                let inspector = cx.new(|cx| Inspector::new(rows, mode, cx));
                inspector.update(cx, |i, cx| {
                    let search = i.search_field_mut();
                    assert_eq!(search.cursor, search.text.len());
                    let key = |key: &'static str| {
                        let mut keystroke = gpui::Keystroke::parse(key).unwrap();
                        if key.chars().count() == 1 {
                            keystroke.key_char = Some(key.to_string());
                        }
                        KeyDownEvent {
                            keystroke,
                            is_held: false,
                            prefer_character_input: false,
                        }
                    };
                    let search = i.search_field_mut();
                    search.set_text("last 2.5");
                    search.cursor = search.text.len();
                    search.mark = search.cursor;
                    i.handle_key_down(&key("m"), window, cx);
                    assert_eq!(
                        temporal::config(&session, cx).range.start.offset,
                        -150_000_000
                    );
                    let valid = temporal::config(&session, cx);
                    i.handle_key_down(&key("backspace"), window, cx);
                    assert_eq!(
                        temporal::config(&session, cx),
                        valid,
                        "incomplete duration keeps the last valid range"
                    );
                    i.handle_key_down(&key("tab"), window, cx);
                    assert_eq!(temporal::config(&session, cx), valid);
                    let revision = session.temporal().read(cx).published_revision;
                    i.handle_key_down(&key("enter"), window, cx);
                    assert_eq!(
                        session.temporal().read(cx).published_revision,
                        revision,
                        "Enter must not reapply the live edit"
                    );
                    assert!(i.dismissed);
                    assert_eq!(
                        temporal::config(&session, cx).range.start.offset,
                        -150_000_000
                    );
                });
                temporal::dispatch(&session, temporal::TimeAction::Live, cx).unwrap();
                let rows = temporal::picker::editor(Target::View, &session, cx);
                let inspector = cx.new(|cx| Inspector::new(rows, mode, cx));
                inspector.update(cx, |i, cx| {
                    let before = temporal::config(&session, cx);
                    i.set_query("2026-09-05 14:00:00 UTC", cx);
                    let edited = temporal::config(&session, cx);
                    assert_ne!(edited.view, before.view);
                    i.handle_key_down(
                        &KeyDownEvent {
                            keystroke: gpui::Keystroke::parse("escape").unwrap(),
                            is_held: false,
                            prefer_character_input: false,
                        },
                        window,
                        cx,
                    );
                    assert!(i.dismissed);
                    assert_eq!(
                        temporal::config(&session, cx),
                        edited,
                        "Escape closes with the last applied value"
                    );
                });
            }
        });
    }
}
