//! A small find field for views that draw their own text, such as a diff or a log, where the
//! browser's find can't see: the field, the match count, previous and next, and a case toggle.
//!
//! The host searches; the bar only reports what to search for and where to go, and shows the
//! count the host gives it.

use gpui::{
    App, Context, EventEmitter, FocusHandle, Focusable, KeyDownEvent, Render, SharedString, Window,
    div, prelude::*,
};

use crate::{CONTROL_HEIGHT, CONTROL_RADIUS, Icon, TextField, TextFieldHost, theme, ui_px};

/// What a [`FindBar`] tells its host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FindEvent {
    /// The query or the case toggle changed: search again.
    Changed { query: String, case_sensitive: bool },
    /// Go to the next match: `enter` or the down button.
    Next,
    /// Go to the previous match: `shift-enter` or the up button.
    Previous,
    /// `escape` or the close button: hide the bar and return focus.
    Close,
}

/// The bar. See the [module docs](self).
pub struct FindBar {
    field: TextField,
    case_sensitive: bool,
    /// The current match, counted from 0, and how many there are.
    count: Option<(Option<usize>, usize)>,
    focus: FocusHandle,
}

impl Focusable for FindBar {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl EventEmitter<FindEvent> for FindBar {}

impl TextFieldHost for FindBar {
    fn text_field(&mut self) -> Option<&mut TextField> {
        Some(&mut self.field)
    }

    fn text_field_changed(&mut self, cx: &mut Context<Self>) {
        self.changed(cx);
    }
}

impl FindBar {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            field: TextField::new("Find", cx),
            case_sensitive: false,
            count: None,
            focus: cx.focus_handle(),
        }
    }

    pub fn query(&self) -> &str {
        &self.field.text
    }

    /// Replaces the query, selecting it all so typing replaces it, as reopening find does.
    pub fn set_query(&mut self, query: &str, cx: &mut Context<Self>) {
        self.field.set_text(query);
        self.field.mark = 0;
        self.field.cursor = self.field.text.len();
        cx.notify();
    }

    pub fn case_sensitive(&self) -> bool {
        self.case_sensitive
    }

    /// Shows `current` of `total` matches, `current` counted from 0; `None` hides the count.
    pub fn set_count(&mut self, count: Option<(Option<usize>, usize)>, cx: &mut Context<Self>) {
        self.count = count;
        cx.notify();
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        cx.emit(FindEvent::Changed {
            query: self.field.text.clone(),
            case_sensitive: self.case_sensitive,
        });
    }

    fn toggle_case(&mut self, cx: &mut Context<Self>) {
        self.case_sensitive = !self.case_sensitive;
        self.changed(cx);
        cx.notify();
    }

    fn on_key(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let shift = event.keystroke.modifiers.shift;
        match event.keystroke.key.as_str() {
            "enter" if shift => cx.emit(FindEvent::Previous),
            "enter" => cx.emit(FindEvent::Next),
            "escape" => cx.emit(FindEvent::Close),
            _ => {
                let before = self.field.text.clone();
                if !self.field.handle_key_down(event, cx) {
                    return;
                }
                if self.field.text != before {
                    self.changed(cx);
                }
                cx.notify();
            }
        }
        cx.stop_propagation();
    }

    /// The count as the bar shows it: `3/12`, `0/0` or `12` before a match is current.
    pub fn count_label(count: (Option<usize>, usize)) -> SharedString {
        match count {
            (Some(current), total) => format!("{}/{total}", current + 1).into(),
            (None, 0) => "No results".into(),
            (None, total) => total.to_string().into(),
        }
    }
}

impl Render for FindBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let hover = theme.selection_bg;
        let focused = self.focus.contains_focused(window, cx);
        let button = |id: &'static str, icon: Icon, tip: &'static str| {
            div()
                .id(id)
                .flex_none()
                .size(ui_px(CONTROL_HEIGHT - 6.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded(ui_px(CONTROL_RADIUS))
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .tooltip(move |_, cx| crate::TooltipText::build(tip.into(), cx))
                .child(icon.svg(12.0, theme.text_secondary))
        };
        let field = match focused {
            true => self
                .field
                .input_element(&self.focus, cx.entity().downgrade())
                .into_any_element(),
            false => self.field.static_element().into_any_element(),
        };
        let case = self.case_sensitive;
        div()
            .id("find-bar")
            .key_context("FindBar")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .flex()
            .flex_row()
            .items_center()
            .gap(ui_px(4.0))
            .h(ui_px(CONTROL_HEIGHT + 4.0))
            .w(ui_px(320.0))
            .pl(ui_px(8.0))
            .pr(ui_px(4.0))
            .rounded(ui_px(6.0))
            .border_1()
            .border_color(theme.border_primary)
            .bg(theme.surface_bg())
            .text_size(ui_px(12.0))
            .child(Icon::Search.svg(12.0, theme.text_tertiary))
            .child(div().flex_1().min_w_0().h(ui_px(20.0)).child(field))
            .children(self.count.map(|count| {
                div()
                    .flex_none()
                    .text_size(ui_px(11.0))
                    .text_color(theme.text_tertiary)
                    .child(Self::count_label(count))
            }))
            .child(
                div()
                    .id("find-case")
                    .flex_none()
                    .h(ui_px(CONTROL_HEIGHT - 6.0))
                    .px(ui_px(4.0))
                    .flex()
                    .items_center()
                    .rounded(ui_px(CONTROL_RADIUS))
                    .when(case, |d| d.bg(theme.selection_bg))
                    .text_color(match case {
                        true => theme.text_primary,
                        false => theme.text_tertiary,
                    })
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .tooltip(|_, cx| crate::TooltipText::build("Match case".into(), cx))
                    .child("Aa")
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_case(cx))),
            )
            .child(
                button("find-previous", Icon::ChevronUp, "Previous (⇧Enter)")
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(FindEvent::Previous))),
            )
            .child(
                button("find-next", Icon::ChevronDown, "Next (Enter)")
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(FindEvent::Next))),
            )
            .child(
                button("find-close", Icon::Close, "Close (Esc)")
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(FindEvent::Close))),
            )
            .on_click(cx.listener(|this, _, window, cx| this.focus.focus(window, cx)))
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::Arc;

    use super::*;

    #[test]
    fn the_count_reads_as_current_of_total() {
        assert_eq!(FindBar::count_label((Some(2), 12)).as_ref(), "3/12");
        assert_eq!(FindBar::count_label((None, 0)).as_ref(), "No results");
        assert_eq!(FindBar::count_label((None, 7)).as_ref(), "7");
    }

    #[gpui::test]
    fn typing_searches_and_enter_steps(cx: &mut gpui::TestAppContext) {
        let events = Rc::new(RefCell::new(Vec::new()));
        let sink = events.clone();
        let (bar, cx) = cx.add_window_view(|_, cx| {
            crate::set_theme(cx, Arc::new(crate::DARK.clone()));
            FindBar::new(cx)
        });
        cx.update(|window, cx| {
            cx.subscribe(&bar, move |_, event: &FindEvent, _| {
                sink.borrow_mut().push(event.clone())
            })
            .detach();
            let focus = bar.read(cx).focus.clone();
            focus.focus(window, cx);
        });
        cx.simulate_input("fn");
        cx.simulate_keystrokes("enter shift-enter escape");
        let events = events.borrow();
        assert!(events.contains(&FindEvent::Changed {
            query: "fn".into(),
            case_sensitive: false
        }));
        assert!(events.ends_with(&[FindEvent::Next, FindEvent::Previous, FindEvent::Close]));
    }
}
