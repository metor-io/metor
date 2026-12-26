//! Mermaid diagrams (feature `mermaid`): laid out by merman and drawn from its DrawList with
//! gpui's quads, paths and shaped text, in the theme's colors and the editor's font.
//!
//! Only the families merman draws as a DrawList are rendered: flowchart, sequence, class,
//! state and ER. A diagram of another kind, or one that doesn't parse, is an error, and its
//! source shows as code.

use std::sync::Arc;

use gpui::{App, Font, Pixels, Point, Size, TextSystem, Window};

use crate::Theme;

/// A laid-out diagram, in its own coordinates.
pub struct Diagram {
    #[cfg(feature = "mermaid")]
    list: merman::DrawList,
    /// Its intrinsic size.
    pub size: Size<Pixels>,
}

impl std::fmt::Debug for Diagram {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Diagram")
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

impl Diagram {
    /// Whether diagrams are built in: without the `mermaid` feature, Mermaid fences stay code.
    pub const ENABLED: bool = cfg!(feature = "mermaid");

    /// Lays `source` out in `theme`'s colors, measuring labels in `font` with `text_system`.
    pub fn render(
        source: &str,
        theme: &Theme,
        font: &Font,
        text_system: &Arc<TextSystem>,
    ) -> Result<Self, String> {
        imp::render(source, theme, font, text_system)
    }

    /// Draws the diagram with its top left at `origin`, scaled by `scale`, its colors' alpha
    /// multiplied by `alpha`.
    pub fn paint(
        &self,
        origin: Point<Pixels>,
        scale: f32,
        alpha: f32,
        font: &Font,
        window: &mut Window,
        cx: &mut App,
    ) {
        imp::paint(self, origin, scale, alpha, font, window, cx);
    }
}

#[cfg(feature = "mermaid")]
mod imp {
    use std::cell::RefCell;
    use std::sync::Arc;

    use gpui::{
        App, BorderStyle, Corners, Font, FontWeight, Hsla, PathBuilder, Pixels, Point, Rgba,
        SharedString, TextRun, TextSystem, Window, point, px, quad, size,
    };
    use merman::draw_list::{
        DrawBox, DrawColor, DrawGroupTransform, DrawItem, DrawPaint, DrawPath, DrawPathCommand,
        DrawTextAnchor, DrawTextBaseline, DrawTextStyle,
    };

    use super::Diagram;
    use crate::Theme;

    thread_local! {
        /// The renderer for the last theme and font, which keeps merman's engine caches warm.
        static RENDERER: RefCell<Option<(String, Arc<merman::Renderer>)>> = const { RefCell::new(None) };
    }

    /// The label size, as the editor's body text.
    const FONT_SIZE: f32 = 12.0;

    pub(super) fn render(
        source: &str,
        theme: &Theme,
        font: &Font,
        text_system: &Arc<TextSystem>,
    ) -> Result<Diagram, String> {
        let renderer = renderer(theme, font, text_system)?;
        let request = renderer
            .default_draw_list_request()
            .with_expand_markers(true);
        let list = renderer
            .render_draw_list_with(source, request, merman::OperationControl::new())
            .map_err(|e| first_line(&e.to_string()))?;
        let view = list.viewport();
        let size = size(px(view.width as f32), px(view.height as f32));
        Ok(Diagram { list, size })
    }

    fn first_line(message: &str) -> String {
        message.lines().next().unwrap_or(message).to_owned()
    }

    /// The renderer for `theme` and `font`, built once per pair.
    fn renderer(
        theme: &Theme,
        font: &Font,
        text_system: &Arc<TextSystem>,
    ) -> Result<Arc<merman::Renderer>, String> {
        let config = config(theme, font);
        let key = config.to_string();
        if let Some(renderer) = RENDERER.with_borrow(|r| {
            r.as_ref()
                .filter(|(k, _)| *k == key)
                .map(|(_, r)| r.clone())
        }) {
            return Ok(renderer);
        }
        let measure = {
            let text_system = text_system.clone();
            let regular = text_system.resolve_font(font);
            let strong = text_system.resolve_font(&Font {
                weight: FontWeight::BOLD,
                ..font.clone()
            });
            move |text: &str, style: &merman::svg::TextStyle| {
                let bold = style
                    .font_weight
                    .as_deref()
                    .is_some_and(|w| w == "bold" || w.parse::<u16>().is_ok_and(|w| w >= 600));
                let id = if bold { strong } else { regular };
                let size = px(style.font_size as f32);
                let width: f32 = text
                    .chars()
                    .map(|c| {
                        f32::from(
                            text_system
                                .advance(id, size, c)
                                .map(|a| a.width)
                                .unwrap_or_default(),
                        )
                    })
                    .sum();
                Some(width as f64)
            }
        };
        let environment = merman::SvgEnvironment::default().with_line_width_measurer(measure);
        let renderer = merman::Renderer::builder()
            .with_site_config(merman::model::MermaidConfig::from_value(config))
            .with_svg_environment(environment)
            .build()
            .map_err(|e| first_line(&e.to_string()))?;
        let renderer = Arc::new(renderer);
        RENDERER.with_borrow_mut(|r| *r = Some((key, renderer.clone())));
        Ok(renderer)
    }

