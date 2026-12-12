//! A filtered list of choices with a search field: the one widget behind status and label
//! pickers, menus that search, and the command palette.
//!
//! The host owns the items and where the picker is drawn. Anchored under a control, it is a
//! picker; centered over a scrim through [`Palette`], it is a command palette. Typing filters
//! the items fuzzily, keeping sections in their order and ranking within each. The host hears
//! what happened through [`PickerEvent`], and can replace the items at any time, such as when
//! search results arrive for the query typed so far.

use std::ops::Range;

use gpui::{
    App, Context, EventEmitter, FocusHandle, Focusable, Hsla, IntoElement, KeyDownEvent, Render,
    SharedString, StyledText, UniformListScrollHandle, Window, div, prelude::*, px, uniform_list,
};

use crate::fuzzy::FuzzyMatch;
use crate::menu::{MENU_RADIUS, menu_card};
use crate::row::{LABEL_SIZE, ROW_HEIGHT, row_base};
use crate::{Avatar, Icon, TextField, TextFieldHost, Theme, theme};

/// The most rows shown before the list scrolls.
const VISIBLE_ROWS: usize = 10;

/// What leads a picker row.
#[derive(Clone, Debug, PartialEq)]
pub enum Leading {
    Icon(Icon, Hsla),
    /// A filled dot, such as a label's color.
    Swatch(Hsla),
    /// A user's avatar, drawn 16 pixels across.
    Avatar(Avatar),
}

/// One choice.
#[derive(Clone, Debug, PartialEq)]
pub struct PickerItem {
    /// What [`PickerEvent`]s name the item by. Unique within the picker.
    pub id: SharedString,
    pub label: SharedString,
    /// Items with the same section are grouped under it, sections in order of first appearance.
    pub section: Option<SharedString>,
    pub leading: Option<Leading>,
    /// Trailing text, such as a shortcut or a count.
    pub hint: Option<SharedString>,
    /// Shown with a check; in a multiple-choice picker, whether it's chosen.
    pub checked: bool,
}

impl PickerItem {
    /// An item labelled `label`, known as `id`.
    pub fn new(id: impl Into<SharedString>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            section: None,
            leading: None,
            hint: None,
            checked: false,
        }
    }

    #[must_use]
    pub fn section(mut self, section: impl Into<SharedString>) -> Self {
        self.section = Some(section.into());
        self
    }

    #[must_use]
    pub fn leading(mut self, leading: Leading) -> Self {
        self.leading = Some(leading);
        self
    }

    #[must_use]
    pub fn hint(mut self, hint: impl Into<SharedString>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    #[must_use]
    pub fn checked(mut self, checked: bool) -> Self {
        self.checked = checked;
        self
    }
}

/// What the picker tells its host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PickerEvent {
    /// An item was chosen in a single-choice picker. The host closes it.
    Picked(SharedString),
    /// An item was checked or unchecked in a multiple-choice picker, which stays open.
    Toggled { id: SharedString, checked: bool },
    /// The query changed, for hosts that look items up as the user types.
    QueryChanged(SharedString),
    /// Escape, or a click outside. The host closes it.
    Dismissed,
}

/// One rendered line: a section heading or an item with its match.
#[derive(Clone, Debug, PartialEq)]
enum Line {
    Section(SharedString),
    Item(usize, FuzzyMatch),
}

/// The picker. Create it with [`Picker::new`] inside `cx.new`, focus it, and subscribe to its
/// [`PickerEvent`]s.
pub struct Picker {
    field: TextField,
    focus: FocusHandle,
    items: Vec<PickerItem>,
    multi: bool,
    loading: bool,
    empty: SharedString,
    lines: Vec<Line>,
    /// Index into `lines` of the highlighted item, if any item is shown.
    selected: Option<usize>,
    scroll: UniformListScrollHandle,
    width: f32,
}

impl Picker {
    /// A single-choice picker over `items` with `placeholder` in its field.
    pub fn new(
        placeholder: impl Into<String>,
        items: Vec<PickerItem>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut picker = Self {
            field: TextField::new(placeholder, cx),
            focus: cx.focus_handle(),
            items,
            multi: false,
            loading: false,
            empty: "No matches".into(),
            lines: Vec::new(),
            selected: None,
            scroll: UniformListScrollHandle::new(),
            width: 280.0,
        };
        picker.refilter();
        picker
    }

