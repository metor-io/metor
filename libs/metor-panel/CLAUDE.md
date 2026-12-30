# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## What this crate is

`metor-panel` is a desktop UI for live telemetry, built on [gpui](https://www.gpui.rs) (Zed's UI framework) and `metor-db` (a time-series telemetry database). It maps streams of component values to gpui elements: plots, tables, 3D viewers, traffic-light grids, etc. Users compose layouts of tiles and define data transformations as a graph of "operations" (dynamic nodes).

The binary boots a `metor-db` server on `127.0.0.1:2240` and opens the panel UI against the same DB instance. See `src/main.rs`.

## Common commands

Run from the workspace root (`/Users/sphw/code/metor/metor`) — this is a member of the larger metor workspace, not a standalone crate.

- Run the panel: `cargo run -p metor-panel`
- Build (dev): `cargo build -p metor-panel`
- Build (release): `cargo build -p metor-panel --release`
- Test the crate: `cargo test -p metor-panel`
- Run a single test: `cargo test -p metor-panel <test_name>` (e.g. `cargo test -p metor-panel tiles::tests::`)
- Lint: `cargo clippy -p metor-panel`

The workspace pins `rustc 1.100.0` (`rust-toolchain.toml`). The `facet` family of crates is patched to a fork (`metor-io/facet`, branch `sphw/facet-gpui`) — see the workspace `[patch.crates-io]` block. Don't bump those past the pinned 0.44.x versions without coordinating the patch chain.

## Architecture

### Data flow: component → views

Views bind a `ComponentId` (resolved from saved text by `data_binding::Binding`) and never own sample data. Scalar and value views subscribe through `views/binding.rs` (`spawn_seeded_stream` and its scalar/on-off wrappers), which waits on `db.vtable_gen` until the component appears — so views can subscribe before the producer registers — then reads through `temporal::samples`.

- `temporal::samples::acquire` hands out a shared, weakly-registered `SelectedReader` per component: the sample the temporal controller currently selects (live, or the predecessor of a scrub point), as owned bytes.
- Its live path is `WalComponentStream` (`src/lib.rs`), which subscribes to a component's WAL `Disruptor` (a broadcast ring buffer in `metor-db`). Each grant may contain multiple framed `[Timestamp][value]` messages — `WalView` always points at the *latest* message in the grant; views only need the freshest sample to repaint.

### Dynamic nodes (`src/dynamic/`)

User-defined components are computed lazily as a graph of producer tasks. Each `Node` writes `[Timestamp][value]` samples into its own `Disruptor`. Identity is a content hash, so the same program always yields the same `NodeId` — recompiling an unchanged expression reuses the running node instead of starting a second one.

There are no hand-written ops anymore: user computation is a metor-lang expression, compiled to wasm and run by `ops/program.rs`. The remaining `ops/` modules are infrastructure (`db_source`, `persist`, `replay`). Dropping the last `Arc<Node>` cancels the task. Downstream program tasks iterate every sample with `NodeReader`; views read the component a node publishes like any other.

`expressions.rs` is the `=` one-liner tier: `bind`/`binding_text` turn saved picker text into a component either way, and a compiled expression publishes into a hidden hash-named component every view reads ordinarily. `language/` is what separates that from plain metor-lang: `rewrite.rs` turns the text into a module where components are parameters and `library.py` holds the functions metor-lang lacks, in metor-lang. A call that remembers something is a metor-lang node (`delta(x)`), whose memory the host keeps, or a field of a state class if it needs more than its arguments, such as a length or a seed (`window(x, 64)`, `random()`). A new function goes there and in the table in `functions.rs`, which completion reads too. A sample of the first component computes the expression; one that reads none, such as `sine(1.0, 2.0)`, runs at 100 Hz from when it is started and has no `ReplayPlan`. `resolver.rs` (`DbResolver`) answers the language's and the completion engine's name questions from a snapshot of the component tree.

### Tiles (`src/tiles/`)

The split-pane layout system. Tabs exist only at the top of each window: `TileGroup` (one per window) owns a list of tabs, each a recursive `Pane` / split tree with its own focus and zoom, and a `Pane` shows exactly one item under a header (title plus split/zoom/close buttons). The header is the drag handle: dropping a pane on another pane splits toward the nearest edge (`split_preview.rs` animates the gap), dropping it on a tab moves it into that tab (hovering a tab opens it after a moment), and dropping it on the open bar makes a new tab. Tabs reorder by dragging (sliding as they go), a tab dropped on a pane folds its whole tree in beside it, and a pane or tab dropped outside the window tears out into a new one. `Pane::add_item` on a full pane splits beside it rather than stacking. The tab bar (`tab_bar.rs`) is chrome the window root draws, along the titlebar or as a full-height sidebar per the global `PanelConfig::tab_placement`. Every tab belongs to a session and the window shows one session at a time (the active tab's, with that session's own docks); the sidebar lists every open session in `SessionRegistry` order under a heading (`session_header.rs`) and the titlebar row shows only the session on screen's tabs, beside a session button whose list switches sessions and starts new ones. A session started from inside the app goes through the same storage choice as the startup screen (`SessionStartup` with `Launch::InApp`) and opens via `app::open_session`. Panes and tabs never move into another session's tab or section. A window's layout is saved per session (`serialize_session` / `restore_session`), so each session's targets and recording hold only its own tabs. `SplitPath` is a `SmallVec<[usize; 4]>` locating a node by member index within the active tab. Layout serialization is versioned via `SUPPORTED_LAYOUT_VERSION` — bump it lockstep with `TileGroup::serialize` when the document shape changes. Every built-in pane except `DashboardPanel` (itself a host, so a typed `PaneItem`) is a registered view; `panels.rs` holds the persisted configs for the panes whose views don't carry their own, and the pane sink for the shared "add view" menu.

### Inspector (`src/inspector/`)

A unified row-list overlay that serves as both command palette (centered) and right-click property editor (anchored). All "drill into another view" actions push a new page onto a stack inside the same inspector instead of opening separate windows. Modes are `Anchored(Point)` vs `Centered`.

- Rows live in `rows/` (one file per widget: `BoolRow`, `NavRow`, `ColorRow`, `ScalarRow`, …). When extending row capabilities, prefer adding constructors to the existing row file rather than creating parallel row types.
- Field rendering is driven by **facet attributes** (`#[facet(inspect::label = "…")]`, `inspect::range(min=…,max=…)`, and `inspect::variants = "…"`). The grammar is defined in `src/inspect.rs` via `facet::define_attr_grammar!`. The grammar lives outside the derive crate because the macro needs to resolve `Attr` at the call site.
- `registry/` chooses a row builder based on the facet type + attributes.
- Inspector requests cross pane boundaries via the `InspectEntity` gpui action and a global `OpenInspectorCallback`.
- A page's provider row can reinterpret the query (`InspectorRow::query_rows`): the component pickers' `ExpressionRow` swaps in completion candidates from `dynamic::language::complete` (ranked in `completion.rs`), which is how every picker searches components and builds `=`-free expressions with one field.

### Views (`src/views/`)

Concrete renderers — plots (`time_series`, `xy_plot`, `list_plot`), the component outline (`outline`, a collapsible tree-table with pivots, on the generic `table`), pivot tables (`pivot`: the grid model and cells the outline's inline pivots share, row sources — the `frame`/`frame.root` tags fsw3 stamps on every frame field, `{capture}` patterns, shapes, hand-picked paths — and the standalone `PivotTable` view), 3D scene (`viewer_3d`, built on Bevy as a render pipeline embedded in gpui via wgpu), traffic lights, value strips, dashboards, etc. They bind components through `views/binding.rs` and emit `Inspectable` rows.

Display hints travel as component metadata, which producers set with `#[fsw(metadata(key = "value"))]`; the panel interprets the keys it knows. `gradient` (`off`, or a span — `auto` or `lo..hi` — and a theme palette like `heat` or `series3`, parsed in `views/gradient.rs`) colours a value strip's boxes by value; a host may override it through `StripStyle::with_gradient` and supply a range fitted over more values than one strip's, as the pivot table does per column.

Scalar instruments (`meter`, `gauge`, `attitude`) share `views/binding.rs`, which owns stream seeding, late metadata binding, and reading warn/critical limits out of the alarm store. A new instrument binds through it rather than growing its own copy, and never takes limits as configuration: editable binding fields stay on the instrument (the inspector reflects fields by index and can't flatten a nested struct), and the stream machinery is one opaque `LiveBinding<V>` field beside them (the inspector edits the fields, `LiveBinding::moved` notices).

Every one of those is registered on **both** surfaces from a single config type: one `WidgetSpec` in `views/dashboard/widgets.rs`, whose `.with_tile(key, …)` makes `ItemRegistry::register_view` serve it as a pane too (a `RegisteredPane`). Don't add a typed `PaneItem` wrapper for it. `WidgetSpec::typed` takes a view's `from_config`/`to_config` directly, and menu entries for both hosts live in one list in `views/add_menu.rs` (gated per host where only one surface makes sense). `TrafficLight` is the reference for the pattern; a renamed key keeps old layouts loading with `ItemRegistry::alias`.

### Theme (`src/theme.rs`)

All colors live in the `Theme` struct, accessed as `DARK.selection_bg` etc. **Never** hardcode `Hsla` literals outside `theme.rs`. `hex(0xRRGGBB, alpha)` is a public `const fn` for theme tables.

The picker reads the `ThemeRegistry` global (built-ins from `builtin_themes()` in display order, then consumer themes; a re-registered name replaces in place). Consumers add themes with `PanelApp::theme` / `register_theme` and choose the startup one with `PanelApp::default_theme` (unknown names fall back to Dark); `install_themes` runs in `PanelApp::run` before either the startup screen or the workspace opens. Consumer palettes are built as `Theme { name: …, ..DARK.clone() }` so new fields don't break them — a new `Theme` field just needs a value in every built-in.

## Conventions

The crate has its own style guide at `STYLE.md` and design notes at `design.md` — read both before non-trivial changes. Highlights:

- Doc comments (`///`) explain *design intent and how a type fits the system*, not what the code does. Inline comments only for non-obvious logic. No section dividers.
- Getters drop `get_`. Cyclic transitions use `cycle()` not `next()`. Name for intent (`drop_tab`) not implementation (`move_or_insert_tab`).
- `pub(crate)` for internal submodules; re-export from the parent without renaming (`tiles::Pane`, not `tiles::TilePane`).
- `SmallVec` for small clone-heavy vectors (with type aliases near use). `SharedString` instead of `String` for display text. `&[T]` over `Vec<T>` in parameters when read-only.
- `Arc` and gpui `Entity` clones are cheap — don't contort code to avoid them. The `'static` closure clones gpui forces (canvas, event handlers) are acceptable.
- No permanent `#[allow(dead_code)]`; no event variants that never fire.

The crate-wide `#![allow(clippy::arc_with_non_send_sync, clippy::type_complexity)]` in `lib.rs` is load-bearing — gpui's APIs require `Arc<dyn Fn>` for non-Send closures, and the closure types fall out of gpui's API.

## gpui

gpui and `gpui_platform` come from Zed's git repo at a pinned `rev` (crates.io stopped at 0.2.2), declared in the workspace `[workspace.dependencies]`. A matching `gpui` entry in the workspace `[patch.crates-io]` makes the facet fork's `gpui = "*"` resolve to the same crate, and the `async-task`/`calloop`/`khronos-egl` patches are copied from Zed's root `Cargo.toml` because Zed's own patches don't reach dependents. Bump all of these together, and recheck Zed's patch block when you do. The app boots through `gpui_platform::application()`.

gpui sources live at `/Users/sphw/code/os/zed/crates/gpui` (check out the pinned rev), and the exact sources being built are under `~/.cargo/git/checkouts/zed-*/<rev>/crates/gpui` — read them when behavior is unclear. gpui is single-threaded by design; that's why `Arc<dyn Fn + 'static>` is everywhere instead of `Rc`.

### wgpu and Bevy

The panel's wgpu (`gpu_context.rs` shares one instance/adapter/device/queue between the plot renderers and Bevy via `RenderCreation::Manual`; in the browser the plots instead draw on gpui's own device, so gpui samples their textures in place) must be the exact wgpu Bevy is built on, so `wgpu` in this crate's `Cargo.toml` tracks the major version of the pinned Bevy git `rev`, and `glam` tracks Bevy's glam. Bevy, the panel and gpui's `gpui_renderer_wgpu` (Linux and the browser) all use crates.io wgpu 31.0.x, so every build carries one wgpu. The browser build depends on that: two wgpu versions bring two sets of WebGPU bindings, which wasm-bindgen rejects. When bumping, move the Bevy `rev`, `wgpu` and `glam` together, check `cargo tree -d -e normal --target wasm32-unknown-unknown -p metor-panel | grep -E '^(wgpu|naga)'` prints nothing, and when the gpui rev moves, check whether its wgpu major version is one Bevy has moved to.