    /// Mermaid's configuration for `theme`: the classic look DrawList requires, with the
    /// `base` theme's variables set from the palette, so a diagram reads as part of the page.
    fn config(theme: &Theme, font: &Font) -> serde_json::Value {
        let c = |color: Hsla| hex(color);
        let (page, card, lifted) = (theme.bg_primary, theme.bg_secondary, theme.bg_elevated);
        let (text, muted, faint) = (
            theme.text_primary,
            theme.text_secondary,
            theme.text_tertiary,
        );
        let dark = {
            let p = Rgba::from(page);
            p.r + p.g + p.b < 1.5
        };
        let variables = [
            ("background", card),
            ("primaryColor", lifted),
            ("primaryBorderColor", faint),
            ("primaryTextColor", text),
            ("secondaryColor", page),
            ("secondaryBorderColor", faint),
            ("secondaryTextColor", text),
            ("tertiaryColor", page),
            ("tertiaryBorderColor", theme.border_primary),
            ("tertiaryTextColor", text),
            ("mainBkg", lifted),
            ("nodeBorder", faint),
            ("nodeTextColor", text),
            ("textColor", text),
            ("titleColor", text),
            ("lineColor", muted),
            ("clusterBkg", page),
            ("clusterBorder", theme.border_primary),
            ("edgeLabelBackground", card),
            ("actorBkg", lifted),
            ("actorBorder", faint),
            ("actorTextColor", text),
            ("actorLineColor", faint),
            ("signalColor", muted),
            ("signalTextColor", text),
            ("labelBoxBkgColor", lifted),
            ("labelBoxBorderColor", faint),
            ("labelTextColor", text),
            ("loopTextColor", text),
            ("noteBkgColor", page),
            ("noteBorderColor", theme.border_primary),
            ("noteTextColor", text),
            ("activationBkgColor", page),
            ("activationBorderColor", faint),
            ("sequenceNumberColor", card),
            ("classText", text),
            ("labelColor", text),
            ("attributeBackgroundColorOdd", lifted),
            ("attributeBackgroundColorEven", page),
            ("errorBkgColor", theme.error_accent),
            ("errorTextColor", text),
        ];
        let mut vars: serde_json::Map<String, serde_json::Value> = variables
            .into_iter()
            .map(|(name, color)| (name.to_owned(), c(color).into()))
            .collect();
        vars.insert("darkMode".into(), dark.into());
        vars.insert("fontFamily".into(), font.family.to_string().into());
        vars.insert("fontSize".into(), format!("{FONT_SIZE}px").into());
        serde_json::json!({
            "layout": "dagre",
            "look": "classic",
            "theme": "base",
            "htmlLabels": false,
            "flowchart": { "htmlLabels": false, "curve": "linear" },
            "themeVariables": vars,
        })
    }

    fn hex(color: Hsla) -> String {
        let c = Rgba::from(color);
        let b = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        format!("#{:02x}{:02x}{:02x}", b(c.r), b(c.g), b(c.b))
    }

    /// Maps diagram coordinates to window coordinates.
    #[derive(Clone, Copy)]
    struct Frame {
        origin: Point<Pixels>,
        view: (f64, f64),
        scale: f32,
        alpha: f32,
        /// The group's affine transform: columns, then translation.
        transform: Option<([[f64; 2]; 2], [f64; 2])>,
    }

    impl Frame {
        fn at(&self, [x, y]: [f64; 2]) -> Point<Pixels> {
            let (x, y) = match self.transform {
                Some(([[a, b], [c, d]], [tx, ty])) => (a * x + c * y + tx, b * x + d * y + ty),
                None => (x, y),
            };
            point(
                self.origin.x + px(((x - self.view.0) as f32) * self.scale),
                self.origin.y + px(((y - self.view.1) as f32) * self.scale),
            )
        }

        fn len(&self, v: f64) -> Pixels {
            px(v as f32 * self.scale)
        }

