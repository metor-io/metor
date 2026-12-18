//! The heading each session's run of tabs sits under in the tab sidebar:
//! its name, how its connection is doing, a new-tab button and its menu.
//! Clicking a heading folds its tabs away; dragging one reorders the
//! sessions.
use gpui::{
    App, Context, Entity, EventEmitter, FocusHandle, KeyDownEvent, MouseButton, Render,
    SharedString, Window, div, prelude::*, px,
};

use super::TileGroup;
use super::drag::DragGhost;
use super::tab_bar::TabId;
use crate::Session;
use crate::connections::ConnectionStatus;
use crate::session::SessionRegistry;
use crate::theme::PanelThemeExt;
use metor_gpui::{CONTROL_HEIGHT, CONTROL_RADIUS, Icon, TextField, TextFieldHost, Theme, theme};

/// Payload carried by gpui while a session heading is dragged.
pub struct DraggedSession {
    pub session: Session,
}

/// The motion slot of `session`'s heading. Tab ids count up from one, so
/// the high bit keeps the two apart.
pub(super) fn slot(session: &Session) -> TabId {
    TabId(1 << 63 | session.key())
}

/// What a heading shows, gathered before the bar is built.
pub(super) struct HeaderView {
    pub session: Session,
    pub name: SharedString,
    pub status: Option<ConnectionStatus>,
    pub collapsed: bool,
    /// Whether the session is the one on screen.
    pub shown: bool,
    pub renaming: Option<Entity<RenameField>>,
}

impl HeaderView {
    pub fn new(group: &TileGroup, session: &Session, cx: &App) -> Self {
        let status = session
            .connections()
            .read(cx)
            .active()
            .first()
            .map(|connection| connection.status());
        Self {
            session: session.clone(),
            name: session.name(cx),
            status,
            collapsed: group.is_collapsed(session),
            shown: group.active_session() == *session,
            renaming: group
                .bar
                .renaming
                .clone()
                .filter(|field| field.read(cx).session == *session),
        }
    }
}

pub(super) fn render(
    group: &Entity<TileGroup>,
    header: HeaderView,
    theme: &Theme,
) -> impl IntoElement {
    let HeaderView {
        session,
        name,
        status,
        collapsed,
        shown,
        renaming,
    } = header;
    let id = slot(&session).0 as usize;
    let drop_accent = theme.drop_accent();
    let drop_fill = theme.drop_fill();
    let bg_primary = theme.bg_primary;
    let chevron = if collapsed {
        Icon::ChevronRight
    } else {
        Icon::ChevronDown
    };
    let label: gpui::AnyElement = match &renaming {
        Some(field) => div()
            .flex_1()
            .min_w_0()
            .child(field.clone())
            .into_any_element(),
        None => div()
            .flex_1()
            .min_w_0()
            .truncate()
            .child(name.clone())
            .into_any_element(),
    };

    let new_tab = {
        let group = group.clone();
        let session = session.clone();
        button(("session-new-tab", id), theme)
            .child(Icon::Add.svg(10.0, theme.text_tertiary))
            .tooltip(|_, cx| metor_gpui::TooltipText::build("New tab".into(), cx))
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                group.update(cx, |group, cx| {
                    group.new_tab_in(&session, cx);
                });
            })
    };
    let menu = {
        let group = group.clone();
        let session = session.clone();
        button(("session-menu", id), theme)
            .child("⋯")
            .on_click(move |event, _, cx| {
                cx.stop_propagation();
                let position = event.position();
                group.update(cx, |_, cx| {
                    cx.emit(super::TileGroupEvent::InspectSession {
                        session: session.clone(),
                        position,
                    })
                });
            })
    };

    let toggle_group = group.clone();
    let toggle_session = session.clone();
    let menu_group = group.clone();
    let menu_session = session.clone();
    let reorder_session = session.clone();
    let tab_group = group.clone();
    let mut heading = div()
        .id(("session-header", id))
        .debug_selector({
            let key = session.key();
            move || format!("session-header-{key}")
        })
        .occlude()
        .flex()
        .flex_row()
        .flex_shrink_0()
        .items_center()
        .gap(px(5.0))
        .w_full()
        .h(px(CONTROL_HEIGHT))
        .mt(px(4.0))
        .px(px(4.0))
        .rounded(px(CONTROL_RADIUS))
        .border_1()
        .border_color(gpui::transparent_black())
        .cursor_pointer()
        .text_size(px(11.0))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(if shown {
            theme.text_primary
        } else {
            theme.text_secondary
        })
        .hover(move |s| s.bg(bg_primary))
        .child(chevron.svg(9.0, theme.text_tertiary));
    if let Some(status) = &status {
        heading = heading.child(Icon::Dot.svg(7.0, status_color(status, theme)));
    }
    heading
        .child(label)
        .child(new_tab)
        .child(menu)
        .drag_over::<DraggedSession>(move |s, _, _, _| s.border_color(drop_accent).bg(drop_fill))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, _, cx| {
            toggle_group.update(cx, |group, cx| group.toggle_collapsed(&toggle_session, cx));
        })
        .on_mouse_down(MouseButton::Right, move |event, _, cx| {
            cx.stop_propagation();
            let position = event.position;
            menu_group.update(cx, |_, cx| {
                cx.emit(super::TileGroupEvent::InspectSession {
                    session: menu_session.clone(),
                    position,
                })
            });
        })
        .when(renaming.is_none(), |heading| {
            heading.on_drag(
                DraggedSession {
                    session: session.clone(),
                },
                move |dragged, _, _, cx| {
                    let title = dragged.session.name(cx);
                    cx.new(|_| DragGhost {
                        title,
                        width: None,
                        closable: false,
                    })
                },
            )
        })
        .on_drop(move |dragged: &DraggedSession, _, cx| {
            reorder(&dragged.session, Some(&reorder_session), cx)
        })
        // Headings occlude the bar beneath them, so they take a tab drop
        // too.
        .on_drop(move |dragged: &super::drag::DraggedTab, _, cx| {
            super::tab_bar::drop_tab(&tab_group, dragged, cx)
        })
}

