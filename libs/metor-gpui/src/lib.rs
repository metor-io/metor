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
pub mod editor;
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
pub mod plan;
pub mod popover;
mod progress;
pub mod row;
mod scrollbar;
pub mod selection;
mod side_tabs;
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

pub use avatar::Avatar;
pub use banner::Banner;
pub use board::{Board, BoardDelegate, BoardEvent};
pub use clamped_text::ClampedText;
pub use date_picker::{DatePicker, DatePickerEvent};
pub use editor::{Editor, Remote};
pub use fonts::{BUNDLED_FAMILY, UiSettings, font_family, register_fonts};
pub use icons::{Icon, IconAssets};
pub use inspector::rows::{CommandRow, Leading};
pub use inspector::{Inspector, InspectorMode};
pub use list::{List, ListDelegate, ListRow, state_badge, state_icon};
pub use markdown::Markdown;
pub use modal::{DialogButton, Modal};
pub use motion::{Fade, Glide, MotionPreference, Reveal, Slide};
pub use page_header::{PageHeader, TITLE_ROW_HEIGHT};
pub use pill::{Pill, PillKind};
pub use plan::{Plan, PlanDelegate, PlanEvent};
pub use progress::ProgressBar;
pub use scrollbar::{OnScrollbar, Scrollbar, ScrollbarEvent};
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

/// Whether `modifiers` hold the platform's primary shortcut modifier: cmd on macOS and ctrl
/// elsewhere.
///
/// `platform` off macOS is the Win/Super key, which the OS mostly reserves for itself. A wasm
/// build can't tell which OS the browser runs on, so either key counts there.
pub fn primary_modifier(modifiers: &Modifiers) -> bool {
    if cfg!(target_family = "wasm") {
        modifiers.platform || modifiers.control
    } else if cfg!(target_os = "macos") {
        modifiers.platform
    } else {
        modifiers.control
    }
}
