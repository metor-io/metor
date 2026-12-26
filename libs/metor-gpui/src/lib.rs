//! gpui primitives shared by metor-panel and the metor-ci web GUI.
//!
//! Everything here builds for `wasm32-unknown-unknown` on stable: no filesystem, no threads and
//! no persistence. Settings the host app keeps between runs, such as the theme, font and motion
//! preference, are plain globals here; the host loads and saves them.
//!
//! Call [`init`] once before opening a window, and install [`IconAssets`] with
//! `Application::with_assets`.

#![allow(clippy::type_complexity)]

mod avatar;
mod banner;
pub mod board;
pub mod button;
pub mod chord;
mod clamped_text;
mod date_picker;
pub mod drag;
pub mod diff;
pub mod editor;
pub mod find_bar;
mod fonts;
pub mod fuzzy;
pub mod gantt;
pub mod graph;
mod icons;
pub mod inspector;
pub mod list;
pub mod markdown;
pub mod menu;
mod modal;
pub mod motion;
mod page_header;
pub mod pill;
pub mod path_tree;
pub mod plan;
pub mod range_strip;
pub mod popover;
mod progress;
pub mod row;
mod scrollbar;
pub mod selection;
mod side_tabs;
pub mod spell;
mod switch;
pub mod table;
mod tabs;
mod text_field;
mod theme;
pub mod timeline;
pub mod toast;
mod tooltip;
mod tree;
pub mod viewport;

use gpui::{App, Modifiers};
mod vertical_text;

pub use avatar::Avatar;
pub use banner::Banner;
pub use button::SplitButton;
pub use diff::{DiffDelegate, DiffEvent, DiffView};
pub use find_bar::{FindBar, FindEvent};
pub use path_tree::{PathTree, PathTreeDelegate, PathTreeEvent};
pub use range_strip::{RangeChip, RangeStrip};
pub use board::{Board, BoardDelegate, BoardEvent};
pub use clamped_text::ClampedText;
pub use date_picker::{DateChange, DateEnd, DatePicker, DatePickerEvent, DatePreset, DateReading, DateSpan};
pub use editor::{Editor, LinkHandler, Remote};
pub use spell::{Misspelling, SpellHandler, Spelling};
pub use vertical_text::VerticalText;
pub use fonts::{BUNDLED_FAMILY, UiSettings, font_family, register_fonts};
pub use icons::{Icon, IconAssets};
pub use inspector::rows::{CommandRow, Leading};
pub use inspector::{Inspector, InspectorMode};
pub use list::{List, ListDelegate, ListRow, state_badge, state_icon};
pub use markdown::Markdown;
pub use modal::{DialogButton, Modal};
pub use motion::{Fade, Glide, MotionPreference, Reveal, Slide, TextSwap};
pub use page_header::{PageHeader, TITLE_ROW_HEIGHT};
pub use pill::{Pill, PillKind};
pub use plan::{Plan, PlanDelegate, PlanEvent};
pub use progress::ProgressBar;
pub use scrollbar::{FollowingScrollbar, OnScrollbar, Scrollbar, ScrollbarEvent};
pub use inspector::scrubber::{self, Scrubber};
pub use selection::SelectableText;
pub use side_tabs::{
    SIDE_RAIL_WIDTH, SIDE_TABS_GAP, SIDE_TABS_PADDING, SideTab, side_tab, side_tabs,
};
pub use switch::{OnPick, Switch};
pub use table::{Column, ColumnSort, Table, TableDelegate};
pub use tabs::{Tab, Tabs};
pub use text_field::{Edit, TextAlign, TextField, TextFieldHost, TextFieldStyle};
pub use theme::*;
pub use toast::Toasts;
pub use tooltip::TooltipText;
pub use tree::JsonTree;

/// Register the bundled font and install default theme and settings globals.
///
/// Globals the host installed already are kept, so a host loads its saved settings first and
/// then calls this.
pub fn init(cx: &mut App) {
    register_fonts(cx);
    if !cx.has_global::<ThemeRegistry>() {
        install_themes(cx, Vec::new(), None);
    }
    cx.default_global::<UiSettings>();
}

/// Whether the user is on an Apple platform: built for macOS, or in a browser running on one.
/// Shortcuts follow it: ⌘ is primary there, and ⌃ keeps its readline meanings.
pub fn is_mac() -> bool {
    #[cfg(target_family = "wasm")]
    {
        thread_local! {
            static MAC: bool = web_sys::window()
                .and_then(|w| w.navigator().platform().ok())
                .is_some_and(|p| p.starts_with("Mac") || p.starts_with("iP"));
        }
        MAC.with(|mac| *mac)
    }
    #[cfg(not(target_family = "wasm"))]
    {
        cfg!(target_os = "macos")
    }
}

/// Whether `modifiers` hold the platform's primary shortcut modifier: cmd on Apple platforms
/// ([`is_mac`], which a browser build asks at run time) and ctrl elsewhere.
///
/// `platform` elsewhere is the Win/Super key, which the OS mostly reserves for itself.
pub fn primary_modifier(modifiers: &Modifiers) -> bool {
    match is_mac() {
        true => modifiers.platform,
        false => modifiers.control,
    }
}
