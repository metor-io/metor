use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use gpui::{AnyElement, App, SharedString, Window, prelude::*};
use metor_db::DB;
use metor_proto::types::ComponentId;

use crate::inspector::rows::PreviewSpec;

use crate::inspector::rows::HeaderRow;
use crate::inspector::rows::{
    BoolRow, CommandRow, ExpressionRow, InspectorRow, NavRow, RowAction, row_base, row_label,
};
use crate::views::image_view::{expands, list_expandable_components};
use crate::views::time_series::Trace;
use metor_gpui::theme;

thread_local! {
    /// Name-sorted component list cached against the DB's vtable generation.
    /// Rebuilt only when a component is added/removed, so the many palette and
    /// picker call sites avoid re-locking DB state and re-sorting every open.
    /// gpui is single-threaded, so a thread-local needs no synchronization.
    static COMPONENT_LIST_CACHE: std::cell::RefCell<Option<(u64, Arc<[(ComponentId, String)]>)>> =
        const { std::cell::RefCell::new(None) };
}

/// Every known component sorted by name, suitable for palette display.
pub(crate) fn list_components(db: &DB) -> Vec<(ComponentId, String)> {
    let generation = db.vtable_gen.latest();
    let cached = COMPONENT_LIST_CACHE.with(|cache| match &*cache.borrow() {
        Some((cached_gen, list)) if *cached_gen == generation => Some(list.clone()),
        _ => None,
    });
    let list = cached.unwrap_or_else(|| {
        let mut components: Vec<(ComponentId, String)> = db.with_state(|state| {
            state
                .component_metadata_iter()
                .filter(|(_, meta)| !meta.is_hidden())
                .map(|(id, meta)| (*id, meta.name.clone()))
                .collect()
        });
        components.sort_by(|a, b| a.1.cmp(&b.1));
        let list: Arc<[(ComponentId, String)]> = components.into();
        COMPONENT_LIST_CACHE.with(|cache| {
            *cache.borrow_mut() = Some((generation, list.clone()));
        });
        list
    });
    list.to_vec()
}

/// Rows listing every component that expands; selecting one invokes
/// `on_select`.
///
/// The list is preceded by the expression row, so typing `=` turns the same
/// search field into an expression field and `on_select` receives a computed
/// channel exactly as it would a picked one. Every consumer of this picker
/// gains that without knowing it happened.
pub(crate) fn component_picker_rows(
    session: crate::Session,
    on_select: impl Fn(ComponentId, String, &mut App) + 'static,
) -> Vec<Box<dyn InspectorRow>> {
    let db = session.db().clone();
    let on_select = Arc::new(on_select);
    let commit: crate::inspector::rows::OnExpression = {
        let on_select = on_select.clone();
        Arc::new(move |id, text, _window, cx| {
            on_select(id, text, cx);
            RowAction::Dismiss
        })
    };
    let component_row: crate::inspector::rows::ComponentRowBuilder = {
        let db = db.clone();
        let commit_row = ExpressionRow::commit_component_row(commit.clone());
        Arc::new(move |id, item, cx| match expands(&db, id) {
            true => commit_row(id, item, cx),
            false => None,
        })
    };
    let mut rows: Vec<Box<dyn InspectorRow>> = vec![Box::new(ExpressionRow::new(
        session.clone(),
        commit,
        component_row,
        None,
    ))];
    rows.extend(
        list_expandable_components(&db)
            .into_iter()
            .map(|(id, name)| {
                let on_select = on_select.clone();
                Box::new(CommandRow::new(
                    SharedString::from(name.clone()),
                    Arc::new(move |_window, cx| on_select(id, name.clone(), cx)),
                )) as Box<dyn InspectorRow>
            }),
    );
    rows
}

