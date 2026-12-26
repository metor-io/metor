//! Short opacity and height transitions whose lifetime follows their owning view.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::rc::Rc;
use std::time::Duration;

use gpui::{AnyElement, App, IntoElement, Pixels, SharedString, Window, canvas, div, prelude::*};
use web_time::Instant;

use crate::UiSettings;

/// Whether decorative fades run or UI state is shown immediately.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum MotionPreference {
    #[default]
    Full,
    Reduced,
}

pub const PALETTE_ENTER: Duration = Duration::from_millis(120);
pub const PALETTE_EXIT: Duration = Duration::from_millis(80);
pub const MENU_ENTER: Duration = Duration::from_millis(70);
pub const MENU_EXIT: Duration = Duration::from_millis(90);
pub const TRANSIENT_ENTER: Duration = Duration::from_millis(100);
/// A page sliding in as it is entered or returned to.
pub const PAGE_TURN: Duration = Duration::from_millis(140);

/// Emitted when an overlay's visual can be released, after logical dismissal.
pub struct Closed;

/// Whether fades run under the current [`UiSettings`].
pub fn enabled(cx: &App) -> bool {
    cx.try_global::<UiSettings>()
        .is_none_or(|settings| settings.motion != MotionPreference::Reduced)
}

/// Change the motion preference and redraw every window under it.
pub fn set_preference(preference: MotionPreference, cx: &mut App) {
    cx.default_global::<UiSettings>().motion = preference;
    cx.refresh_windows();
}

/// Retains opacity across renders and samples a new target from the current value.
pub struct Fade {
    from: f32,
    target: f32,
    started: Option<Instant>,
    duration: Duration,
}

impl Fade {
    pub fn settled(opacity: f32) -> Self {
        Self {
            from: opacity,
            target: opacity,
            started: None,
            duration: Duration::ZERO,
        }
    }

    pub fn entrance(duration: Duration) -> Self {
        Self {
            from: 0.0,
            target: 1.0,
            started: None,
            duration,
        }
    }

    fn sample(&self, now: Instant) -> f32 {
        if self.duration.is_zero() {
            return self.target;
        }
        let Some(started) = self.started else {
            return self.from;
        };
        let progress = (now.saturating_duration_since(started).as_secs_f32()
            / self.duration.as_secs_f32())
        .min(1.0);
        if progress >= 1.0 {
            return self.target;
        }
        let eased = if self.target > self.from {
            1.0 - (1.0 - progress).powi(3)
        } else {
            progress
        };
        self.from + (self.target - self.from) * eased
    }

    pub fn finish(&mut self) {
        self.from = self.target;
        self.duration = Duration::ZERO;
    }

    pub fn exit(&mut self, duration: Duration) {
        self.retarget(0.0, duration, Instant::now());
    }

    pub fn enter(&mut self, duration: Duration) {
        self.retarget(1.0, duration, Instant::now());
    }

    fn retarget(&mut self, target: f32, duration: Duration, now: Instant) {
        self.from = self.sample(now);
        self.target = target;
        self.started = Some(now);
        self.duration = if self.from == target {
            Duration::ZERO
        } else {
            duration
        };
    }

    pub fn opacity(&mut self, window: &Window, cx: &App) -> f32 {
        let now = Instant::now();
        self.started.get_or_insert(now);
        if !enabled(cx) {
            self.finish();
        }
        let opacity = self.sample(now);
        if opacity != self.target {
            window.request_animation_frame();
        }
        opacity
    }
}

/// A collapsible section sliding open or shut.
pub const SECTION_SLIDE: Duration = Duration::from_millis(140);

/// A collapsible section's openness, eased so the section slides down as it opens and up as
/// it closes.
///
/// The section keeps its content's height from the last frame it was laid out, so the owner
/// renders the content while it is [`visible`](Self::visible), including while it closes.
pub struct Reveal {
    fade: Fade,
    open: bool,
    /// The content's height at its last layout.
    height: Rc<Cell<Pixels>>,
}

impl Reveal {
    /// A section that starts open, without sliding.
    pub fn open() -> Self {
        Self {
            fade: Fade::settled(1.0),
            open: true,
            height: Rc::default(),
        }
    }