        fn color(&self, c: &DrawColor) -> Hsla {
            let rgba = Rgba {
                r: (c.red / 255.0) as f32,
                g: (c.green / 255.0) as f32,
                b: (c.blue / 255.0) as f32,
                a: c.alpha as f32 * self.alpha,
            };
            rgba.into()
        }

        /// Whether the transform keeps rectangles axis-aligned.
        fn axis_aligned(&self) -> bool {
            self.transform
                .is_none_or(|([[_, b], [c, _]], _)| b == 0.0 && c == 0.0)
        }
    }

    pub(super) fn paint(
        diagram: &Diagram,
        origin: Point<Pixels>,
        scale: f32,
        alpha: f32,
        font: &Font,
        window: &mut Window,
        cx: &mut App,
    ) {
        let view = diagram.list.viewport().view_box;
        let base = Frame {
            origin,
            view: (view.x, view.y),
            scale,
            alpha,
            transform: None,
        };
        for group in diagram.list.groups() {
            let mut frame = base;
            if let Some(effects) = &group.effects {
                if let Some(DrawGroupTransform {
                    columns,
                    translation,
                }) = effects.transform
                {
                    frame.transform = Some((columns, translation));
                }
                frame.alpha *= effects.opacity.unwrap_or(1.0) as f32;
            }
            for item in &group.items {
                paint_item(item, &frame, font, window, cx);
            }
        }
    }

    fn paint_item(item: &DrawItem, frame: &Frame, font: &Font, window: &mut Window, cx: &mut App) {
        match item {
            DrawItem::Rect {
                bounds,
                radius,
                paint,
            } if frame.axis_aligned() => rect(bounds, *radius, paint, frame, window),
            DrawItem::Rect { bounds, paint, .. } => {
                let DrawBox {
                    x,
                    y,
                    width,
                    height,
                } = *bounds;
                let points = [
                    [x, y],
                    [x + width, y],
                    [x + width, y + height],
                    [x, y + height],
                ];
                polygon(&points, paint, frame, window);
            }
            DrawItem::Circle {
                center,
                radius,
                paint,
            } => ellipse(*center, [*radius, *radius], paint, frame, window),
            DrawItem::Ellipse {
                center,
                radii,
                paint,
            } => ellipse(*center, *radii, paint, frame, window),
            DrawItem::Polygon { points, paint } => polygon(points, paint, frame, window),
            DrawItem::Path(path) => draw_path(path, frame, window),
            DrawItem::WindowedPath { path, .. } => draw_path(path, frame, window),
            DrawItem::Text(t) => text(
                &t.text, t.position, t.dy, t.anchor, t.baseline, &t.style, frame, font, window, cx,
            ),
            DrawItem::TextRuns(t) => {
                for run in &t.runs {
                    text(
                        &run.text,
                        run.position,
                        run.dy,
                        t.anchor,
                        t.baseline,
                        &t.style,
                        frame,
                        font,
                        window,
                        cx,
                    );
                }
            }
        }
    }

    fn rect(bounds: &DrawBox, radius: f64, paint: &DrawPaint, frame: &Frame, window: &mut Window) {
        let DrawBox {
            x,
            y,
            width,
            height,
        } = *bounds;
        let (a, b) = (frame.at([x, y]), frame.at([x + width, y + height]));
        let mut bounds = gpui::Bounds::from_corners(a, b);
        let background = paint
            .fill
            .as_ref()
            .map(|c| frame.color(c))
            .unwrap_or_default();
        let radius = frame.len(radius);
        match &paint.stroke {
            Some(stroke) => {
                // SVG strokes straddle the edge; gpui's borders sit inside it.
                let w = frame.len(stroke.width);
                bounds = bounds.dilate(w / 2.0);
                let style = match stroke.dash {
                    Some(_) => BorderStyle::Dashed,
                    None => BorderStyle::Solid,
                };
                window.paint_quad(quad(
                    bounds,
                    Corners::all(radius + w / 2.0),
                    background,
                    w,
                    frame.color(&stroke.color),
                    style,
                ));
            }
            None => window.paint_quad(gpui::fill(bounds, background).corner_radii(radius)),
        }
    }

    fn ellipse(c: [f64; 2], r: [f64; 2], paint: &DrawPaint, frame: &Frame, window: &mut Window) {
        let build = |mut b: PathBuilder| {
            let radii = point(frame.len(r[0]), frame.len(r[1]));
            b.move_to(frame.at([c[0] + r[0], c[1]]));
            b.arc_to(radii, px(0.0), false, true, frame.at([c[0] - r[0], c[1]]));
            b.arc_to(radii, px(0.0), false, true, frame.at([c[0] + r[0], c[1]]));
            b.close();
            b
        };
        fill_and_stroke(paint, frame, window, build);
    }

