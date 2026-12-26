//! A line of text turned a quarter clockwise, to read down a narrow strip.

use gpui::{
    App, Hsla, IntoElement, ParentElement, RenderOnce, SharedString, Styled, TextRun, Window, div, px, svg,
};

use crate::{BUNDLED_FAMILY, font_family};

/// How far under the line's middle its baseline sits, in ems: half a capital's height.
const BASELINE: f32 = 0.35;

/// One line of text turned a quarter clockwise, so it reads from top to bottom.
///
/// gpui doesn't turn glyphs, so this draws the line as an SVG. SVG text has no fallback fonts on
/// the web: a line with a character the UI font lacks is drawn upright instead, a letter to a
/// row, rather than losing it.
#[derive(IntoElement)]
pub struct VerticalText {
    text: SharedString,
    size: f32,
    color: Hsla,
}

impl VerticalText {
    /// Creates the line with a font `size` in pixels.
    pub fn new(text: impl Into<SharedString>, size: f32, color: Hsla) -> Self {
        Self { text: text.into(), size, color }
    }

    /// The SVG of the line, `width` across and `length` down.
    fn markup(&self, family: &str, width: f32, length: f32) -> String {
        let (size, middle, baseline) = (self.size, width / 2.0, self.size * BASELINE);
        let (text, family) = (escape(&self.text), escape(family));
        format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{length}" viewBox="0 0 {width} {length}"><text xml:space="preserve" transform="translate({middle} 0) rotate(90)" y="{baseline}" font-family="'{family}', '{BUNDLED_FAMILY}'" font-size="{size}">{text}</text></svg>"#
        )
    }
}

impl RenderOnce for VerticalText {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let family = font_family(cx);
        let font = gpui::font(family.clone());
        let system = window.text_system();
        let id = system.resolve_font(&font);
        let line = (self.size * 1.4).ceil();
        if self.text.chars().any(|c| system.advance(id, px(self.size), c).is_err()) {
            return div()
                .flex()
                .flex_col()
                .items_center()
                .text_size(px(self.size))
                .line_height(px(self.size + 2.0))
                .text_color(self.color)
                .children(self.text.chars().map(|c| div().child(c.to_string())));
        }
        let run = TextRun {
            len: self.text.len(),
            font,
            color: self.color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let shaped = system.shape_line(self.text.clone(), px(self.size), &[run], None);
        let length = f32::from(shaped.width()).ceil().max(1.0);
        let markup = self.markup(&family, line, length);
        div().flex_none().child(
            svg().data(markup.as_bytes()).block().w(px(line)).h(px(length)).text_color(self.color),
        )
    }
}

/// Escapes `text` for XML content and attributes.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markup_escapes_the_text() {
        let text = VerticalText::new("R&D <\"now\">", 12.0, gpui::black());
        let markup = text.markup("Mono", 17.0, 80.0);
        assert!(markup.contains(">R&amp;D &lt;&quot;now&quot;&gt;</text>"), "{markup}");
        assert!(markup.contains(r#"width="17" height="80""#), "{markup}");
    }
}