/// Move `session` to just before `before` in every list of sessions, or to
/// the end.
pub(super) fn reorder(session: &Session, before: Option<&Session>, cx: &mut App) {
    if let Some(registry) = SessionRegistry::global(cx) {
        registry.update(cx, |registry, cx| registry.reorder(session, before, cx));
    }
}

fn button(id: impl Into<gpui::ElementId>, theme: &Theme) -> gpui::Stateful<gpui::Div> {
    let border_primary = theme.border_primary;
    div()
        .id(id)
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .size(px(16.0))
        .rounded(px(3.0))
        .text_color(theme.text_tertiary)
        .hover(move |s| s.bg(border_primary))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

/// The colour a connection's dot shows in.
pub(crate) fn status_color(status: &ConnectionStatus, theme: &Theme) -> gpui::Hsla {
    match status {
        ConnectionStatus::Connected => theme.control_active,
        ConnectionStatus::Connecting | ConnectionStatus::Reconnecting => theme.text_secondary,
        ConnectionStatus::Failed(_) => theme.error_accent,
        ConnectionStatus::Disconnected => theme.text_tertiary,
    }
}

/// A heading's name, while the user retypes it. Enter or moving focus away
/// keeps the new name, and Escape the old one.
pub(crate) struct RenameField {
    session: Session,
    field: TextField,
    focus: FocusHandle,
    done: bool,
}

/// The rename is over, kept or not.
pub(super) struct RenameDone;

impl EventEmitter<RenameDone> for RenameField {}

impl RenameField {
    pub(super) fn new(session: Session, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut field = TextField::new("Session name", cx);
        let name = session.name(cx).to_string();
        field.cursor = name.len();
        field.set_text(name);
        field.mark = 0;
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        cx.on_blur(&focus, window, |this, _, cx| this.finish(true, cx))
            .detach();
        Self {
            session,
            field,
            focus,
            done: false,
        }
    }

    fn finish(&mut self, keep: bool, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.done, true) {
            return;
        }
        if keep && let Some(registry) = SessionRegistry::global(cx) {
            let name = SharedString::from(self.field.text.clone());
            registry.update(cx, |registry, cx| registry.rename(&self.session, name, cx));
        }
        cx.emit(RenameDone);
    }

    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "escape" => self.finish(false, cx),
            "enter" | "return" => self.finish(true, cx),
            _ => {
                self.field.handle_key_down(event, cx);
            }
        }
        cx.stop_propagation();
        cx.notify();
    }
}

impl TextFieldHost for RenameField {
    fn text_field(&mut self) -> Option<&mut TextField> {
        Some(&mut self.field)
    }
}

impl Render for RenameField {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        div()
            .key_context("SessionRename TextInput")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .w_full()
            .px(px(3.0))
            .rounded(px(3.0))
            .bg(theme.bg_primary)
            .font_weight(gpui::FontWeight::NORMAL)
            .child(
                self.field
                    .input_element(&self.focus, cx.entity().downgrade()),
            )
    }
}