/// Creation and editing share the same owned selection contract.
pub(crate) fn binding_picker_rows(
    session: crate::Session,
    on_select: impl Fn(crate::data_binding::Binding, &mut App) + 'static,
) -> Vec<Box<dyn InspectorRow>> {
    let resolve = session.clone();
    component_picker_rows(session, move |id, text, cx| {
        let binding = crate::data_binding::Binding::from_legacy(id, Some(&text), &resolve, cx);
        if binding.error().is_none() {
            on_select(binding, cx);
        }
    })
}

/// Element labels for `component_id`, derived from its schema dimension.
/// Empty when the component is missing from the DB.
pub fn element_names_for_component(db: &DB, component_id: ComponentId) -> Vec<String> {
    db.with_state(|state| {
        state
            .get_component(component_id)
            .map(|c| element_names(c.schema.dim.as_slice()))
            .unwrap_or_default()
    })
}

/// Invoked with the [`Trace`]s the user built through the wizard.
pub type OnTracesSelected = Arc<dyn Fn(Vec<Trace>, &mut Window, &mut App)>;

/// Builds an inspector page spec to drill into when the wizard commits.
///
/// Used by the "Plot Component" palette command to push a transient plot
/// preview onto the inspector's page stack instead of dismissing.
pub type BuildPreview = Arc<dyn Fn(Vec<Trace>, &mut App) -> PreviewSpec>;

/// One channel to plot: an element of a component, or of what an expression
/// publishes. `label` is how a trace would name it — `component.element`,
/// or the expression's text — and `expression` is the share that keeps a
/// computed channel alive, which the picker takes while the compute row's
/// own handle still exists.
pub(crate) struct Channel {
    pub component: ComponentId,
    pub element: usize,
    pub label: String,
    pub binding: crate::data_binding::Binding,
}

/// Invoked with the one [`Channel`] the user picked; decides what the page
/// does next.
pub(crate) type OnChannel = Arc<dyn Fn(Channel, &mut Window, &mut App) -> RowAction>;

/// A single-pick page: one component or expression, then one element.
///
/// The counterpart to the multi-select wizard for every place that wants
/// exactly one channel — an XY axis, or rebinding a trace that already exists.
/// A scalar commits at once; a vector drills into its elements. An
/// expression cascades the same way, carrying its running handle into the
/// element page so the pick lands on a channel that is still computing.
pub(crate) fn channel_picker_rows(
    session: crate::Session,
    header: impl Into<SharedString>,
    on_pick: OnChannel,
) -> Vec<Box<dyn InspectorRow>> {
    let db = session.db().clone();
    let mut rows: Vec<Box<dyn InspectorRow>> = vec![Box::new(HeaderRow::new(header))];
    let commit: crate::inspector::rows::OnExpression = {
        let session = session.clone();
        let on_pick = on_pick.clone();
        Arc::new(move |component, text, window, cx| {
            let binding = crate::data_binding::Binding::selected(component, &text, &session, cx);
            let elements = expression_elements(session.db(), component, &text);
            channel_element_rows(elements, component, binding, &on_pick, window, cx)
        })
    };
    let component_row: crate::inspector::rows::ComponentRowBuilder = {
        let db = db.clone();
        let on_pick = on_pick.clone();
        Arc::new(move |id, item, _cx| {
            expands(&db, id).then(|| channel_component_row(&db, id, item.label.clone(), &on_pick))
        })
    };
    rows.push(Box::new(ExpressionRow::new(
        session.clone(),
        commit,
        component_row,
        None,
    )));
    for (id, name) in list_expandable_components(&db) {
        rows.push(channel_component_row(&db, id, name, &on_pick));
    }
    rows
}

/// Elements of `component`, labelled the way [`traces_for_component`] would.
fn component_elements(db: &DB, component: ComponentId, name: &str) -> Vec<(usize, String)> {
    let names = element_names_for_component(db, component);
    if names.len() <= 1 {
        return vec![(0, name.to_string())];
    }
    names
        .into_iter()
        .enumerate()
        .map(|(index, element)| match element.is_empty() {
            true => (index, format!("{name}[{index}]")),
            false => (index, format!("{name}.{element}")),
        })
        .collect()
}

