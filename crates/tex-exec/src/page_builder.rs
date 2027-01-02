//! TeX.web page-builder accounting for outer vertical contributions.

use crate::cmd::{CommandState, FatalError};
use tex_state::Universe;
use tex_state::diagnostic::{Diagnostic, DiagnosticEffects};
use tex_state::env::banks::{DimenParam, GlueParam, IntParam};
use tex_state::glue::{GlueSpec, Order};
use tex_state::node::{GlueKind, Node};
use tex_state::node_view::NodeView;
use tex_state::page::{
    AWFUL_BAD, DEPLORABLE, EJECT_PENALTY, INF_PENALTY, PageContents, PageDimension, PageInsertion,
    PageInsertionStatus,
};
use tex_state::scaled::{Scaled, nx_plus_y, x_over_n};
use tex_typeset::{INF_BAD, VerticalBreakError, badness, vert_break};

use crate::{ExecError, diagnostics};

#[cfg(test)]
pub(crate) fn build_page_without_error_context(stores: &mut Universe) -> Result<(), ExecError> {
    let mut diagnostic_effects = DiagnosticEffects::new();
    build_page_impl(
        stores,
        &mut diagnostic_effects,
        PageDiagnosticContext::Rendered(""),
    )
}

/// Runs TeX82's page builder with borrowed access to the command whose
/// contribution triggered it. The live §82 input display is rendered only if
/// page building actually publishes a diagnostic.
pub(crate) fn build_page(
    stores: &mut Universe,
    diagnostic_effects: &mut DiagnosticEffects,
    command: &CommandState,
) -> Result<(), ExecError> {
    build_page_impl(
        stores,
        diagnostic_effects,
        PageDiagnosticContext::Live(command),
    )
}

/// Runs page building with context already detached by a real command,
/// suspension, or publication boundary.
pub(crate) fn build_page_with_error_context(
    stores: &mut Universe,
    diagnostic_effects: &mut DiagnosticEffects,
    error_context: &str,
) -> Result<(), ExecError> {
    build_page_impl(
        stores,
        diagnostic_effects,
        PageDiagnosticContext::Rendered(error_context),
    )
}

pub(crate) fn build_page_with_diagnostic_context(
    stores: &mut Universe,
    diagnostic_effects: &mut DiagnosticEffects,
    diagnostic_context: &diagnostics::ExecutionDiagnosticContext<'_>,
) -> Result<(), ExecError> {
    build_page_impl(
        stores,
        diagnostic_effects,
        PageDiagnosticContext::from(diagnostic_context),
    )
}

enum PageDiagnosticContext<'a> {
    Live(&'a CommandState),
    Rendered(&'a str),
}

impl Clone for PageDiagnosticContext<'_> {
    fn clone(&self) -> Self {
        *self
    }
}

impl Copy for PageDiagnosticContext<'_> {}

impl<'a> From<&'a diagnostics::ExecutionDiagnosticContext<'_>> for PageDiagnosticContext<'a> {
    fn from(context: &'a diagnostics::ExecutionDiagnosticContext<'_>) -> Self {
        match context.output_context() {
            diagnostics::DiagnosticOutputContext::Rendered(text) => Self::Rendered(text),
            diagnostics::DiagnosticOutputContext::Live(command) => Self::Live(command),
        }
    }
}