    /// Lets several items be checked; Enter and clicks toggle instead of choosing.
    #[must_use]
    pub fn multiple(mut self) -> Self {
        self.multi = true;
        self
    }

    /// The card's width in pixels.
    #[must_use]
    pub fn width(mut self, width: f32) -> Self {
        self.width = width;
        self
    }

    /// The text shown when nothing matches.
    #[must_use]
    pub fn empty_text(mut self, text: impl Into<SharedString>) -> Self {
        self.empty = text.into();
        self
    }

    /// Replaces the items, keeping the query and, where it's still shown, the highlighted item.
    pub fn set_items(&mut self, items: Vec<PickerItem>, cx: &mut Context<Self>) {
        let keep = self.selected_item().map(|i| i.id.clone());
        self.items = items;
        self.refilter();
        if let Some(id) = keep
            && let Some(at) = self
                .lines
                .iter()
                .position(|l| matches!(l, Line::Item(i, _) if self.items[*i].id == id))
        {
            self.selected = Some(at);
        }
        cx.notify();
    }

    /// Shows a "Searching…" row under the items while a lookup is running.
    pub fn set_loading(&mut self, loading: bool, cx: &mut Context<Self>) {
        self.loading = loading;
        cx.notify();
    }

    /// The text typed so far.
    pub fn query(&self) -> &str {
        &self.field.text
    }

    /// The items, as last set, with their checks.
    pub fn items(&self) -> &[PickerItem] {
        &self.items
    }

    /// The highlighted item.
    pub fn selected_item(&self) -> Option<&PickerItem> {
        match self.lines.get(self.selected?)? {
            Line::Item(i, _) => self.items.get(*i),
            Line::Section(_) => None,
        }
    }

    fn refilter(&mut self) {
        let query = self.field.text.clone();
        let mut sections: Vec<Option<SharedString>> = Vec::new();
        for item in &self.items {
            if !sections.contains(&item.section) {
                sections.push(item.section.clone());
            }
        }
        let mut lines = Vec::new();
        for section in sections {
            let mut hits: Vec<(usize, FuzzyMatch)> = self
                .items
                .iter()
                .enumerate()
                .filter(|(_, item)| item.section == section)
                .filter_map(|(i, item)| FuzzyMatch::new(&query, &item.label).map(|m| (i, m)))
                .collect();
            if hits.is_empty() {
                continue;
            }
            // Stable, so equal scores keep the host's order.
            hits.sort_by_key(|h| std::cmp::Reverse(h.1.score));
            if let Some(s) = section {
                lines.push(Line::Section(s));
            }
            lines.extend(hits.into_iter().map(|(i, m)| Line::Item(i, m)));
        }
        self.lines = lines;
        self.selected = self.lines.iter().position(|l| matches!(l, Line::Item(..)));
        self.scroll.scroll_to_item(0, gpui::ScrollStrategy::Top);
    }

    /// Moves the highlight by `delta` items, skipping headings and stopping at the ends.
    fn step(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(from) = self.selected else { return };
        let items: Vec<usize> = (0..self.lines.len())
            .filter(|&i| matches!(self.lines[i], Line::Item(..)))
            .collect();
        let Some(at) = items.iter().position(|&i| i == from) else {
            return;
        };
        let to = at.saturating_add_signed(delta).min(items.len() - 1);
        self.selected = Some(items[to]);
        self.scroll
            .scroll_to_item(items[to], gpui::ScrollStrategy::Nearest);
        cx.notify();
    }

    fn choose(&mut self, line: usize, cx: &mut Context<Self>) {
        let Some(Line::Item(i, _)) = self.lines.get(line) else {
            return;
        };
        let i = *i;
        self.selected = Some(line);
        if self.multi {
            let item = &mut self.items[i];
            item.checked = !item.checked;
            cx.emit(PickerEvent::Toggled {
                id: item.id.clone(),
                checked: item.checked,
            });
        } else {
            cx.emit(PickerEvent::Picked(self.items[i].id.clone()));
        }
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let ks = &event.keystroke;
        let ctrl = ks.modifiers.control;
        match ks.key.as_str() {
            "up" => self.step(-1, cx),
            "down" => self.step(1, cx),
            "p" if ctrl => self.step(-1, cx),
            "n" if ctrl => self.step(1, cx),
            "pageup" => self.step(-(VISIBLE_ROWS as isize), cx),
            "pagedown" => self.step(VISIBLE_ROWS as isize, cx),
            "enter" => {
                if let Some(line) = self.selected {
                    self.choose(line, cx);
                }
            }
            "escape" => cx.emit(PickerEvent::Dismissed),
            _ => {
                let before = self.field.text.clone();
                if !self.field.handle_key_down(event, cx) {
                    return;
                }
                if self.field.text != before {
                    self.text_field_changed(cx);
                }
                cx.notify();
            }
        }
        cx.stop_propagation();
    }