fn channel_component_row(
    db: &Arc<DB>,
    component: ComponentId,
    name: String,
    on_pick: &OnChannel,
) -> Box<dyn InspectorRow> {
    let elements = component_elements(db, component, &name);
    let on_pick = on_pick.clone();
    if let [(element, label)] = elements.as_slice() {
        let (element, label) = (*element, label.clone());
        return Box::new(CommandRow::action(
            SharedString::from(name),
            Arc::new(move |window, cx| {
                on_pick(
                    Channel {
                        component,
                        element,
                        label: label.clone(),
                        binding: crate::data_binding::Binding::from(component),
                    },
                    window,
                    cx,
                )
            }),
        ));
    }
    Box::new(NavRow::new(
        SharedString::from(name),
        SharedString::new_static(""),
        Box::new(move |_cx| {
            elements
                .iter()
                .map(|(element, label)| {
                    channel_element_row(
                        component,
                        *element,
                        label.clone(),
                        crate::data_binding::Binding::from(component),
                        &on_pick,
                    )
                })
                .collect()
        }),
    ))
}

/// Land a pick with `elements` to choose from: straight to `on_pick` for one,
/// a page of them otherwise.
fn channel_element_rows(
    elements: Vec<(usize, String)>,
    component: ComponentId,
    binding: crate::data_binding::Binding,
    on_pick: &OnChannel,
    window: &mut Window,
    cx: &mut App,
) -> RowAction {
    if let [(element, label)] = elements.as_slice() {
        return on_pick(
            Channel {
                component,
                element: *element,
                label: label.clone(),
                binding,
            },
            window,
            cx,
        );
    }
    RowAction::Cascade(
        elements
            .into_iter()
            .map(|(element, label)| {
                channel_element_row(component, element, label, binding.clone(), on_pick)
            })
            .collect(),
    )
}

fn channel_element_row(
    component: ComponentId,
    element: usize,
    label: String,
    binding: crate::data_binding::Binding,
    on_pick: &OnChannel,
) -> Box<dyn InspectorRow> {
    let on_pick = on_pick.clone();
    Box::new(CommandRow::action(
        SharedString::from(label.clone()),
        Arc::new(move |window, cx| {
            on_pick(
                Channel {
                    component,
                    element,
                    label: label.clone(),
                    binding: binding.clone(),
                },
                window,
                cx,
            )
        }),
    ))
}

/// Starting index into the theme's categorical color palette.
///
/// Lets the wizard continue an existing plot's color sequence (return the
/// current trace count) or restart from zero (return `0`).
pub type ColorBasis = Arc<dyn Fn(&App) -> usize>;

/// Multi-component, multi-element selection accumulated as the user drills
/// through the wizard.
///
/// Order is preserved so the resulting traces follow the user's pick order
/// across components, which determines the palette walk at commit time.
#[derive(Default)]
pub(crate) struct TraceSelection {
    by_component: Vec<(ComponentId, BTreeSet<usize>)>,
}

impl TraceSelection {
    pub fn total_traces(&self) -> usize {
        self.by_component.iter().map(|(_, s)| s.len()).sum()
    }

    pub fn count_for(&self, id: ComponentId) -> usize {
        self.by_component
            .iter()
            .find(|(c, _)| *c == id)
            .map(|(_, s)| s.len())
            .unwrap_or(0)
    }

    pub fn contains(&self, id: ComponentId, idx: usize) -> bool {
        self.by_component
            .iter()
            .find(|(c, _)| *c == id)
            .map(|(_, s)| s.contains(&idx))
            .unwrap_or(false)
    }

    pub fn has_component(&self, id: ComponentId) -> bool {
        self.by_component.iter().any(|(c, _)| *c == id)
    }

    pub fn set_index(&mut self, id: ComponentId, idx: usize, checked: bool) {
        let entry = self.entry(id);
        if checked {
            entry.insert(idx);
        } else {
            entry.remove(&idx);
        }
    }

