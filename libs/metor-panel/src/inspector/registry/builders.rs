//! Row builders shared across default field-widget registrations.
//!
//! Keeps reusable shapes — `Override<T>`, `Option<T>`, component pickers,
//! trace wizards — in one place so `defaults.rs` stays a flat list of
//! registrations rather than a dumping ground of closures.

use std::collections::HashSet;
use std::sync::Arc;

use facet::Facet;
use gpui::{AnyEntity, App, SharedString};
use metor_proto::types::{ComponentId, PacketId};

use crate::inspector::rows::{CommandRow, ExpressionRow, InspectorRow, NavRow, RowAction};
use crate::plot_events::EventKindKey;
use crate::views::SampleSource;
use crate::views::list_plot::ListTrace;
use crate::views::spectrogram::SpectrogramTrace;
use crate::views::time_series::time_range::TimeRangeBehavior;
use crate::views::time_series::{EventOverlay, Override, Trace};
use crate::views::xy_plot::XyTrace;

use super::{EntityList, FieldBuildCtx};

/// First non-empty `SharedString` field of `value`, used as a list-item label
/// when no explicit label attribute is present.
pub(super) fn find_label_field<T: Facet<'static>>(value: &T) -> Option<SharedString> {
    let peek = facet::Peek::new(value);
    let peek_struct = peek.into_struct().ok()?;
    for (i, field_def) in peek_struct.ty().fields.iter().enumerate() {
        if field_def.shape().id == <SharedString as Facet>::SHAPE.id
            && let Ok(field_peek) = peek_struct.field(i)
            && let Ok(s) = field_peek.get::<SharedString>()
            && !s.is_empty()
        {
            return Some(s.clone());
        }
    }
    None
}

/// Rebind an already-placed view's `ComponentId` field.
///
/// The same picker the wizards offer, so rebinding accepts `=` exactly as
/// placing did: what the row hands back is the component the expression
/// publishes into, and the field takes a component id either way.
pub(super) fn build_component_picker(
    session: &crate::Session,
    any_entity: AnyEntity,
    idx: usize,
    _cx: &App,
) -> Vec<Box<dyn InspectorRow>> {
    let db = session.db();
    let commit: crate::inspector::rows::OnExpression = {
        let any_entity = any_entity.clone();
        Arc::new(move |id, _text, _w, cx| {
            crate::inspector::reflect::set_field::<ComponentId>(&any_entity, idx, id, cx);
            RowAction::Dismiss
        })
    };
    let mut rows: Vec<Box<dyn InspectorRow>> = vec![Box::new(ExpressionRow::new(
        session.clone(),
        commit.clone(),
        ExpressionRow::commit_component_row(commit),
        None,
    ))];
    rows.extend(
        crate::inspector::trace_picker::list_components(db)
            .into_iter()
            .map(|(id, name)| {
                let any_entity = any_entity.clone();
                Box::new(CommandRow::new(
                    SharedString::from(name),
                    Arc::new(move |_w, cx| {
                        crate::inspector::reflect::set_field::<ComponentId>(
                            &any_entity,
                            idx,
                            id,
                            cx,
                        );
                    }),
                )) as Box<dyn InspectorRow>
            }),
    );
    rows
}

/// Every data input commits its source and running owner as one value.
pub(super) fn build_binding_picker(
    session: &crate::Session,
    entity: AnyEntity,
    idx: usize,
) -> Vec<Box<dyn InspectorRow>> {
    use crate::data_binding::Binding;
    let target = entity.clone();
    let mut rows =
        crate::inspector::trace_picker::binding_picker_rows(session.clone(), move |binding, cx| {
            crate::inspector::reflect::set_field(&target, idx, binding, cx);
        });
    rows.push(Box::new(CommandRow::new(
        "Clear",
        Arc::new(move |_, cx| {
            crate::inspector::reflect::set_field(&entity, idx, Binding::default(), cx);
        }),
    )));
    rows
}

/// Name of the matching preset, or `None` when `value` is a custom range.
pub(super) fn preset_label(value: &TimeRangeBehavior) -> Option<&'static str> {
    TimeRangeBehavior::PRESETS
        .iter()
        .find(|(_, preset)| preset == value)
        .map(|(name, _)| *name)
}