    fn render_line(&self, ix: usize, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = theme(cx);
        match &self.lines[ix] {
            Line::Section(s) => div()
                .flex()
                .items_end()
                .h(px(ROW_HEIGHT))
                .px(px(12.0))
                .pb(px(4.0))
                .text_size(px(11.0))
                .text_color(theme.text_tertiary)
                .child(s.clone())
                .into_any_element(),
            Line::Item(i, m) => {
                let item = &self.items[*i];
                let label = StyledText::new(item.label.clone()).with_highlights(highlights(
                    &item.label,
                    &m.positions,
                    &theme,
                ));
                row_base(ix, self.selected == Some(ix), cx)
                    .on_click(cx.listener(move |this, _, _, cx| this.choose(ix, cx)))
                    .child(
                        div()
                            .relative()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .min_w_0()
                            .when_some(item.leading.clone(), |row, leading| {
                                row.child(leading_element(leading, &theme))
                            })
                            .child(
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_size(LABEL_SIZE)
                                    .text_color(theme.text_primary)
                                    .child(label),
                            ),
                    )
                    .child(
                        div()
                            .relative()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(8.0))
                            .when_some(item.hint.clone(), |row, hint| {
                                row.child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(theme.text_tertiary)
                                        .child(hint),
                                )
                            })
                            .when(item.checked, |row| {
                                row.child(Icon::Check.svg(12.0, theme.text_secondary))
                            }),
                    )
                    .into_any_element()
            }
        }
    }
}

/// The matched characters of `label`, drawn in the primary text color and underlined.
fn highlights(
    label: &str,
    positions: &[usize],
    theme: &Theme,
) -> Vec<(Range<usize>, gpui::HighlightStyle)> {
    let style = gpui::HighlightStyle {
        color: Some(theme.control_active),
        ..Default::default()
    };
    positions
        .iter()
        .map(|&p| {
            let end = label[p..].chars().next().map_or(p, |c| p + c.len_utf8());
            (p..end, style)
        })
        .collect()
}

fn leading_element(leading: Leading, theme: &Theme) -> gpui::AnyElement {
    match leading {
        Leading::Icon(icon, color) => icon.svg(14.0, color).into_any_element(),
        Leading::Swatch(color) => div()
            .size(px(10.0))
            .rounded_full()
            .bg(color)
            .border_1()
            .border_color(Theme::dim(theme.text_primary, 0.2))
            .into_any_element(),
        Leading::Avatar(avatar) => avatar.size(16.0).into_any_element(),
    }
}

impl TextFieldHost for Picker {
    fn text_field(&mut self) -> Option<&mut TextField> {
        Some(&mut self.field)
    }

    fn text_field_changed(&mut self, cx: &mut Context<Self>) {
        self.refilter();
        cx.emit(PickerEvent::QueryChanged(self.field.text.clone().into()));
    }
}

impl EventEmitter<PickerEvent> for Picker {}

impl Focusable for Picker {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Picker {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let count = self.lines.len();
        let shown = count.clamp(1, VISIBLE_ROWS);
        let list = if count == 0 {
            div()
                .flex()
                .items_center()
                .h(px(ROW_HEIGHT))
                .px(px(12.0))
                .text_size(LABEL_SIZE)
                .text_color(theme.text_tertiary)
                .child(if self.loading {
                    SharedString::from("Searching…")
                } else {
                    self.empty.clone()
                })
                .into_any_element()
        } else {
            uniform_list(
                "picker-lines",
                count,
                cx.processor(|this: &mut Self, range: Range<usize>, _window, cx| {
                    range.map(|ix| this.render_line(ix, cx)).collect::<Vec<_>>()
                }),
            )
            .track_scroll(&self.scroll)
            .h(px(ROW_HEIGHT * shown as f32))
            .into_any_element()
        };
        menu_card(cx)
            .id("picker")
            .key_context("Picker")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_down_out(cx.listener(|_, _, _, cx| cx.emit(PickerEvent::Dismissed)))
            .occlude()
            .w(px(self.width))
            .rounded(px(MENU_RADIUS))
            .child(
                div()
                    .px(px(12.0))
                    .py(px(6.0))
                    .border_b_1()
                    .border_color(theme.border_primary)
                    .child(
                        self.field
                            .input_element(&self.focus, cx.entity().downgrade()),
                    ),
            )
            .child(div().py(px(2.0)).child(list))
            .when(self.loading && count > 0, |card| {
                card.child(
                    div()
                        .px(px(12.0))
                        .pb(px(6.0))
                        .text_size(px(11.0))
                        .text_color(theme.text_tertiary)
                        .child("Searching…"),
                )
            })
    }
}