    pub fn set_all(&mut self, id: ComponentId, elem_count: usize, checked: bool) {
        let entry = self.entry(id);
        entry.clear();
        if checked {
            for i in 0..elem_count {
                entry.insert(i);
            }
        }
    }

    fn entry(&mut self, id: ComponentId) -> &mut BTreeSet<usize> {
        if let Some(pos) = self.by_component.iter().position(|(c, _)| *c == id) {
            return &mut self.by_component[pos].1;
        }
        self.by_component.push((id, BTreeSet::new()));
        &mut self.by_component.last_mut().unwrap().1
    }
}

/// Multi-select wizard for constructing [`Trace`]s.
///
/// The user accumulates picks across multiple components — each component
/// page exposes a checkbox per element plus an "All" toggle — then commits
/// everything in one shot via the pinned "Continue" row. Shared between the
/// "New Panel → Time Series" flow and the in-plot "Add Trace" button so both
/// entry points present the same UX.
pub fn select_traces_wizard_rows(
    session: crate::Session,
    color_basis: ColorBasis,
    on_select: OnTracesSelected,
) -> Vec<Box<dyn InspectorRow>> {
    let selection = Arc::new(Mutex::new(TraceSelection::default()));
    component_list_rows(
        session,
        color_basis,
        ContinueAction::Dismiss(on_select),
        selection,
    )
}

/// Variant of [`select_traces_wizard_rows`] that, on Continue, pushes an
/// inspector view page built from `build` instead of dismissing. The
/// inspector keeps the wizard pages on its stack so Escape walks back.
pub fn select_traces_wizard_view(
    session: crate::Session,
    color_basis: ColorBasis,
    build: BuildPreview,
) -> Vec<Box<dyn InspectorRow>> {
    let selection = Arc::new(Mutex::new(TraceSelection::default()));
    component_list_rows(
        session,
        color_basis,
        ContinueAction::CascadeView(build),
        selection,
    )
}

/// What the wizard's pinned "Continue" row does when the user commits.
#[derive(Clone)]
enum ContinueAction {
    /// Hand traces to a callback and dismiss the inspector.
    Dismiss(OnTracesSelected),
    /// Push a view-hosting page onto the inspector stack.
    CascadeView(BuildPreview),
}

fn component_list_rows(
    session: crate::Session,
    color_basis: ColorBasis,
    on_continue: ContinueAction,
    selection: Arc<Mutex<TraceSelection>>,
) -> Vec<Box<dyn InspectorRow>> {
    let db = session.db().clone();
    let components: Vec<(ComponentId, String, usize)> = list_expandable_components(&db)
        .into_iter()
        .map(|(id, name)| {
            let elem_count = element_names_for_component(&db, id).len().max(1);
            (id, name, elem_count)
        })
        .collect();

    let mut rows: Vec<Box<dyn InspectorRow>> = Vec::new();

    // An expression commits its traces on its own rather than joining the
    // multi-select: an expression is one channel already, so there is nothing
    // to check off — but a channel is not one *number*. An expression over a
    // vector broadcasts to a vector, and it plots the way that component
    // would: one trace per element.
    let commit_expression: crate::inspector::rows::OnExpression = {
        let session = session.clone();
        let on_continue = on_continue.clone();
        let color_basis = color_basis.clone();
        Arc::new(move |component, text, window, cx| {
            let traces = expression_traces(&session, component, &text, &color_basis, cx);
            match &on_continue {
                ContinueAction::Dismiss(on_select) => {
                    on_select(traces, window, cx);
                    RowAction::Dismiss
                }
                ContinueAction::CascadeView(build) => RowAction::CascadeView(build(traces, cx)),
            }
        })
    };
    // A matched component keeps the wizard's own spelling — the element-page
    // NavRow — and the Continue row rides along with the candidates, so a
    // query never takes the multi-select away. It leads once something is
    // picked, so the next Enter commits.
    let nav_row: crate::inspector::rows::ComponentRowBuilder = {
        let db = db.clone();
        let selection = selection.clone();
        Arc::new(move |id, item, _cx| {
            if !expands(&db, id) {
                return None;
            }
            let elem_count = element_names_for_component(&db, id).len().max(1);
            Some(wizard_component_row(
                &db,
                &selection,
                id,
                item.label.clone(),
                elem_count,
            ))
        })
    };
    let continue_row: crate::inspector::rows::TailRowBuilder = {
        let selection = selection.clone();
        let db = db.clone();
        let color_basis = color_basis.clone();
        let on_continue = on_continue.clone();
        Arc::new(move || {
            let picked = selection.lock().unwrap().total_traces() > 0;
            let row: Box<dyn InspectorRow> = Box::new(ContinueRow {
                selection: selection.clone(),
                db: db.clone(),
                color_basis: color_basis.clone(),
                on_continue: on_continue.clone(),
            });
            (row, picked)
        })
    };
    rows.push(Box::new(ExpressionRow::new(
        session.clone(),
        commit_expression,
        nav_row,
        Some(continue_row),
    )));

    rows.push(Box::new(ContinueRow {
        selection: selection.clone(),
        db: db.clone(),
        color_basis: color_basis.clone(),
        on_continue: on_continue.clone(),
    }));

    for (comp_id, comp_name, elem_count) in components {
        rows.push(wizard_component_row(
            &db, &selection, comp_id, comp_name, elem_count,
        ));
    }

    rows
}