    /// A section that starts shut.
    pub fn closed() -> Self {
        Self {
            fade: Fade::settled(0.0),
            open: false,
            height: Rc::default(),
        }
    }

    /// A section that slides open as it first appears.
    pub fn opening() -> Self {
        Self {
            fade: Fade::entrance(SECTION_SLIDE),
            open: true,
            height: Rc::default(),
        }
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Slides the section open or shut, from wherever it is now.
    pub fn set_open(&mut self, open: bool) {
        if open == self.open {
            return;
        }
        self.open = open;
        if open {
            self.fade.enter(SECTION_SLIDE);
        } else {
            self.fade.exit(SECTION_SLIDE);
        }
    }

    /// Whether any of the section shows: it is open or still closing.
    pub fn visible(&self) -> bool {
        self.open || self.fade.sample(Instant::now()) > 0.0
    }

    /// `content` clipped to the part of its height the section has slid open, or `None` once
    /// it is shut.
    pub fn render(
        &mut self,
        content: impl IntoElement,
        window: &Window,
        cx: &App,
    ) -> Option<AnyElement> {
        let amount = self.fade.opacity(window, cx);
        if amount == 0.0 && !self.open {
            return None;
        }
        let height = self.height.clone();
        let measure = canvas(
            move |bounds, _, _| height.set(bounds.size.height),
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();
        if amount >= 1.0 {
            return Some(
                div()
                    .flex_none()
                    .relative()
                    .child(content)
                    .child(measure)
                    .into_any_element(),
            );
        }
        // While sliding, the content lays out at its natural height out of flow and the
        // section shows the top of it.
        Some(
            div()
                .flex_none()
                .relative()
                .overflow_hidden()
                .h(self.height.get() * amount)
                .opacity(amount)
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .w_full()
                        .child(content)
                        .child(measure),
                )
                .into_any_element(),
        )
    }
}

/// How long rows take to slide to their places after rows above them are shown or hidden.
pub const ROW_SLIDE: Duration = SECTION_SLIDE;

/// The furthest a row slides, in rows: one moving further starts this far from its place, so
/// it doesn't streak across the whole list.
const SLIDE_REACH: f32 = 20.0;

/// Rows of a list sliding from their old places to their new ones as a part of it folds or
/// unfolds.
///
/// The owner hands the rows' keys before and after the change to [`start`](Self::start), calls
/// [`tick`](Self::tick) once a frame, and draws each row [`offset`](Self::offset) rows from its
/// place at [`opacity`](Self::opacity). Rows that weren't there before start tucked under the
/// row above them and fade in, so an unfolding section opens out of its header; a folding one
/// closes as the rows below slide up over the gap.
pub struct Slide<K> {
    /// How far each moving row starts from its new place, in rows.
    from: HashMap<K, f32>,
    /// The rows that weren't shown before.
    fresh: HashSet<K>,
    started: Option<Instant>,
    /// The eased progress at the last [`tick`](Self::tick), from 0 to 1.
    progress: f32,
    /// The largest start distance, in rows.
    reach: f32,
}

impl<K> Default for Slide<K> {
    fn default() -> Self {
        Self {
            from: HashMap::new(),
            fresh: HashSet::new(),
            started: None,
            progress: 1.0,
            reach: 0.0,
        }
    }
}

impl<K: Hash + Eq + Clone> Slide<K> {
    /// Slides the rows from their order in `before` to their order in `after`, starting from
    /// wherever a slide already under way has them.
    pub fn start(&mut self, before: &[K], after: &[K]) {
        if before == after {
            return;
        }
        let old: HashMap<&K, usize> = before.iter().enumerate().map(|(i, k)| (k, i)).collect();
        let mut from = HashMap::new();
        let mut fresh = HashSet::new();
        let mut run = 0.0;
        for (i, k) in after.iter().enumerate() {
            let start = match old.get(k) {
                Some(&o) => {
                    run = 0.0;
                    (o as f32 + self.offset(k) - i as f32).clamp(-SLIDE_REACH, SLIDE_REACH)
                }
                None => {
                    run += 1.0;
                    fresh.insert(k.clone());
                    -run
                }
            };
            if start != 0.0 {
                from.insert(k.clone(), start);
            }
        }
        if from.is_empty() && fresh.is_empty() {
            *self = Self::default();
            return;
        }
        self.reach = from.values().fold(0.0, |m: f32, d| m.max(d.abs()));
        self.from = from;
        self.fresh = fresh;
        self.started = Some(Instant::now());
        self.progress = 0.0;
    }