    fn polygon(points: &[[f64; 2]], paint: &DrawPaint, frame: &Frame, window: &mut Window) {
        let Some((first, rest)) = points.split_first() else {
            return;
        };
        fill_and_stroke(paint, frame, window, |mut b| {
            b.move_to(frame.at(*first));
            for p in rest {
                b.line_to(frame.at(*p));
            }
            b.close();
            b
        });
    }

    fn draw_path(path: &DrawPath, frame: &Frame, window: &mut Window) {
        fill_and_stroke(&path.paint, frame, window, |mut b| {
            for command in &path.commands {
                match command {
                    DrawPathCommand::MoveTo { end } => b.move_to(frame.at(*end)),
                    DrawPathCommand::LineTo { end } => b.line_to(frame.at(*end)),
                    DrawPathCommand::QuadTo { control, end } => {
                        b.curve_to(frame.at(*end), frame.at(*control))
                    }
                    DrawPathCommand::CubicTo {
                        control1,
                        control2,
                        end,
                    } => {
                        b.cubic_bezier_to(frame.at(*end), frame.at(*control1), frame.at(*control2))
                    }
                    DrawPathCommand::ArcTo {
                        radii,
                        x_axis_rotation_deg,
                        large_arc,
                        clockwise,
                        end,
                    } => b.arc_to(
                        point(frame.len(radii[0]), frame.len(radii[1])),
                        px(*x_axis_rotation_deg as f32),
                        *large_arc,
                        *clockwise,
                        frame.at(*end),
                    ),
                    DrawPathCommand::Close => b.close(),
                }
            }
            b
        });
    }

    /// Fills and then strokes the path `build` makes, as SVG paints it.
    fn fill_and_stroke(
        paint: &DrawPaint,
        frame: &Frame,
        window: &mut Window,
        build: impl Fn(PathBuilder) -> PathBuilder,
    ) {
        if let Some(fill) = &paint.fill
            && let Ok(path) = build(PathBuilder::fill()).build()
        {
            window.paint_path(path, frame.color(fill));
        }
        if let Some(stroke) = &paint.stroke {
            let mut b = PathBuilder::stroke(frame.len(stroke.width));
            if let Some([on, off]) = stroke.dash {
                b = b.dash_array(&[frame.len(on), frame.len(off)]);
            }
            if let Ok(path) = build(b).build() {
                window.paint_path(path, frame.color(&stroke.color));
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn text(
        text: &str,
        position: [f64; 2],
        dy: f64,
        anchor: DrawTextAnchor,
        baseline: DrawTextBaseline,
        style: &DrawTextStyle,
        frame: &Frame,
        font: &Font,
        window: &mut Window,
        cx: &mut App,
    ) {
        if text.trim().is_empty() {
            return;
        }
        let mut font = font.clone();
        if style.weight.is_some_and(|w| w >= 600) {
            font.weight = FontWeight::BOLD;
        }
        let size = frame.len(style.size);
        let run = TextRun {
            len: text.len(),
            font,
            color: frame.color(&style.fill),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let line = window.text_system().shape_line(
            SharedString::from(text.to_owned()),
            size,
            &[run],
            None,
        );
        let at = frame.at([position[0], position[1] + dy]);
        let x = match anchor {
            DrawTextAnchor::Start => at.x,
            DrawTextAnchor::Middle => at.x - line.width / 2.0,
            DrawTextAnchor::End => at.x - line.width,
        };
        let (ascent, descent) = (line.ascent, line.descent);
        // Painted with a line height of ascent plus descent, the baseline sits at the top plus
        // the ascent.
        let top = match baseline {
            DrawTextBaseline::Alphabetic => at.y - ascent,
            DrawTextBaseline::Central | DrawTextBaseline::Middle => at.y - (ascent + descent) / 2.0,
        };
        let _ = line.paint(
            point(x, top),
            ascent + descent,
            gpui::TextAlign::Left,
            None,
            window,
            cx,
        );
    }
}

#[cfg(not(feature = "mermaid"))]
mod imp {
    use std::sync::Arc;

    use gpui::{App, Font, Pixels, Point, TextSystem, Window};

    use super::Diagram;
    use crate::Theme;

    pub(super) fn render(
        _source: &str,
        _theme: &Theme,
        _font: &Font,
        _text_system: &Arc<TextSystem>,
    ) -> Result<Diagram, String> {
        Err("diagrams aren't built in".to_owned())
    }

    pub(super) fn paint(
        _diagram: &Diagram,
        _origin: Point<Pixels>,
        _scale: f32,
        _alpha: f32,
        _font: &Font,
        _window: &mut Window,
        _cx: &mut App,
    ) {
    }
}