/// One component's line in the wizard: its selection summary, cascading into
/// the element checkboxes. Shared by the unfiltered list and the completion
/// provider so a query changes what is offered, never what a row does.
fn wizard_component_row(
    db: &Arc<DB>,
    selection: &Arc<Mutex<TraceSelection>>,
    comp_id: ComponentId,
    comp_name: String,
    elem_count: usize,
) -> Box<dyn InspectorRow> {
    let sel_for_summary = selection.clone();
    let sel_for_cascade = selection.clone();
    let db_for_cascade = db.clone();
    let name_for_cascade = comp_name.clone();
    Box::new(NavRow::with_dynamic_summary(
        SharedString::from(comp_name),
        Box::new(move |_cx| {
            let n = sel_for_summary.lock().unwrap().count_for(comp_id);
            if n == 0 {
                SharedString::new_static("")
            } else if n == elem_count {
                SharedString::new_static("all")
            } else {
                SharedString::from(format!("{n} selected"))
            }
        }),
        Box::new(move |_cx| {
            element_page_rows(
                db_for_cascade.clone(),
                comp_id,
                name_for_cascade.clone(),
                elem_count,
                sel_for_cascade.clone(),
            )
        }),
    ))
}

fn element_page_rows(
    db: Arc<DB>,
    comp_id: ComponentId,
    comp_name: String,
    elem_count: usize,
    selection: Arc<Mutex<TraceSelection>>,
) -> Vec<Box<dyn InspectorRow>> {
    let elem_names = element_names_for_component(&db, comp_id);
    let elem_names = if elem_names.is_empty() {
        vec!["value".to_string()]
    } else {
        elem_names
    };

    {
        let mut sel = selection.lock().unwrap();
        if !sel.has_component(comp_id) {
            sel.set_all(comp_id, elem_count, true);
        }
    }

    let mut rows: Vec<Box<dyn InspectorRow>> = Vec::new();
    // Pinned back-affordance mirroring Escape/Backspace as a clickable row.
    rows.push(Box::new(
        CommandRow::action("Done", Arc::new(|_, _| RowAction::Pop)).pinned(),
    ));

    for (idx, elem_name) in elem_names.into_iter().enumerate() {
        let display = if elem_name.is_empty() {
            format!("[{}]", idx)
        } else {
            elem_name
        };
        let label = SharedString::from(format!("{}.{}", comp_name, display));
        let sel_v = selection.clone();
        let sel_t = selection.clone();
        rows.push(Box::new(BoolRow::dynamic(
            label,
            Arc::new(move |_cx| sel_v.lock().unwrap().contains(comp_id, idx)),
            Arc::new(move |checked, _w, _cx| {
                sel_t.lock().unwrap().set_index(comp_id, idx, checked);
            }),
        )));
    }

    rows
}