    /// Whether going from `before` to `after` replaces most of the rows, as a new query or a
    /// first layout does. Such a change reads better shown at once than slid.
    pub fn replaces_most(before: &[K], after: &[K]) -> bool {
        let old: HashSet<&K> = before.iter().collect();
        let kept = after.iter().filter(|k| old.contains(k)).count();
        kept * 2 < before.len().max(after.len())
    }

    /// Whether a slide is under way.
    pub fn running(&self) -> bool {
        self.started.is_some()
    }

    /// Advances the slide to now, asking for another frame while it runs. Returns whether it
    /// is still running.
    pub fn tick(&mut self, window: &Window, cx: &App) -> bool {
        let Some(started) = self.started else {
            return false;
        };
        let t = started.elapsed().as_secs_f32() / ROW_SLIDE.as_secs_f32();
        if t >= 1.0 || !enabled(cx) {
            *self = Self::default();
            return false;
        }
        self.progress = 1.0 - (1.0 - t).powi(3);
        window.request_animation_frame();
        true
    }

    /// How far `key`'s row is from its place now, in rows: positive while it is below it.
    pub fn offset(&self, key: &K) -> f32 {
        self.from
            .get(key)
            .map_or(0.0, |d| d * (1.0 - self.progress))
    }

    /// The opacity of `key`'s row now: rows new to the list fade in. They start in a pile under
    /// their header, so they stay faint until they have nearly spread to their places.
    pub fn opacity(&self, key: &K) -> f32 {
        if self.fresh.contains(key) {
            self.progress.powi(4)
        } else {
            1.0
        }
    }

    /// The most rows any row is from its place now, so the owner draws rows sliding in from
    /// outside the range it would show.
    pub fn reach(&self) -> usize {
        (self.reach * (1.0 - self.progress)).ceil() as usize
    }
}

/// Spans easing to new values as they change, such as a timeline's bars when their dates do.
///
/// The owner notes each shown span's target once a frame with [`track`](Self::track), then
/// draws it at [`value`](Self::value). A span that changes eases from wherever it was drawn;
/// one that comes into view, or changes while the owner says it is held, takes its value at
/// once.
pub struct Glide<K> {
    /// Each span's target at the last frame.
    shown: HashMap<K, (f32, f32)>,
    /// The spans easing: where each started from and when.
    moving: HashMap<K, ((f32, f32), Instant)>,
    /// The time of the last [`track`](Self::track).
    frame: Instant,
}

impl<K> Default for Glide<K> {
    fn default() -> Self {
        Self {
            shown: HashMap::new(),
            moving: HashMap::new(),
            frame: Instant::now(),
        }
    }
}

impl<K: Hash + Eq + Clone> Glide<K> {
    /// Notes the spans shown this frame. Ones that changed since the last frame start easing,
    /// unless `held`, as while the user drags them. Returns whether any is still easing, so
    /// the owner asks for another frame.
    pub fn track(
        &mut self,
        spans: impl IntoIterator<Item = (K, (f32, f32))>,
        held: bool,
        cx: &App,
    ) -> bool {
        let held = held || !enabled(cx);
        self.step(spans.into_iter().map(|(k, s)| (k, s, held)), Instant::now())
    }

    /// As [`track`](Self::track), with each span held or not on its own, as a dragged row
    /// follows the pointer while the rows around it ease out of its way.
    pub fn track_each(
        &mut self,
        spans: impl IntoIterator<Item = (K, (f32, f32), bool)>,
        cx: &App,
    ) -> bool {
        let still = !enabled(cx);
        self.step(
            spans.into_iter().map(|(k, s, held)| (k, s, held || still)),
            Instant::now(),
        )
    }

