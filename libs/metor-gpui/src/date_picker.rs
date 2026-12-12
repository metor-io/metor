//! A month calendar for picking a day, such as a due date, drawn on a menu card under the
//! control that opened it.
//!
//! The arrows move a day or a week, Page Up and Page Down a month, Enter picks, Backspace clears
//! and Escape dismisses. Typing a date such as `2026-12-31` or `12/31` and pressing Enter picks
//! it, so keyboard users need not walk the grid.

use gpui::{
    App, Context, EventEmitter, FocusHandle, Focusable, IntoElement, KeyDownEvent, Render,
    SharedString, Window, div, prelude::*, px,
};
use jiff::civil::{Date, Weekday};
use jiff::{ToSpan, Zoned};

use crate::menu::menu_card;
use crate::{Icon, theme};

const CELL: f32 = 28.0;

/// What the date picker tells its host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DatePickerEvent {
    /// A day was picked, or the date cleared with `None`. The host closes the picker.
    Picked(Option<Date>),
    /// Escape, or a click outside.
    Dismissed,
}

/// The picker. The host creates it with the current value, focuses it and subscribes.
pub struct DatePicker {
    focus: FocusHandle,
    value: Option<Date>,
    /// The highlighted day; its month is the one shown.
    cursor: Date,
    today: Date,
    typed: String,
}

impl DatePicker {
    /// A picker showing `value`'s month, or this month when there's no value.
    pub fn new(value: Option<Date>, cx: &mut Context<Self>) -> Self {
        Self::with_today(value, Zoned::now().date(), cx)
    }

    /// As [`new`](Self::new), with `today` given, for tests.
    pub fn with_today(value: Option<Date>, today: Date, cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle(),
            value,
            cursor: value.unwrap_or(today),
            today,
            typed: String::new(),
        }
    }

    /// The highlighted day.
    pub fn cursor(&self) -> Date {
        self.cursor
    }

    fn move_by(&mut self, span: jiff::Span, cx: &mut Context<Self>) {
        if let Ok(d) = self.cursor.checked_add(span) {
            self.cursor = d;
            cx.notify();
        }
    }

    fn pick(&mut self, date: Option<Date>, cx: &mut Context<Self>) {
        self.value = date;
        cx.emit(DatePickerEvent::Picked(date));
    }

    /// `2026-12-31`, or `12/31` and `12-31` in the shown year.
    pub fn parse(&self, text: &str) -> Option<Date> {
        let text = text.trim();
        if let Ok(d) = text.parse::<Date>() {
            return Some(d);
        }
        let (m, d) = text.split_once(['/', '-'])?;
        Date::new(self.cursor.year(), m.parse().ok()?, d.parse().ok()?).ok()
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        match key {
            "left" => self.move_by((-1).days(), cx),
            "right" => self.move_by(1.days(), cx),
            "up" => self.move_by((-1).weeks(), cx),
            "down" => self.move_by(1.weeks(), cx),
            "pageup" => self.move_by((-1).months(), cx),
            "pagedown" => self.move_by(1.months(), cx),
            "home" => {
                self.cursor = self.today;
                cx.notify();
            }
            "enter" => {
                let date = if self.typed.is_empty() {
                    Some(self.cursor)
                } else {
                    self.parse(&self.typed)
                };
                self.typed.clear();
                match date {
                    Some(d) => self.pick(Some(d), cx),
                    None => cx.notify(),
                }
            }
            "backspace" if !self.typed.is_empty() => {
                self.typed.pop();
                cx.notify();
            }
            "backspace" | "delete" => self.pick(None, cx),
            "escape" => cx.emit(DatePickerEvent::Dismissed),
            _ => {
                let Some(ch) = event.keystroke.key_char.as_deref() else {
                    return;
                };
                if !ch
                    .chars()
                    .all(|c| c.is_ascii_digit() || c == '-' || c == '/')
                {
                    return;
                }
                self.typed.push_str(ch);
                cx.notify();
            }
        }
        cx.stop_propagation();
    }

    fn day(&self, date: Date, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = theme(cx);
        let in_month = date.month() == self.cursor.month();
        let chosen = self.value == Some(date);
        let cursor = self.cursor == date;
        let color = if chosen {
            theme.bg_primary
        } else if !in_month {
            theme.text_tertiary
        } else {
            theme.text_primary
        };
        div()
            .id(SharedString::from(format!("day-{date}")))
            .flex()
            .items_center()
            .justify_center()
            .size(px(CELL))
            .rounded(px(4.0))
            .text_size(px(12.0))
            .text_color(color)
            .when(chosen, |d| d.bg(theme.control_active))
            .when(cursor && !chosen, |d| d.bg(theme.selection_bg))
            .when(date == self.today && !chosen, |d| {
                d.border_1().border_color(theme.border_primary)
            })
            .cursor_pointer()
            .hover(|s| s.bg(theme.selection_bg))
            .on_click(cx.listener(move |this, _, _, cx| this.pick(Some(date), cx)))
            .child(date.day().to_string())
    }
}

