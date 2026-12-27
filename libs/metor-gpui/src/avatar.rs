//! A user's avatar: their picture when it loads, and otherwise their initials on a color picked
//! from their name, so the same person always looks the same before the picture arrives. It is a
//! rounded square, like the state badges, rather than a circle.

use gpui::{
    App, Hsla, IntoElement, RenderOnce, SharedString, SharedUri, StyledImage, Window, div, img,
    prelude::*, px,
};

use crate::theme;

/// An avatar for `name`, such as a GitHub login.
#[derive(Clone, Debug, PartialEq, IntoElement)]
pub struct Avatar {
    name: SharedString,
    url: Option<SharedUri>,
    color: Option<Hsla>,
    size: f32,
}

impl Avatar {
    /// Initials for `name`, 20 pixels across.
    pub fn new(name: impl Into<SharedString>) -> Self {
        Self {
            name: name.into(),
            url: None,
            color: None,
            size: 20.0,
        }
    }

    /// The picture to show over the initials once it loads.
    #[must_use]
    pub fn url(mut self, url: impl Into<SharedUri>) -> Self {
        self.url = Some(url.into());
        self
    }

    /// The color behind the initials, in place of the one `name` gets.
    #[must_use]
    pub fn color(mut self, color: Hsla) -> Self {
        self.color = Some(color);
        self
    }

    /// The width and height in pixels.
    #[must_use]
    pub fn size(mut self, size: f32) -> Self {
        self.size = size;
        self
    }

    /// Up to two letters: the starts of the first two words, or the first two letters of one.
    pub fn initials(&self) -> String {
        let words: Vec<&str> = self
            .name
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .collect();
        let letters: String = match words.as_slice() {
            [] => "?".into(),
            [one] => one.chars().take(2).collect(),
            [a, b, ..] => a.chars().take(1).chain(b.chars().take(1)).collect(),
        };
        letters.to_uppercase()
    }

    /// Which of the theme's line colors `name` gets: FNV-1a, so it's stable across builds.
    fn color_index(&self) -> usize {
        let hash = self
            .name
            .to_lowercase()
            .bytes()
            .fold(0x811c_9dc5_u32, |h, b| {
                (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
            });
        hash as usize % 8
    }
}

impl RenderOnce for Avatar {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = theme(cx);
        let size = px(self.size);
        // The control radius on a 20px avatar, scaled with it.
        let radius = px(self.size * 0.2);
        let color = self
            .color
            .unwrap_or_else(|| theme.line_colors[self.color_index()]);
        let initials = div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            // Initials are capitals, which the font sits a little up and left of the line's middle:
            // half a pixel down and right on a 20px avatar centers them.
            .pl(px(self.size * 0.05))
            .pt(px(self.size * 0.05))
            .rounded(radius)
            .bg(color)
            .text_size(px((self.size * 0.42).max(8.0)))
            .text_color(theme.bg_primary)
            .child(self.initials());
        div()
            .relative()
            .flex_none()
            .size(size)
            .rounded(radius)
            .overflow_hidden()
            .child(initials)
            .when_some(self.url, |el, url| {
                el.child(
                    img(url)
                        .absolute()
                        .inset_0()
                        .size(size)
                        .rounded(radius)
                        .with_fallback(|| div().into_any_element()),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initials_and_colors_are_stable() {
        assert_eq!(Avatar::new("sphw").initials(), "SP");
        assert_eq!(Avatar::new("Ada Lovelace").initials(), "AL");
        assert_eq!(Avatar::new("dependabot[bot]").initials(), "DB");
        assert_eq!(Avatar::new("").initials(), "?");
        assert_eq!(
            Avatar::new("Alice").color_index(),
            Avatar::new("alice").color_index()
        );
    }
}