    fn step(
        &mut self,
        spans: impl IntoIterator<Item = (K, (f32, f32), bool)>,
        now: Instant,
    ) -> bool {
        let mut shown = HashMap::new();
        let mut moving = HashMap::new();
        for (key, target, held) in spans {
            match self.shown.get(&key) {
                Some(&old) if old != target && !held => {
                    moving.insert(key.clone(), (self.sample(&key, old, now), now));
                }
                Some(&old) if old == target && !held => {
                    if let Some(&m) = self.moving.get(&key)
                        && now.saturating_duration_since(m.1) < ROW_SLIDE
                    {
                        moving.insert(key.clone(), m);
                    }
                }
                _ => {}
            }
            shown.insert(key, target);
        }
        self.shown = shown;
        self.moving = moving;
        self.frame = now;
        !self.moving.is_empty()
    }

    /// Whether any span is still easing.
    pub fn running(&self) -> bool {
        !self.moving.is_empty()
    }

    /// Where `key`'s span is drawn this frame, headed for the value it was last tracked with,
    /// or `None` if it wasn't.
    pub fn current(&self, key: &K) -> Option<(f32, f32)> {
        let target = *self.shown.get(key)?;
        Some(self.sample(key, target, self.frame))
    }

    /// Where `key`'s span, headed for `target`, is drawn this frame.
    pub fn value(&self, key: &K, target: (f32, f32)) -> (f32, f32) {
        self.sample(key, target, self.frame)
    }

    fn sample(&self, key: &K, target: (f32, f32), now: Instant) -> (f32, f32) {
        let Some(&(from, started)) = self.moving.get(key) else {
            return target;
        };
        let t = now.saturating_duration_since(started).as_secs_f32() / ROW_SLIDE.as_secs_f32();
        if t >= 1.0 {
            return target;
        }
        let eased = 1.0 - (1.0 - t).powi(3);
        (
            from.0 + (target.0 - from.0) * eased,
            from.1 + (target.1 - from.1) * eased,
        )
    }
}

/// A line of text sliding out for the next.
pub const TEXT_SWAP: Duration = Duration::from_millis(260);

/// One line of text that changes in place: the old text slides up out of the line as the new
/// slides in below it, so a value that changes while the user types reads as one value.
///
/// The owner calls [`set`](Self::set) with each new text and draws [`render`](Self::render).
#[derive(Default)]
pub struct TextSwap {
    text: SharedString,
    leaving: Option<(SharedString, Instant)>,
}

impl TextSwap {
    /// Shows `text`, sliding out what was shown. The first text, and one that replaces nothing,
    /// shows at once.
    pub fn set(&mut self, text: impl Into<SharedString>) {
        let text = text.into();
        if text == self.text {
            return;
        }
        let old = std::mem::replace(&mut self.text, text);
        self.leaving = (!old.is_empty() && !self.text.is_empty()).then(|| (old, Instant::now()));
    }

    /// The text shown, or sliding in.
    pub fn text(&self) -> &SharedString {
        &self.text
    }