/// Nav row for an [`Override<T>`] field.
///
/// Summary shows `Auto` or the formatted custom value; cascading into the
/// row exposes the typed value editor plus an "Auto" shortcut that restores
/// the automatic behavior.
pub(super) fn build_override_row<T>(
    label: SharedString,
    current: Override<T>,
    any_entity: AnyEntity,
    idx: usize,
    fmt_custom: impl Fn(&T) -> SharedString + 'static,
    value_row: impl Fn(SharedString, T, AnyEntity, usize) -> Box<dyn InspectorRow> + 'static,
) -> Box<dyn InspectorRow>
where
    T: Facet<'static> + Clone + Default + 'static,
{
    let summary = match &current {
        Override::Auto => SharedString::new_static("Auto"),
        Override::Custom(v) => fmt_custom(v),
    };
    let label_for_value = label.clone();
    Box::new(NavRow::new(
        label,
        summary,
        Box::new(move |cx| {
            let initial = crate::inspector::reflect::get_field::<Override<T>>(&any_entity, idx, cx)
                .unwrap_or(Override::Auto);
            let value_initial = match &initial {
                Override::Custom(v) => v.clone(),
                Override::Auto => T::default(),
            };
            let mut rows: Vec<Box<dyn InspectorRow>> = Vec::new();
            rows.push(value_row(
                label_for_value.clone(),
                value_initial,
                any_entity.clone(),
                idx,
            ));
            let auto_entity = any_entity.clone();
            rows.push(Box::new(CommandRow::new(
                "Auto",
                Arc::new(move |_w, cx| {
                    crate::inspector::reflect::set_field::<Override<T>>(
                        &auto_entity,
                        idx,
                        Override::Auto,
                        cx,
                    );
                }),
            )));
            rows
        }),
    ))
}

/// Nav row for an `Option<T>` field.
///
/// Only `Option<ComponentId>` has a populated picker today; other inner
/// types render as a passive `Set`/`None` summary so the walker doesn't
/// silently drop the field.
pub(super) fn build_option_row(
    ctx: &FieldBuildCtx,
    peek_option: facet::PeekOption<'_, '_>,
    any_entity: AnyEntity,
    field_idx: usize,
) -> Box<dyn InspectorRow> {
    let label = ctx.label.clone();
    let is_some = peek_option.is_some();
    let inner_shape = peek_option.def().t;
    let session = ctx.session.clone();

    let summary = if is_some {
        SharedString::from("Set")
    } else {
        SharedString::from("None")
    };

    Box::new(NavRow::new(
        label,
        summary,
        Box::new(move |_cx| {
            let mut rows: Vec<Box<dyn InspectorRow>> = Vec::new();

            if inner_shape.id != <ComponentId as Facet>::SHAPE.id {
                return rows;
            }

            if is_some {
                let any_entity = any_entity.clone();
                rows.push(Box::new(CommandRow::new(
                    "Clear",
                    Arc::new(move |_w, cx| {
                        crate::inspector::reflect::set_field::<Option<ComponentId>>(
                            &any_entity,
                            field_idx,
                            None,
                            cx,
                        );
                    }),
                )));
            } else {
                let any_expr = any_entity.clone();
                let commit: crate::inspector::rows::OnExpression =
                    Arc::new(move |id, _text, _w, cx| {
                        crate::inspector::reflect::set_field::<Option<ComponentId>>(
                            &any_expr,
                            field_idx,
                            Some(id),
                            cx,
                        );
                        RowAction::Dismiss
                    });
                rows.push(Box::new(ExpressionRow::new(
                    session.clone(),
                    commit.clone(),
                    ExpressionRow::commit_component_row(commit),
                    None,
                )));
                for (id, name) in crate::inspector::trace_picker::list_components(session.db()) {
                    let any_entity = any_entity.clone();
                    rows.push(Box::new(CommandRow::new(
                        SharedString::from(name),
                        Arc::new(move |_w, cx| {
                            crate::inspector::reflect::set_field::<Option<ComponentId>>(
                                &any_entity,
                                field_idx,
                                Some(id),
                                cx,
                            );
                        }),
                    )));
                }
            }

            rows
        }),
    ))
}

/// Trace-creation wizard for the "Add" button on a `LinePlot`'s trace list.
///
/// Drills through component → element selection and appends the resulting
/// traces to the parent plot. The color basis starts at the parent's
/// existing trace count so palette colors continue contiguously.
pub(super) fn build_trace_add_wizard(
    list: EntityList<Trace>,
    session: &crate::Session,
    _cx: &App,
) -> Vec<Box<dyn InspectorRow>> {
    let basis = list.clone();
    crate::inspector::trace_picker::select_traces_wizard_rows(
        session.clone(),
        Arc::new(move |cx| basis.len(cx)),
        Arc::new(move |traces, _w, cx| list.append(traces, cx)),
    )
}