/// Monday of the week holding the month's first day, so the grid starts on Monday.
fn grid_start(month: Date) -> Date {
    let first = month.first_of_month();
    let back = first.weekday().to_monday_zero_offset();
    first.checked_sub(i64::from(back).days()).unwrap_or(first)
}

impl EventEmitter<DatePickerEvent> for DatePicker {}

impl Focusable for DatePicker {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for DatePicker {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let start = grid_start(self.cursor);
        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .px(px(8.0))
            .h(px(CELL))
            .child(
                div()
                    .id("month-back")
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, _, cx| this.move_by((-1).months(), cx)))
                    .child(Icon::ChevronLeft.svg(12.0, theme.text_secondary)),
            )
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(theme.text_primary)
                    .child(self.cursor.strftime("%B %Y").to_string()),
            )
            .child(
                div()
                    .id("month-next")
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, _, cx| this.move_by(1.months(), cx)))
                    .child(Icon::ChevronRight.svg(12.0, theme.text_secondary)),
            );
        let weekdays = div().flex().flex_row().px(px(8.0)).children(
            [
                Weekday::Monday,
                Weekday::Tuesday,
                Weekday::Wednesday,
                Weekday::Thursday,
                Weekday::Friday,
                Weekday::Saturday,
                Weekday::Sunday,
            ]
            .map(|w| {
                div()
                    .flex()
                    .justify_center()
                    .w(px(CELL))
                    .text_size(px(10.0))
                    .text_color(theme.text_tertiary)
                    .child(format!("{w:?}")[..2].to_string())
            }),
        );
        let weeks = (0..6i64)
            .map(|w| {
                div().flex().flex_row().children(
                    (0..7i64)
                        .filter_map(|d| {
                            start
                                .checked_add((w * 7 + d).days())
                                .ok()
                                .map(|date| self.day(date, cx))
                        })
                        .collect::<Vec<_>>(),
                )
            })
            .collect::<Vec<_>>();
        let footer = div()
            .flex()
            .flex_row()
            .justify_between()
            .px(px(12.0))
            .py(px(6.0))
            .border_t_1()
            .border_color(theme.border_primary)
            .text_size(px(11.0))
            .text_color(theme.text_secondary)
            .child(if self.typed.is_empty() {
                div()
                    .id("today")
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, _, cx| {
                        let today = this.today;
                        this.pick(Some(today), cx);
                    }))
                    .child("Today")
            } else {
                div()
                    .id("typed")
                    .text_color(theme.text_primary)
                    .child(self.typed.clone())
            })
            .when(self.value.is_some(), |f| {
                f.child(
                    div()
                        .id("clear")
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, _, cx| this.pick(None, cx)))
                        .child("Clear"),
                )
            });
        menu_card(cx)
            .id("date-picker")
            .key_context("DatePicker")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_down_out(cx.listener(|_, _, _, cx| cx.emit(DatePickerEvent::Dismissed)))
            .occlude()
            .min_w(px(CELL * 7.0 + 16.0))
            .child(header)
            .child(weekdays)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .px(px(8.0))
                    .pb(px(4.0))
                    .children(weeks),
            )
            .child(footer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use jiff::civil::date;

    #[test]
    fn grid_starts_on_monday() {
        // 2026-12-01 is a Tuesday.
        assert_eq!(grid_start(date(2026, 12, 15)), date(2026, 11, 30));
        // 2026-06-01 is a Monday.
        assert_eq!(grid_start(date(2026, 6, 20)), date(2026, 6, 1));
    }

    #[gpui::test]
    fn moves_and_parses(cx: &mut TestAppContext) {
        let today = date(2026, 12, 12);
        let picker = cx.new(|cx| DatePicker::with_today(None, today, cx));
        picker.update(cx, |p, cx| {
            assert_eq!(p.cursor(), today);
            p.move_by(1.weeks(), cx);
            p.move_by(1.months(), cx);
            assert_eq!(p.cursor(), date(2027, 1, 19));
            assert_eq!(p.parse("2026-03-04"), Some(date(2026, 3, 4)));
            assert_eq!(p.parse("3/4"), Some(date(2027, 3, 4)));
            assert_eq!(p.parse("13/40"), None);
        });
    }
}