    /// The line, `height` tall and as wide as the new text. Asks for frames while it slides.
    pub fn render(&mut self, height: Pixels, window: &Window, cx: &App) -> AnyElement {
        let progress = self
            .leaving
            .as_ref()
            .filter(|_| enabled(cx))
            .map(|(_, since)| since.elapsed().as_secs_f32() / TEXT_SWAP.as_secs_f32())
            .filter(|t| *t < 1.0);
        let line = div()
            .relative()
            .overflow_hidden()
            .h(height)
            .line_height(height)
            .whitespace_nowrap();
        let Some(t) = progress else {
            self.leaving = None;
            return line.child(self.text.clone()).into_any_element();
        };
        window.request_animation_frame();
        let t = ease_out(t);
        let old = self.leaving.as_ref().map(|(old, _)| old.clone());
        line.child(
            div()
                .relative()
                .top(height * (1.0 - t))
                .opacity(t)
                .child(self.text.clone()),
        )
        .children(old.map(|old| {
            div()
                .absolute()
                .left_0()
                .top(height * -t)
                .opacity(1.0 - t)
                .child(old)
        }))
        .into_any_element()
    }
}

/// Cubic ease out: moves at once and settles gently, for motion that answers a click or a key.
pub fn ease_out(t: f32) -> f32 {
    1.0 - (1.0 - t).powi(3)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folding_slides_the_rows_below_and_unfolding_opens_from_the_header() {
        let mut slide = Slide::default();
        slide.start(&["a", "b", "c", "d"], &["a", "d"]);
        assert_eq!(slide.offset(&"a"), 0.0);
        assert_eq!(slide.offset(&"d"), 2.0);
        assert_eq!(slide.reach(), 2);
        let mut slide = Slide::default();
        slide.start(&["a", "d"], &["a", "b", "c", "d"]);
        assert_eq!(
            ["a", "b", "c", "d"].map(|k| slide.offset(&k)),
            [0.0, -1.0, -2.0, -2.0]
        );
        assert_eq!(slide.opacity(&"b"), 0.0);
        assert_eq!(slide.opacity(&"d"), 1.0);
    }

    #[test]
    fn a_moved_row_slides_at_most_its_reach_and_an_unchanged_order_does_nothing() {
        let before: Vec<u32> = (0..50).collect();
        let mut after = before.clone();
        let last = after.pop().unwrap();
        after.insert(0, last);
        let mut slide = Slide::default();
        slide.start(&before, &after);
        assert_eq!(slide.offset(&49), SLIDE_REACH);
        assert_eq!(slide.offset(&0), -1.0);
        assert!(!Slide::replaces_most(&before, &after));
        assert!(Slide::replaces_most(&before, &[0, 1, 99]));
        let mut still = Slide::default();
        still.start(&before, &before);
        assert!(still.started.is_none());
    }

    #[test]
    fn a_glide_eases_a_changed_span_from_where_it_was_drawn() {
        let start = Instant::now();
        let mut glide = Glide::default();
        assert!(!glide.step([("a", (0.0, 4.0), false)], start));
        assert!(glide.step([("a", (10.0, 14.0), false)], start));
        assert_eq!(glide.value(&"a", (10.0, 14.0)), (0.0, 4.0));
        let mid = start + ROW_SLIDE / 2;
        glide.step([("a", (10.0, 14.0), false)], mid);
        let (s, _) = glide.value(&"a", (10.0, 14.0));
        assert!(s > 5.0 && s < 10.0);
        assert!(!glide.step([("a", (10.0, 14.0), false)], start + ROW_SLIDE));
        assert!(!glide.step([("a", (20.0, 24.0), true)], start + ROW_SLIDE));
        assert_eq!(glide.value(&"a", (20.0, 24.0)), (20.0, 24.0));
    }

    #[test]
    fn interrupted_entry_exits_from_its_current_opacity() {
        let start = Instant::now();
        let mut fade = Fade::entrance(PALETTE_ENTER);
        fade.started = Some(start);
        let halfway = start + PALETTE_ENTER / 2;
        let opacity = fade.sample(halfway);
        assert!(opacity > 0.0 && opacity < 1.0);
        fade.retarget(0.0, MENU_EXIT, halfway);
        assert_eq!(fade.sample(halfway), opacity);
        assert!((fade.sample(halfway + MENU_EXIT / 2) - opacity / 2.0).abs() < 1e-6);
        assert_eq!(fade.sample(halfway + MENU_EXIT), 0.0);
        assert_eq!(fade.sample(halfway + Duration::from_secs(2)), 0.0);
    }

    #[test]
    fn sampling_does_not_depend_on_frame_count_and_zero_duration_settles() {
        let start = Instant::now();
        let mut fade = Fade::entrance(PALETTE_ENTER);
        fade.started = Some(start);
        let expected = fade.sample(start + Duration::from_millis(90));
        for millis in 0..90 {
            fade.sample(start + Duration::from_millis(millis));
        }
        assert_eq!(fade.sample(start + Duration::from_millis(90)), expected);
        fade.finish();
        assert_eq!(fade.sample(start), 1.0);
        fade.retarget(0.0, Duration::ZERO, start);
        assert_eq!(fade.sample(start), 0.0);
    }
}