/// Pinned commit row for the component-list page. Shows the current trace
/// count in its label; on activation either dismisses the inspector
/// (after handing the built [`Trace`]s to a callback) or cascades into a
/// view page, depending on [`ContinueAction`]. Activating with an empty
/// selection is a no-op.
struct ContinueRow {
    selection: Arc<Mutex<TraceSelection>>,
    db: Arc<DB>,
    color_basis: ColorBasis,
    on_continue: ContinueAction,
}

impl InspectorRow for ContinueRow {
    fn label(&self) -> &str {
        "Continue"
    }

    fn consumes_search(&self) -> bool {
        true
    }

    fn render_row(
        &self,
        row_ix: usize,
        selected: bool,
        _window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let theme = theme(cx);
        let n = self.selection.lock().unwrap().total_traces();
        let text = if n == 0 {
            SharedString::new_static("Continue")
        } else {
            SharedString::from(format!("Continue ({n} traces)"))
        };
        row_base(row_ix, selected, cx)
            .child(row_label(text, theme.text_primary))
            .into_any_element()
    }

    fn activate(&mut self, window: &mut Window, cx: &mut App) -> RowAction {
        let traces = {
            let sel = self.selection.lock().unwrap();
            if sel.total_traces() == 0 {
                return RowAction::Handled;
            }
            build_traces(&self.db, &sel, &self.color_basis, cx)
        };
        match &self.on_continue {
            ContinueAction::Dismiss(on_select) => {
                on_select(traces, window, cx);
                RowAction::Dismiss
            }
            ContinueAction::CascadeView(build) => RowAction::CascadeView(build(traces, cx)),
        }
    }
}

/// One trace per element of an expression's output.
///
/// The output of `=omega_b * 100` is whatever the arithmetic produced — a
/// vector in, a vector out — so it is plotted exactly as the component it was
/// derived from would be, with each element on its own line. Collapsing it to
/// element zero is what makes broadcasting look like it did not happen.
pub(crate) fn expression_traces(
    session: &crate::Session,
    component: ComponentId,
    text: &str,
    color_basis: &ColorBasis,
    cx: &App,
) -> Vec<Trace> {
    let theme = theme(cx);
    let base = (color_basis)(cx);
    expression_elements(session.db(), component, text)
        .into_iter()
        .map(|(index, label)| {
            let color = theme.line_colors[(base + index) % theme.line_colors.len()];
            let mut trace = Trace::new(component, index, color);
            trace.label = SharedString::from(label);
            trace.source = crate::data_binding::Binding::selected(component, text, session, cx);
            trace
        })
        .collect()
}

/// Which elements of an expression's output get plotted, and what each is
/// called. Separated from the colours so the rule can be checked without a
/// window.
pub(crate) fn expression_elements(
    db: &DB,
    component: ComponentId,
    text: &str,
) -> Vec<(usize, String)> {
    let body = crate::dynamic::expressions::body(text);
    let mut elements = element_names_for_component(db, component);
    if elements.is_empty() {
        elements.push(String::new());
    }
    elements
        .into_iter()
        .enumerate()
        .map(|(index, element)| {
            let label = match element.is_empty() {
                true => body.to_string(),
                false => format!("{body}.{element}"),
            };
            (index, label)
        })
        .collect()
}

fn build_traces(db: &DB, sel: &TraceSelection, color_basis: &ColorBasis, cx: &App) -> Vec<Trace> {
    let theme = theme(cx);
    let base = (color_basis)(cx);
    let names = list_components(db);
    let name_for = |id: ComponentId| -> String {
        names
            .iter()
            .find(|(c, _)| *c == id)
            .map(|(_, n)| n.clone())
            .unwrap_or_default()
    };
    let mut out = Vec::new();
    for (comp_id, indices) in &sel.by_component {
        if indices.is_empty() {
            continue;
        }
        let comp_name = name_for(*comp_id);
        let elem_names = element_names_for_component(db, *comp_id);
        for &idx in indices {
            let elem_name = elem_names.get(idx).cloned().unwrap_or_default();
            let display = if elem_name.is_empty() {
                format!("[{}]", idx)
            } else {
                elem_name
            };
            let color = theme.line_colors[(base + out.len()) % theme.line_colors.len()];
            let mut t = Trace::new(*comp_id, idx, color);
            t.label = SharedString::from(format!("{}.{}", comp_name, display));
            out.push(t);
        }
    }
    out
}