impl PageDiagnosticContext<'_> {
    fn render(self, stores: &Universe) -> String {
        let rendered = match self {
            Self::Live(command) => command.output_open_context(stores),
            Self::Rendered(context) => context.to_owned(),
        };
        #[cfg(test)]
        PAGE_CONTEXT_RENDER_MEASUREMENT.with(|measurement| {
            let mut measurement = measurement.get();
            measurement.renders += 1;
            measurement.owned_allocations += usize::from(rendered.capacity() != 0);
            measurement.owned_bytes += rendered.capacity();
            PAGE_CONTEXT_RENDER_MEASUREMENT.set(measurement);
        });
        rendered
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct PageContextRenderMeasurement {
    pub(crate) renders: usize,
    pub(crate) owned_allocations: usize,
    pub(crate) owned_bytes: usize,
}

#[cfg(test)]
thread_local! {
    static PAGE_CONTEXT_RENDER_MEASUREMENT: std::cell::Cell<PageContextRenderMeasurement> =
        const {
            std::cell::Cell::new(PageContextRenderMeasurement {
                renders: 0,
                owned_allocations: 0,
                owned_bytes: 0,
            })
        };
}

#[cfg(test)]
pub(crate) fn reset_page_context_render_measurement() {
    PAGE_CONTEXT_RENDER_MEASUREMENT.set(PageContextRenderMeasurement::default());
}

#[cfg(test)]
pub(crate) fn page_context_render_measurement() -> PageContextRenderMeasurement {
    PAGE_CONTEXT_RENDER_MEASUREMENT.get()
}

fn build_page_impl(
    stores: &mut Universe,
    diagnostic_effects: &mut DiagnosticEffects,
    diagnostic_context: PageDiagnosticContext<'_>,
) -> Result<(), ExecError> {
    build_page_cold(stores, diagnostic_effects, diagnostic_context)
}

fn build_page_cold(
    stores: &mut Universe,
    diagnostic_effects: &mut DiagnosticEffects,
    diagnostic_context: PageDiagnosticContext<'_>,
) -> Result<(), ExecError> {
    if stores.page().fire_up().is_some() {
        return Ok(());
    }

    while let Some(node) = stores
        .page()
        .contribution_front()
        .map(|node| node.to_owned())
    {
        if !matches!(
            node,
            Node::HList(_)
                | Node::VList(_)
                | Node::Rule { .. }
                | Node::Glue { .. }
                | Node::Kern { .. }
                | Node::Penalty(_)
                | Node::Ins { .. }
                | Node::Whatsit(_)
                | Node::Mark { .. }
        ) {
            return Err(ExecError::Fatal(FatalError::confusion("page")));
        }
        stores.page_mut().update_last_from_node(&node);
        match node {
            Node::HList(_) | Node::VList(_) | Node::Rule { .. } => {
                if !stores.page().contents().has_box() {
                    initialize_page_with_topskip(stores, diagnostic_effects, &node)?;
                    continue;
                }
                prepare_box_or_rule(stores, &node)?;
                contribute_front(stores)?;
            }
            Node::Glue { ref spec, .. } => {
                if !stores.page().contents().has_box() {
                    discard_front(stores);
                } else if stores
                    .page()
                    .current_page_tail()
                    .is_some_and(precedes_break)
                {
                    check_break(stores, diagnostic_effects, 0)?;
                    if stores.page().fire_up().is_some() {
                        return Ok(());
                    }
                    let node =
                        update_glue_or_kern(stores, diagnostic_effects, &node, diagnostic_context)?;
                    contribute_front_as(stores, node)?;
                } else {
                    let _ = spec;
                    let node =
                        update_glue_or_kern(stores, diagnostic_effects, &node, diagnostic_context)?;
                    contribute_front_as(stores, node)?;
                }
            }
            Node::Kern { .. } => {
                if !stores.page().contents().has_box() {
                    discard_front(stores);
                } else if stores.page().contribution_second().is_none() {
                    return Ok(());
                } else if matches!(
                    stores.page().contribution_second(),
                    Some(tex_state::NodeView::Glue { .. })
                ) {
                    check_break(stores, diagnostic_effects, 0)?;
                    if stores.page().fire_up().is_some() {
                        return Ok(());
                    }
                    let node =
                        update_glue_or_kern(stores, diagnostic_effects, &node, diagnostic_context)?;
                    contribute_front_as(stores, node)?;
                } else {
                    let node =
                        update_glue_or_kern(stores, diagnostic_effects, &node, diagnostic_context)?;
                    contribute_front_as(stores, node)?;
                }
            }
            Node::Penalty(penalty) => {
                if !stores.page().contents().has_box() {
                    discard_front(stores);
                } else {
                    check_break(stores, diagnostic_effects, penalty)?;
                    if stores.page().fire_up().is_some() {
                        return Ok(());
                    }
                    contribute_front(stores)?;
                }
            }
            Node::Ins { .. } => {
                if stores.page().contents() == PageContents::Empty {
                    freeze_page_specs(stores, diagnostic_effects, PageContents::InsertsOnly);
                }
                let node = prepare_insertion_with_context(
                    stores,
                    diagnostic_effects,
                    &node,
                    diagnostic_context,
                )?
                .unwrap_or(node);
                contribute_front_as(stores, node)?;
            }
            Node::Whatsit(_)
                if !stores.page().contents().has_box()
                    && crate::splitting::is_page_top_discardable((&node).into()) =>
            {
                discard_front(stores);
            }
            Node::Whatsit(_) | Node::Mark { .. } => {
                contribute_front(stores)?;
            }
            _ => return Err(ExecError::Fatal(FatalError::confusion("page"))),
        }
    }
    Ok(())
}

fn prepare_insertion_with_context(
    stores: &mut Universe,
    diagnostic_effects: &mut DiagnosticEffects,
    node: &Node,
    diagnostic_context: PageDiagnosticContext<'_>,
) -> Result<Option<Node>, ExecError> {
    let Node::Ins {
        class,
        size,
        split_max_depth,
        floating_penalty,
        content,
        ..
    } = node
    else {
        return Ok(None);
    };

    let mut insertion = match stores.page().page_insertion(*class) {
        Some(insertion) => insertion,
        None => create_page_insertion(stores, diagnostic_effects, *class, diagnostic_context)?,
    };
    let mut replacement = None;

    match insertion.status() {
        PageInsertionStatus::SplitUp { .. } => {
            add_insert_penalty(stores, *floating_penalty);
        }
        PageInsertionStatus::Inserting => {
            let current_index = stores.page().current_page_len();
            insertion.set_last_ins_index(Some(current_index));
            let delta = insertion_delta(stores)?;
            let scaled_size = scaled_insertion_size(
                *size,
                stores
                    .count(*class)
                    .expect("insertion count register is admitted"),
            )?;
            if ((scaled_size.raw() <= 0) || scaled_size <= delta)
                && add(insertion.height(), *size)? <= stores.dimen(*class)
            {
                let goal = sub(
                    stores.page().dimension(PageDimension::Goal, false),
                    scaled_size,
                )?;
                stores.page_mut().set_dimension(PageDimension::Goal, goal);
                insertion.set_height(add(insertion.height(), *size)?);
            } else {
                replacement = split_page_insertion(
                    stores,
                    diagnostic_effects,
                    &mut insertion,
                    current_index,
                    node,
                    content.clone(),
                    *split_max_depth,
                    diagnostic_context,
                )?;
            }
        }
    }

    stores.page_mut().upsert_page_insertion(insertion);
    Ok(replacement)
}

fn create_page_insertion(
    stores: &mut Universe,
    diagnostic_effects: &mut DiagnosticEffects,
    class: u16,
    diagnostic_context: PageDiagnosticContext<'_>,
) -> Result<PageInsertion, ExecError> {
    let existing_height =
        insertion_box_size_with_context(stores, diagnostic_effects, class, diagnostic_context)?;
    let insertion = PageInsertion::new(class, existing_height);
    let scaled_height = scaled_insertion_size(
        existing_height,
        stores
            .count(class)
            .expect("insertion count register is admitted"),
    )?;
    let skip = stores
        .glue_register(class)
        .expect("insertion skip register is admitted")
        .map_or(GlueSpec::ZERO, |id| stores.glue(id));
    let goal = sub(
        stores.page().dimension(PageDimension::Goal, false),
        scaled_height,
    )?;
    let goal = sub(goal, skip.width)?;
    stores.page_mut().set_dimension(PageDimension::Goal, goal);
    add_glue_stretch(stores, skip)?;
    let shrink = add(
        stores.page().dimension(PageDimension::Shrink, false),
        skip.shrink,
    )?;
    stores
        .page_mut()
        .set_dimension(PageDimension::Shrink, shrink);
    if skip.shrink_order != Order::Normal && skip.shrink.raw() != 0 {
        let diagnostic_context =
            diagnostics::ExecutionDiagnosticContext::source_free(diagnostic_context.render(stores));
        diagnostics::report_insertion_skip_infinite_shrinkage(
            stores,
            diagnostic_effects,
            class,
            &diagnostic_context,
        )?;
    }
    Ok(insertion)
}

fn insertion_box_size_with_context(
    stores: &mut Universe,
    diagnostic_effects: &mut DiagnosticEffects,
    class: u16,
    diagnostic_context: PageDiagnosticContext<'_>,
) -> Result<Scaled, ExecError> {
    let Some(list) =
        ensure_insertion_vbox_with_context(stores, diagnostic_effects, class, diagnostic_context)?
    else {
        return Ok(Scaled::from_raw(0));
    };
    let Some(node) = stores
        .page_node_list(&list)
        .expect("insertion box was copied into the live page arena")
        .nodes()
        .first()
    else {
        return Ok(Scaled::from_raw(0));
    };
    match node {
        tex_state::node_view::NodeView::VList(box_node) => add(box_node.height, box_node.depth),
        _ => Ok(Scaled::from_raw(0)),
    }
}

/// TeX82 §993's `ensure_vbox`, used both when a class first reaches the page
/// and when §1018 prepares insertion queues during `fire_up`.
fn ensure_insertion_vbox_with_context(
    stores: &mut Universe,
    diagnostic_effects: &mut DiagnosticEffects,
    class: u16,
    diagnostic_context: PageDiagnosticContext<'_>,
) -> Result<Option<tex_state::page_node_arena::PageListId>, ExecError> {
    let Some(list) = stores.copy_box_to_page(class) else {
        return Ok(None);
    };
    if !matches!(
        stores
            .page_node_list(&list)
            .expect("box was copied into the live page arena")
            .nodes()
            .first(),
        Some(tex_state::node_view::NodeView::HList(_))
    ) {
        return Ok(Some(list));
    }

    // Production page building borrows the contributing command and renders
    // §82's live display only after this diagnostic branch is selected.
    // Explicit suspension/publication boundaries instead lend their already
    // detached text through the same short-lived capability.
    let context = diagnostic_context.render(stores);
    crate::error_report::report_ordered_error(
        stores,
        diagnostic_effects,
        "Insertions can only be added to a vbox",
        &[
            "Tut tut: You're trying to \\insert into a",
            "\\box register that now contains an \\hbox.",
            "Proceed, and I'll discard its present contents.",
        ],
        context,
    )?;
    // TeX82 §993's `box_error` continues after `error`: it enters a diagnostic
    // scope, identifies the rejected box, and applies `show_box` before
    // flushing the register. `show_box` starts with §182's structural newline.
    let text =
        crate::node_dump::dump_page_list(stores, list, crate::node_dump::DumpConfig::read(stores));
    // §199's `box_error` tail is a diagnostic scope, not an ordinary live
    // print. It is therefore log-only when `\tracingonline<=0`; later live
    // reporters publish the operation-local collector at their explicit
    // synchronous-print bridge, retaining the same detection order.
    let mut diagnostic = stores.begin_diagnostic(diagnostic_effects);
    diagnostic
        .print_nl("The following box has been deleted:")
        .print_ln()
        .print_rendered(&text);
    diagnostic.end(true);
    // TeX82 §993 flushes the list and then assigns `box(n):=null` directly;
    // it does not call §275's `eq_define` or create a local save-stack entry.
    // Preserve the register's existing eq level while voiding its value.
    stores.clear_box_preserving_level(class);
    Ok(None)
}

pub(crate) fn ensure_insertion_vbox(
    stores: &mut Universe,
    diagnostic_effects: &mut DiagnosticEffects,
    class: u16,
    diagnostic_context: &diagnostics::ExecutionDiagnosticContext<'_>,
) -> Result<Option<tex_state::page_node_arena::PageListId>, ExecError> {
    ensure_insertion_vbox_with_context(
        stores,
        diagnostic_effects,
        class,
        PageDiagnosticContext::from(diagnostic_context),
    )
}

#[cfg(test)]
fn insertion_box_size(
    stores: &mut Universe,
    diagnostic_effects: &mut DiagnosticEffects,
    class: u16,
    diagnostic_context: &diagnostics::ExecutionDiagnosticContext<'_>,
) -> Result<Scaled, ExecError> {
    insertion_box_size_with_context(
        stores,
        diagnostic_effects,
        class,
        PageDiagnosticContext::from(diagnostic_context),
    )
}

#[cfg(test)]
fn prepare_insertion(
    stores: &mut Universe,
    diagnostic_effects: &mut DiagnosticEffects,
    node: &Node,
    diagnostic_context: &diagnostics::ExecutionDiagnosticContext<'_>,
) -> Result<Option<Node>, ExecError> {
    prepare_insertion_with_context(
        stores,
        diagnostic_effects,
        node,
        PageDiagnosticContext::from(diagnostic_context),
    )
}

fn insertion_delta(stores: &Universe) -> Result<Scaled, ExecError> {
    let delta = sub(
        stores.page().dimension(PageDimension::Goal, false),
        stores.page().dimension(PageDimension::Total, false),
    )?;
    let delta = sub(delta, stores.page().dimension(PageDimension::Depth, false))?;
    add(delta, stores.page().dimension(PageDimension::Shrink, false))
}

#[allow(clippy::too_many_arguments)] // Insertion splitting mirrors TeX's live insertion and split parameters.
fn split_page_insertion(
    stores: &mut Universe,
    diagnostic_effects: &mut DiagnosticEffects,
    insertion: &mut PageInsertion,
    current_index: usize,
    node: &Node,
    content: tex_state::page_node_arena::PageListId,
    split_max_depth: Scaled,
    diagnostic_context: PageDiagnosticContext<'_>,
) -> Result<Option<Node>, ExecError> {
    let class = insertion.class();
    let count = stores
        .count(class)
        .expect("insertion count register is admitted");
    let mut capacity = if count <= 0 {
        Scaled::MAX_DIMEN
    } else {
        let available = sub(
            sub(
                stores.page().dimension(PageDimension::Goal, false),
                stores.page().dimension(PageDimension::Total, false),
            )?,
            stores.page().dimension(PageDimension::Depth, false),
        )?;
        inverse_scaled_insertion_capacity(available, count)?
    };
    let remaining_cap = sub(stores.dimen(class), insertion.height())?;
    if capacity > remaining_cap {
        capacity = remaining_cap;
    }

    let content_nodes = stores
        .page_node_list(&content)
        .expect("insertion content belongs to the live page arena")
        .nodes();
    let split = vert_break(
        &crate::typeset_context::TypesetContext::new(stores),
        content_nodes,
        capacity,
        split_max_depth,
    )
    .map_err(vertical_break_error)?;
    let break_penalty = split.break_index.map_or(EJECT_PENALTY, |index| {
        content_nodes.get(index).map_or(0, |node| match node {
            tex_state::node_view::NodeView::Penalty(value) => value,
            _ => 0,
        })
    });
    let _ = content_nodes;
    if stores.int_param(IntParam::TRACING_PAGES) > 0 {
        trace_insertion_split(
            stores,
            diagnostic_effects,
            class,
            capacity,
            &split,
            break_penalty,
        );
    }
    let replacement = normalize_insert_content_shrink(
        stores,
        diagnostic_effects,
        node,
        content,
        &split.infinite_shrink_glue,
        diagnostic_context,
    )?;
    insertion.set_height(add(insertion.height(), split.best_height_plus_depth)?);
    let scaled_best = scaled_insertion_size(split.best_height_plus_depth, count)?;
    let goal = sub(
        stores.page().dimension(PageDimension::Goal, false),
        scaled_best,
    )?;
    stores.page_mut().set_dimension(PageDimension::Goal, goal);
    insertion.set_status(PageInsertionStatus::SplitUp {
        broken_ins_index: current_index,
        broken_at: split.break_index,
    });

    match split.break_index {
        None => add_insert_penalty(stores, EJECT_PENALTY),
        Some(index) => {
            let _ = index;
            add_insert_penalty(stores, break_penalty);
        }
    }
    Ok(replacement)
}

/// TeX82 §1012's insertion `vert_break` trace.
fn trace_insertion_split(
    stores: &mut Universe,
    diagnostic_effects: &mut DiagnosticEffects,
    class: u16,
    capacity: Scaled,
    split: &tex_typeset::VerticalBreak,
    penalty: i32,
) {
    let mut diagnostic = stores.begin_diagnostic(diagnostic_effects);
    diagnostic.print_nl("% split").print_int(i32::from(class));
    diagnostic.print(" to ").print_scaled(capacity);
    diagnostic
        .print_char(',')
        .print_scaled(split.best_height_plus_depth);
    diagnostic.print(" p=").print_int(penalty);
    diagnostic.end(false);
}

fn add_insert_penalty(stores: &mut Universe, penalty: i32) {
    let value = stores
        .page()
        .insert_penalties()
        .checked_add(penalty)
        .expect("page insertion penalty total overflow");
    stores
        .page_mut()
        .set_integer(tex_state::page::PageInteger::InsertPenalties, value);
}

pub(crate) fn scaled_insertion_size(size: Scaled, count: i32) -> Result<Scaled, ExecError> {
    if count == 1000 {
        return Ok(size);
    }
    let quotient = x_over_n(size, 1000)
        .map_err(|_| ExecError::ArithmeticOverflow)?
        .quotient;
    nx_plus_y(count, quotient, Scaled::from_raw(0)).map_err(|_| ExecError::ArithmeticOverflow)
}

fn inverse_scaled_insertion_capacity(size: Scaled, count: i32) -> Result<Scaled, ExecError> {
    if count == 1000 {
        return Ok(size);
    }
    let quotient = x_over_n(size, count)
        .map_err(|_| ExecError::ArithmeticOverflow)?
        .quotient;
    nx_plus_y(1000, quotient, Scaled::from_raw(0)).map_err(|_| ExecError::ArithmeticOverflow)
}

fn initialize_page_with_topskip(
    stores: &mut Universe,
    diagnostic_effects: &mut DiagnosticEffects,
    node: &Node,
) -> Result<(), ExecError> {
    if stores.page().contents() == PageContents::Empty {
        freeze_page_specs(stores, diagnostic_effects, PageContents::BoxThere);
    } else {
        stores.page_mut().set_contents(PageContents::BoxThere);
    }
    let top_skip = stores
        .glue_param(GlueParam::TOP_SKIP)
        .map_or(GlueSpec::ZERO, |id| stores.glue(id));
    let adjusted = GlueSpec {
        width: top_skip
            .width
            .checked_sub(vertical_height(node))
            .filter(|width| width.raw() > 0)
            .unwrap_or_else(|| Scaled::from_raw(0)),
        stretch: top_skip.stretch,
        stretch_order: top_skip.stretch_order,
        shrink: top_skip.shrink,
        shrink_order: top_skip.shrink_order,
    };
    let spec = adjusted;
    stores.page_mut().prepend_contribution(Node::Glue {
        origin: tex_state::node::GlueSpecOrigin::Owned,
        spec,
        kind: GlueKind::TopSkip,
        leader: None,
    });
    Ok(())
}

fn prepare_box_or_rule(stores: &mut Universe, node: &Node) -> Result<(), ExecError> {
    let total = add(
        stores.page().dimension(PageDimension::Total, false),
        stores.page().dimension(PageDimension::Depth, false),
    )?;
    let total = add(total, vertical_height(node))?;
    stores.page_mut().set_dimension(PageDimension::Total, total);
    stores
        .page_mut()
        .set_dimension(PageDimension::Depth, vertical_depth(node));
    Ok(())
}

fn update_glue_or_kern(
    stores: &mut Universe,
    diagnostic_effects: &mut DiagnosticEffects,
    node: &Node,
    diagnostic_context: PageDiagnosticContext<'_>,
) -> Result<Node, ExecError> {
    let mut replacement = None;
    let width = match node {
        Node::Kern { amount, .. } => *amount,
        Node::Glue {
            spec,
            kind,
            origin,
            leader,
        } => {
            let original = *spec;
            let spec =
                finite_page_shrink(stores, diagnostic_effects, original, diagnostic_context)?;
            replacement = Some(Node::Glue {
                origin: if spec == original {
                    *origin
                } else {
                    tex_state::node::GlueSpecOrigin::Owned
                },
                spec,
                kind: *kind,
                leader: leader.clone(),
            });
            add_glue_stretch(stores, spec)?;
            let shrink = add(
                stores.page().dimension(PageDimension::Shrink, false),
                spec.shrink,
            )?;
            stores
                .page_mut()
                .set_dimension(PageDimension::Shrink, shrink);
            spec.width
        }
        _ => return Ok(node.clone()),
    };
    let total = add(
        stores.page().dimension(PageDimension::Total, false),
        stores.page().dimension(PageDimension::Depth, false),
    )?;
    let total = add(total, width)?;
    stores.page_mut().set_dimension(PageDimension::Total, total);
    stores
        .page_mut()
        .set_dimension(PageDimension::Depth, Scaled::from_raw(0));
    Ok(replacement.unwrap_or_else(|| node.clone()))
}

fn finite_page_shrink(
    stores: &mut Universe,
    diagnostic_effects: &mut DiagnosticEffects,
    mut spec: GlueSpec,
    diagnostic_context: PageDiagnosticContext<'_>,
) -> Result<GlueSpec, ExecError> {
    if spec.shrink_order != Order::Normal && spec.shrink.raw() != 0 {
        let diagnostic_context =
            diagnostics::ExecutionDiagnosticContext::source_free(diagnostic_context.render(stores));
        diagnostics::report_page_infinite_shrinkage(
            stores,
            diagnostic_effects,
            &diagnostic_context,
        )?;
        spec.shrink_order = Order::Normal;
    }
    Ok(spec)
}

fn normalize_insert_content_shrink(
    stores: &mut Universe,
    diagnostic_effects: &mut DiagnosticEffects,
    insert_node: &Node,
    content: tex_state::page_node_arena::PageListId,
    indices: &[usize],
    diagnostic_context: PageDiagnosticContext<'_>,
) -> Result<Option<Node>, ExecError> {
    if indices.is_empty() {
        return Ok(None);
    }

    let content_nodes = stores
        .page_node_list(&content)
        .expect("insertion content belongs to the live page arena")
        .nodes();
    let mut replacements = Vec::new();
    for &index in indices {
        let Some(tex_state::node_view::NodeView::Glue {
            spec, kind, leader, ..
        }) = content_nodes.get(index)
        else {
            continue;
        };
        let mut finite = spec;
        if finite.shrink_order == Order::Normal || finite.shrink.raw() == 0 {
            continue;
        }
        finite.shrink_order = Order::Normal;
        replacements.push((index, finite, kind, leader));
    }
    let content_len = content_nodes.len();
    let _ = content_nodes;
    if replacements.is_empty() {
        return Ok(None);
    }
    let mut pieces = Vec::with_capacity(replacements.len().saturating_mul(2) + 1);
    let mut start = 0;
    for (index, spec, kind, leader) in replacements {
        let rendered_context =
            diagnostics::ExecutionDiagnosticContext::source_free(diagnostic_context.render(stores));
        diagnostics::report_split_infinite_shrinkage(
            stores,
            diagnostic_effects,
            &rendered_context,
        )?;
        if start < index {
            pieces.push(stores.slice_page_node_sequence(&content, start..index));
        }
        pieces.push(stores.construct_page_node(|destination| {
            destination.glue(spec, kind, tex_state::node::GlueSpecOrigin::Owned, leader);
        }));
        start = index + 1;
    }
    if start < content_len {
        pieces.push(stores.slice_page_node_sequence(&content, start..content_len));
    }
    let Node::Ins {
        class,
        size,
        split_top_skip,
        split_max_depth,
        floating_penalty,
        ..
    } = insert_node
    else {
        return Ok(None);
    };
    let content = stores.compose_page_node_sequences(&pieces);
    Ok(Some(Node::Ins {
        class: *class,
        size: *size,
        split_top_skip: *split_top_skip,
        split_max_depth: *split_max_depth,
        floating_penalty: *floating_penalty,
        content,
    }))
}

fn add_glue_stretch(stores: &mut Universe, spec: GlueSpec) -> Result<(), ExecError> {
    let dimension = match spec.stretch_order {
        Order::Normal => PageDimension::Stretch,
        Order::Fil => PageDimension::FilStretch,
        Order::Fill => PageDimension::FillStretch,
        Order::Filll => PageDimension::FilllStretch,
    };
    let value = add(stores.page().dimension(dimension, false), spec.stretch)?;
    stores.page_mut().set_dimension(dimension, value);
    Ok(())
}

/// tex.web §987's `freeze_page_specs`, including the `\tracingpages` report
/// its `stat` block prints.
fn freeze_page_specs(
    stores: &mut Universe,
    diagnostic_effects: &mut DiagnosticEffects,
    contents: PageContents,
) {
    let vsize = stores.dimen_param(DimenParam::V_SIZE);
    let max_depth = stores.dimen_param(DimenParam::MAX_DEPTH);
    stores.page_mut().freeze_specs(contents, vsize, max_depth);
    if stores.int_param(IntParam::TRACING_PAGES) > 0 {
        let goal = stores.page().dimension(PageDimension::Goal, false);
        let max_depth = stores.page().page_max_depth();
        let mut diagnostic = stores.begin_diagnostic(diagnostic_effects);
        diagnostic.print_nl("%% goal height=");
        diagnostic.print_scaled(goal);
        diagnostic.print(", max depth=");
        diagnostic.print_scaled(max_depth);
        diagnostic.end(false);
    }
}

/// tex.web §1006's "Display the page break cost", reached from §1005 once the
/// badness `b`, penalty `pi`, and cost `c` of a candidate breakpoint are known
/// and before `least_page_cost` is updated, so the trailing `#` marks the
/// champion the breakpoint is about to become.
fn trace_page_break_cost(
    stores: &mut Universe,
    diagnostic_effects: &mut DiagnosticEffects,
    badness: i32,
    penalty: i32,
    cost: i32,
) {
    let least_page_cost = stores.page().least_page_cost();
    let totals = [
        stores.page().dimension(PageDimension::Total, false),
        stores.page().dimension(PageDimension::Stretch, false),
        stores.page().dimension(PageDimension::FilStretch, false),
        stores.page().dimension(PageDimension::FillStretch, false),
        stores.page().dimension(PageDimension::FilllStretch, false),
        stores.page().dimension(PageDimension::Shrink, false),
    ];
    let goal = stores.page().dimension(PageDimension::Goal, false);
    let mut diagnostic = stores.begin_diagnostic(diagnostic_effects);
    diagnostic.print_nl("%");
    diagnostic.print(" t=");
    print_page_totals(&mut diagnostic, totals);
    diagnostic.print(" g=");
    diagnostic.print_scaled(goal);
    diagnostic.print(" b=");
    print_cost(&mut diagnostic, badness);
    diagnostic.print(" p=");
    diagnostic.print_int(penalty);
    diagnostic.print(" c=");
    print_cost(&mut diagnostic, cost);
    if cost <= least_page_cost {
        diagnostic.print_char('#');
    }
    diagnostic.end(false);
}

/// tex.web §985's `print_totals`.
fn print_page_totals(diagnostic: &mut Diagnostic<'_>, totals: [Scaled; 6]) {
    diagnostic.print_scaled(totals[0]);
    for (stretch, unit) in [
        (totals[1], ""),
        (totals[2], "fil"),
        (totals[3], "fill"),
        (totals[4], "filll"),
    ] {
        if stretch.raw() != 0 {
            diagnostic.print(" plus ");
            diagnostic.print_scaled(stretch);
            diagnostic.print(unit);
        }
    }
    let shrink = totals[5];
    if shrink.raw() != 0 {
        diagnostic.print(" minus ");
        diagnostic.print_scaled(shrink);
    }
}

/// tex.web §1006 prints `awful_bad` as `*` rather than as its numeric value.
fn print_cost(diagnostic: &mut Diagnostic<'_>, value: i32) {
    if value == AWFUL_BAD {
        diagnostic.print_char('*');
    } else {
        diagnostic.print_int(value);
    }
}

/// TeX82 §§1005--1007's candidate-cost and champion transition: a
/// candidate replaces the recorded break when its cost is equal to or below
/// `least_page_cost`, while only awful cost or an eject penalty fires the page.
fn check_break(
    stores: &mut Universe,
    diagnostic_effects: &mut DiagnosticEffects,
    penalty: i32,
) -> Result<(), ExecError> {
    if penalty >= INF_PENALTY {
        return Ok(());
    }
    let badness = page_badness(stores)?;
    let mut cost = if badness < AWFUL_BAD {
        if penalty <= EJECT_PENALTY {
            penalty
        } else if badness < INF_BAD {
            badness
                .checked_add(penalty)
                .and_then(|value| value.checked_add(stores.page().insert_penalties()))
                .ok_or(ExecError::ArithmeticOverflow)?
        } else {
            DEPLORABLE
        }
    } else {
        badness
    };
    if stores.page().insert_penalties() >= INF_PENALTY {
        cost = AWFUL_BAD;
    }
    if stores.int_param(IntParam::TRACING_PAGES) > 0 {
        trace_page_break_cost(stores, diagnostic_effects, badness, penalty, cost);
    }

    let break_index = stores.page().current_page_len();
    if cost <= stores.page().least_page_cost() {
        let goal = stores.page().dimension(PageDimension::Goal, false);
        stores.page_mut().record_best_break(break_index, goal, cost);
    }
    if cost == AWFUL_BAD || penalty <= EJECT_PENALTY {
        stores.page_mut().record_fire_up(break_index);
    }
    Ok(())
}

fn page_badness(stores: &Universe) -> Result<i32, ExecError> {
    let total = stores.page().dimension(PageDimension::Total, false);
    let goal = stores.page().dimension(PageDimension::Goal, false);
    if total < goal {
        if stores
            .page()
            .dimension(PageDimension::FilStretch, false)
            .raw()
            != 0
            || stores
                .page()
                .dimension(PageDimension::FillStretch, false)
                .raw()
                != 0
            || stores
                .page()
                .dimension(PageDimension::FilllStretch, false)
                .raw()
                != 0
        {
            Ok(0)
        } else {
            Ok(badness(
                sub(goal, total)?,
                stores.page().dimension(PageDimension::Stretch, false),
            ))
        }
    } else {
        let excess = sub(total, goal)?;
        if excess > stores.page().dimension(PageDimension::Shrink, false) {
            Ok(AWFUL_BAD)
        } else {
            Ok(badness(
                excess,
                stores.page().dimension(PageDimension::Shrink, false),
            ))
        }
    }
}

fn contribute_front(stores: &mut Universe) -> Result<(), ExecError> {
    ensure_max_depth(stores)?;
    if let Some(carrier) = stores.page_mut().pop_contribution_front() {
        stores.page_mut().push_current_page_carrier(carrier);
    }
    Ok(())
}

fn contribute_front_as(stores: &mut Universe, node: Node) -> Result<(), ExecError> {
    ensure_max_depth(stores)?;
    if let Some(carrier) = stores.page_mut().pop_contribution_front() {
        stores.page_mut().update_last_from_node(&node);
        stores
            .page_mut()
            .push_current_page_replacement(carrier, node);
    }
    Ok(())
}

fn discard_front(stores: &mut Universe) {
    if let Some(carrier) = stores.page_mut().pop_contribution_front() {
        if stores.int_param(tex_state::env::banks::IntParam::SAVING_V_DISCARDS) > 0 {
            stores.page_mut().push_page_discard_carrier(carrier);
        } else {
            stores.page_mut().discard_carrier(carrier);
        }
    }
}

fn ensure_max_depth(stores: &mut Universe) -> Result<(), ExecError> {
    let depth = stores.page().dimension(PageDimension::Depth, false);
    let max_depth = stores.page().page_max_depth();
    if depth > max_depth {
        let excess = sub(depth, max_depth)?;
        let total = add(stores.page().dimension(PageDimension::Total, false), excess)?;
        stores.page_mut().set_dimension(PageDimension::Total, total);
        stores
            .page_mut()
            .set_dimension(PageDimension::Depth, max_depth);
    }
    Ok(())
}

fn precedes_break(node: NodeView<'_>) -> bool {
    !matches!(
        node,
        NodeView::Glue { .. }
            | NodeView::Kern { .. }
            | NodeView::Penalty(_)
            | NodeView::MathOn(_)
            | NodeView::MathOff(_)
    )
}

fn vertical_height(node: &Node) -> Scaled {
    NodeView::from(node)
        .vertical_dimensions()
        .map_or(Scaled::from_raw(0), |(height, _)| height)
}

fn vertical_depth(node: &Node) -> Scaled {
    NodeView::from(node)
        .vertical_dimensions()
        .map_or(Scaled::from_raw(0), |(_, depth)| depth)
}

fn add(lhs: Scaled, rhs: Scaled) -> Result<Scaled, ExecError> {
    lhs.checked_add(rhs).ok_or(ExecError::ArithmeticOverflow)
}

fn sub(lhs: Scaled, rhs: Scaled) -> Result<Scaled, ExecError> {
    lhs.checked_sub(rhs).ok_or(ExecError::ArithmeticOverflow)
}

fn vertical_break_error(error: VerticalBreakError) -> ExecError {
    match error {
        VerticalBreakError::ArithmeticOverflow => ExecError::ArithmeticOverflow,
    }
}

#[cfg(test)]
mod tests;