/// XY counterpart to [`build_trace_add_wizard`]. Drills through the
/// two-step picker and appends the resulting trace to the parent
/// `XyLinePlot`.
pub(super) fn build_xy_trace_add_wizard(
    list: EntityList<XyTrace>,
    session: &crate::Session,
    _cx: &App,
) -> Vec<Box<dyn InspectorRow>> {
    let basis = list.clone();
    crate::views::xy_plot::trace_picker::select_xy_trace_wizard_rows(
        session.clone(),
        Arc::new(move |cx| basis.len(cx)),
        Arc::new(move |trace, _w, cx| list.append(vec![trace], cx)),
    )
}

/// List-plot counterpart to [`build_trace_add_wizard`]. Drills through
/// the single-page picker and appends the resulting trace to the parent
/// `ListLinePlot`.
pub(super) fn build_list_trace_add_wizard(
    list: EntityList<ListTrace>,
    session: &crate::Session,
    _cx: &App,
) -> Vec<Box<dyn InspectorRow>> {
    let basis = list.clone();
    crate::views::list_plot::trace_picker::select_list_trace_wizard_rows(
        session.clone(),
        Arc::new(move |cx| basis.len(cx)),
        Arc::new(move |trace, _w, cx| list.append(vec![trace], cx)),
    )
}

/// Spectrogram counterpart to [`build_list_trace_add_wizard`]. There is no
/// colour basis to carry: a spectrogram source is coloured by its colormap.
pub(super) fn build_spectrogram_trace_add_wizard(
    list: EntityList<SpectrogramTrace>,
    session: &crate::Session,
    _cx: &App,
) -> Vec<Box<dyn InspectorRow>> {
    crate::views::spectrogram::trace_picker::select_spectrogram_trace_wizard_rows(
        session.clone(),
        Arc::new(move |trace, _w, cx| list.append(vec![trace], cx)),
    )
}

/// Samples-table counterpart to [`build_trace_add_wizard`]: a component is
/// added whole, so the page checks components rather than elements.
pub(super) fn build_sample_source_add_wizard(
    list: EntityList<SampleSource>,
    session: &crate::Session,
    _cx: &App,
) -> Vec<Box<dyn InspectorRow>> {
    let source_session = session.clone();
    crate::views::samples_table::add_sources_rows(
        session.clone(),
        Arc::new(move |bindings, cx| {
            let sources = bindings
                .into_iter()
                .map(|binding| SampleSource::new(binding, source_session.clone()))
                .collect();
            list.append(sources, cx);
        }),
    )
}

/// Event-overlay wizard for the "Add" button on a `LinePlot`'s event-overlay
/// list. Lists the built-in kinds not yet on the plot, then the recorded
/// message channels the built-ins don't claim (and that aren't already added).
pub(super) fn build_event_overlay_wizard(
    list: EntityList<EventOverlay>,
    session: &crate::Session,
    cx: &App,
) -> Vec<Box<dyn InspectorRow>> {
    let db = session.db();
    let registry = session.events().read(cx);
    // Keys already on the plot, hidden or not, so a kind isn't offered twice.
    let existing: HashSet<EventKindKey> = list.items(cx).iter().map(|o| o.read(cx).key).collect();

    let mut rows: Vec<Box<dyn InspectorRow>> = Vec::new();

    // Built-in sources not yet added, in registry order.
    for source in registry.builtins() {
        let key = source.key();
        if existing.contains(&key) {
            continue;
        }
        rows.push(overlay_command_row(list.clone(), source.name(cx), key));
    }

    // Recorded message channels the built-ins don't claim.
    let claimed = registry.claimed();
    let mut msgs: Vec<(PacketId, SharedString)> = db.with_state(|state| {
        state
            .msg_log_iter()
            .filter_map(|(id, meta)| {
                if claimed.contains(&id) || existing.contains(&EventKindKey::Msg(id)) {
                    return None;
                }
                let label = match meta {
                    Some(meta) if !meta.name.is_empty() => SharedString::from(meta.name.clone()),
                    _ => SharedString::from(crate::plot_events::msg_label(id)),
                };
                Some((id, label))
            })
            .collect()
    });
    msgs.sort_by(|a, b| a.1.cmp(&b.1));
    for (id, label) in msgs {
        rows.push(overlay_command_row(
            list.clone(),
            label,
            EventKindKey::Msg(id),
        ));
    }

    rows
}

/// One picker row that appends an [`EventOverlay`] for `key` to the plot.
fn overlay_command_row(
    list: EntityList<EventOverlay>,
    label: SharedString,
    key: EventKindKey,
) -> Box<dyn InspectorRow> {
    Box::new(CommandRow::new(
        label.clone(),
        Arc::new(move |_w, cx| list.append(vec![EventOverlay::new(label.clone(), key)], cx)),
    ))
}