/// Default element names for a tensor shape.
///
/// Axes consume letters in order from `NAMES` (x, y, z, w, u, v, s, t);
/// once exhausted the numeric index is used. A rank-0 scalar yields a
/// single empty string so callers can substitute `"value"`.
///
/// Example: `[3]` → `["x", "y", "z"]`; `[2, 2]` → `["xx", "xy", "yx", "yy"]`.
pub(crate) fn element_names(shape: &[usize]) -> Vec<String> {
    fn walk(shape: &[usize], prefix: &str, out: &mut Vec<String>) {
        if shape.is_empty() {
            out.push(prefix.to_string());
            return;
        }
        const NAMES: [char; 8] = ['x', 'y', 'z', 'w', 'u', 'v', 's', 't'];
        for x in 0..shape[0] {
            let mut elem = prefix.to_string();
            if let Some(c) = NAMES.get(x) {
                elem.push(*c);
            } else {
                elem.push_str(&x.to_string());
            }
            walk(&shape[1..], &elem, out);
        }
    }
    let mut out = Vec::new();
    walk(shape, "", &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dynamic::expressions;
    use metor_db::ComponentSchema;
    use metor_proto::types::PrimType;

    fn db_with(components: &[(&str, &[usize])]) -> (Arc<DB>, tempfile::TempDir) {
        let temp = tempfile::tempdir().unwrap();
        let db = DB::create(temp.path().join("db")).unwrap();
        for (name, dim) in components {
            let id = ComponentId::new(name);
            db.with_state_mut(|s| {
                s.insert_component(id, ComponentSchema::new(PrimType::F64, *dim), &db.path)
            })
            .unwrap();
            let mut metadata = metor_proto_wkt::ComponentMetadata {
                component_id: id,
                name: name.to_string(),
                metadata: Default::default(),
            };
            use metor_proto_wkt::MetadataExt;
            metadata.set("source", "test");
            db.with_state_mut(|s| s.set_component_metadata(metadata, &db.path))
                .unwrap();
        }
        (Arc::new(db), temp)
    }

    fn picked() -> (OnChannel, Arc<Mutex<Option<Channel>>>) {
        let slot: Arc<Mutex<Option<Channel>>> = Default::default();
        let sink = slot.clone();
        let on_pick: OnChannel = Arc::new(move |channel, _window, _cx| {
            *sink.lock().unwrap() = Some(channel);
            RowAction::Pop
        });
        (on_pick, slot)
    }

    /// A scalar commits from its own row; a vector drills into elements.
    #[gpui::test]
    fn a_component_pick_lands_on_one_element(cx: &mut gpui::TestAppContext) {
        let (db, _temp) = db_with(&[("adcs.rate", &[]), ("adcs.omega_b", &[3])]);
        let cx = cx.add_empty_window();
        cx.update(|window, cx| {
            metor_gpui::set_theme(cx, Arc::new(metor_gpui::DARK.clone()));
            let (on_pick, slot) = picked();
            let session = crate::Session::new(db.clone(), cx);
            let mut rows = channel_picker_rows(session, "Pick", on_pick);

            let scalar = rows.iter_mut().find(|r| r.label() == "adcs.rate").unwrap();
            assert!(matches!(scalar.activate(window, cx), RowAction::Pop));
            let channel = slot
                .lock()
                .unwrap()
                .take()
                .expect("a scalar commits at once");
            assert_eq!((channel.element, channel.label.as_str()), (0, "adcs.rate"));

            let vector = rows
                .iter_mut()
                .find(|r| r.label() == "adcs.omega_b")
                .unwrap();
            let RowAction::Cascade(mut elements) = vector.activate(window, cx) else {
                panic!("a vector drills into its elements");
            };
            assert!(matches!(elements[2].activate(window, cx), RowAction::Pop));
            let channel = slot.lock().unwrap().take().expect("an element commits");
            assert_eq!(channel.component, ComponentId::new("adcs.omega_b"));
            assert_eq!(
                (channel.element, channel.label.as_str()),
                (2, "adcs.omega_b.z")
            );
        });
    }

    /// An expression over a vector cascades into its elements, and the pick
    /// made there still holds the expression's running handle — the compute
    /// row's own share is long gone by then.
    #[gpui::test]
    fn an_expression_pick_carries_its_handle_into_the_element_page(cx: &mut gpui::TestAppContext) {
        let (db, _temp) = db_with(&[("adcs.omega_b", &[3])]);
        let cx = cx.add_empty_window();
        cx.update(|window, cx| {
            metor_gpui::set_theme(cx, Arc::new(metor_gpui::DARK.clone()));
            let session = crate::Session::new(db.clone(), cx);
            let (on_pick, slot) = picked();
            let rows = channel_picker_rows(session.clone(), "Pick", on_pick);
            let provider = rows.iter().find(|r| r.label() == "Expression").unwrap();
            let mut page = provider
                .query_rows("adcs.omega_b * 2.0", 18, cx)
                .expect("a query takes the page");
            let compute = page.iter_mut().find(|r| r.label() == "compute").unwrap();
            let RowAction::Cascade(mut elements) = compute.activate(window, cx) else {
                panic!("a vector expression drills into its elements");
            };
            assert_eq!(elements.len(), 3);
            assert!(matches!(elements[1].activate(window, cx), RowAction::Pop));
            let channel = slot.lock().unwrap().take().expect("an element commits");
            assert_eq!(channel.label, "adcs.omega_b * 2.0.y");
            assert!(
                channel.binding.expression_text().is_some(),
                "the pick must keep the expression computing"
            );
            assert!(expressions::running(channel.component, &session, cx).is_some());
        });
    }

    fn labels(rows: &[Box<dyn InspectorRow>]) -> Vec<String> {
        rows.iter().map(|r| r.label().to_string()).collect()
    }

    fn assert_collapsed_left_out(rows: &[Box<dyn InspectorRow>]) {
        let listed = labels(rows);
        assert!(listed.contains(&"cam.exposure".to_string()), "{listed:?}");
        for name in crate::views::image_view::tests::COLLAPSED {
            assert!(!listed.iter().any(|l| l == name), "{name} in {listed:?}");
        }
    }

    /// Components that do not expand never reach a picker, listed or
    /// searched.
    #[gpui::test]
    fn pickers_leave_collapsed_components_out(cx: &mut gpui::TestAppContext) {
        let (db, _temp) = crate::views::image_view::tests::image_db();
        let cx = cx.add_empty_window();
        cx.update(|_window, cx| {
            metor_gpui::set_theme(cx, Arc::new(metor_gpui::DARK.clone()));
            let session = crate::Session::new(db.clone(), cx);
            let (on_pick, _slot) = picked();
            let channel = channel_picker_rows(session.clone(), "Pick", on_pick);
            let on_select: OnTracesSelected = Arc::new(|_, _, _| {});
            let wizard = select_traces_wizard_rows(session.clone(), Arc::new(|_| 0), on_select);
            let component = component_picker_rows(session.clone(), |_, _, _| {});
            for rows in [channel, wizard, component] {
                assert_collapsed_left_out(&rows);
                let provider = rows.iter().find(|r| r.label() == "Expression").unwrap();
                assert_collapsed_left_out(&provider.query_rows("cam", 3, cx).expect("a search"));
            }
            assert_collapsed_left_out(&crate::inspector::edits::update_component_rows(session));
        });
    }
}