/// A picker as a command palette: centered near the top of its parent over a scrim. Render
/// it as the last child of a `relative()` root, as [`Modal`](crate::Modal).
#[derive(IntoElement)]
pub struct Palette {
    picker: gpui::Entity<Picker>,
}

impl Palette {
    pub fn new(picker: gpui::Entity<Picker>) -> Self {
        Self { picker }
    }
}

impl RenderOnce for Palette {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let top = f32::from(window.viewport_size().height) * 0.15;
        div()
            .id("palette-scrim")
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .flex_col()
            .items_center()
            .pt(px(top))
            .bg(theme(cx).scrim())
            .child(self.picker)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;

    fn items() -> Vec<PickerItem> {
        vec![
            PickerItem::new("todo", "Todo").section("Status"),
            PickerItem::new("doing", "In Progress").section("Status"),
            PickerItem::new("issues", "Go to issues").section("Navigate"),
            PickerItem::new("done", "Done").section("Status"),
        ]
    }

    fn picker(cx: &mut TestAppContext) -> gpui::Entity<Picker> {
        cx.update(|cx| crate::install_themes(cx, Vec::new(), None));
        cx.new(|cx| Picker::new("Search", items(), cx))
    }

    fn shown(p: &Picker) -> Vec<String> {
        p.lines
            .iter()
            .map(|l| match l {
                Line::Section(s) => format!("# {s}"),
                Line::Item(i, _) => p.items[*i].id.to_string(),
            })
            .collect()
    }

    #[gpui::test]
    fn filters_keep_sections_and_rank_within_them(cx: &mut TestAppContext) {
        let picker = picker(cx);
        picker.update(cx, |p, cx| {
            assert_eq!(
                shown(p),
                ["# Status", "todo", "doing", "done", "# Navigate", "issues"]
            );
            assert_eq!(p.selected_item().unwrap().id.as_ref(), "todo");
            p.field.set_text("do");
            p.text_field_changed(cx);
            // "Done" starts with the query; "Todo" only contains it.
            assert_eq!(shown(p), ["# Status", "done", "todo"]);
            p.field.set_text("gi");
            p.text_field_changed(cx);
            assert_eq!(shown(p), ["# Navigate", "issues"]);
        });
    }

    #[gpui::test]
    fn keys_move_and_choose(cx: &mut TestAppContext) {
        let picker = picker(cx);
        let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let seen = events.clone();
        cx.update(|cx| {
            cx.subscribe(&picker, move |_, e: &PickerEvent, _| {
                seen.borrow_mut().push(e.clone())
            })
            .detach();
        });
        picker.update(cx, |p, cx| {
            p.step(1, cx);
            p.step(1, cx);
            // Past the section heading to the next section's item, then stopping at the end.
            p.step(1, cx);
            p.step(5, cx);
            assert_eq!(p.selected_item().unwrap().id.as_ref(), "issues");
            p.step(-1, cx);
            let line = p.selected.unwrap();
            p.choose(line, cx);
        });
        cx.run_until_parked();
        assert_eq!(
            events.borrow().as_slice(),
            [PickerEvent::Picked("done".into())]
        );
    }

    #[gpui::test]
    fn multiple_toggles_and_keeps_highlight_across_new_items(cx: &mut TestAppContext) {
        let picker = picker(cx);
        picker.update(cx, |p, _| p.multi = true);
        picker.update(cx, |p, cx| {
            p.step(1, cx);
            let line = p.selected.unwrap();
            p.choose(line, cx);
            assert!(p.items()[1].checked);
            p.choose(line, cx);
            assert!(!p.items()[1].checked);
            let mut more = items();
            more.insert(0, PickerItem::new("new", "Backlog").section("Status"));
            p.set_items(more, cx);
            assert_eq!(p.selected_item().unwrap().id.as_ref(), "doing");
        });
    }
}
