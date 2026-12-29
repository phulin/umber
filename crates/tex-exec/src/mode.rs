use ahash::RandomState;
use smallvec::{SmallVec, smallvec};
use std::hash::{BuildHasher, Hash, Hasher};
use std::sync::atomic::{AtomicUsize, Ordering};
use tex_state::glue::GlueSpec;
use tex_state::ids::FontId;
use tex_state::math::FractionThickness;
use tex_state::node::{BoxNode, Node, NodeTokenKey};
use tex_state::node_view::NodeCursor;
use tex_state::page_node_arena::{PageListId, PageMaterialActiveListBuilder};
use tex_state::scaled::Scaled;
use tex_state::token::OriginId;
use tex_state::{CommandContext, EngineBoundaryHasher, EngineMode, Universe};

use crate::ExecError;

#[cfg(test)]
thread_local! {
    static SEMANTIC_FINGERPRINT_CALLS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static MODE_IDENTITY_CAPTURE_CALLS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ModeJournalCursor {
    generation: u64,
    frame_id: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ModeJournalError {
    NotInnermost,
    WrongGeneration,
}

struct ModeJournalFrame {
    generation: u64,
    frame_id: u64,
    saved: Option<Vec<ModeLevelSummary>>,
}

/// TeX's sentinel depth used before any vertical-list box has established a baseline.
pub const IGNORE_DEPTH: Scaled = Scaled::from_raw(-65_536_000);

/// Returns the engine's live ignored-depth sentinel.
///
/// TeX82 and original e-TeX use the fixed `IGNORE_DEPTH` constant. pdfTeX
/// exposes that value as the assignable `\pdfignoreddimen` parameter and
/// consults the live cell at every prevdepth initialization and comparison.
pub(crate) fn ignored_depth(stores: &CommandContext<'_>) -> Scaled {
    if stores.primitive_resolved("pdfignoreddimen").is_some() {
        stores.dimen_param(tex_state::env::banks::DimenParam::PDF_IGNORED_DIMEN)
    } else {
        IGNORE_DEPTH
    }
}

/// Returns the ignored-depth sentinel through a prebound immutable registry
/// handle on the ordinary executor capability-refresh path.
pub(crate) fn ignored_depth_with_handle(
    stores: &CommandContext<'_>,
    pdf_ignore_depth: Option<tex_state::PrimitiveHandle>,
) -> Scaled {
    if pdf_ignore_depth
        .and_then(|handle| stores.resolve_primitive_handle(handle))
        .is_some()
    {
        stores.dimen_param(tex_state::env::banks::DimenParam::PDF_IGNORED_DIMEN)
    } else {
        IGNORE_DEPTH
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ParagraphParams {
    pub left_skip: GlueSpec,
    pub right_skip: GlueSpec,
    pub par_fill_skip: GlueSpec,
    pub par_shape: Vec<tex_state::ParagraphShapeLine>,
    pub prev_graf: i32,
    pub hang_indent: Scaled,
    pub hang_after: i32,
    pub looseness: i32,
    pub pretolerance: i32,
    pub tolerance: i32,
    pub line_penalty: i32,
    pub hyphen_penalty: i32,
    pub ex_hyphen_penalty: i32,
    pub adj_demerits: i32,
    pub double_hyphen_demerits: i32,
    pub final_hyphen_demerits: i32,
    pub last_line_fit: i32,
    pub emergency_stretch: Scaled,
    pub hsize: Scaled,
    pub interline_penalty: i32,
    pub club_penalty: i32,
    pub widow_penalty: i32,
    pub display_widow_penalty: i32,
    pub broken_penalty: i32,
    pub interline_penalties: Vec<i32>,
    pub club_penalties: Vec<i32>,
    pub widow_penalties: Vec<i32>,
    pub display_widow_penalties: Vec<i32>,
}

/// One of TeX's six semantic modes.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Mode {
    Vertical,
    InternalVertical,
    Horizontal,
    RestrictedHorizontal,
    Math,
    DisplayMath,
}

impl Mode {
    /// The three-way mode family used by `\ifvmode`, `\ifhmode`, `\ifmmode`.
    #[must_use]
    pub const fn engine_mode(self) -> EngineMode {
        match self {
            Self::Vertical | Self::InternalVertical => EngineMode::Vertical,
            Self::Horizontal | Self::RestrictedHorizontal => EngineMode::Horizontal,
            Self::Math | Self::DisplayMath => EngineMode::Math,
        }
    }

    /// Whether TeX's `\ifinner` predicate is true in this mode.
    #[must_use]
    pub const fn is_inner(self) -> bool {
        matches!(
            self,
            Self::InternalVertical | Self::RestrictedHorizontal | Self::Math
        )
    }
}

impl ModeNest {
    /// Projects the live executor-owned mode nest for command conditionals.
    #[must_use]
    pub fn conditional_state(&self) -> tex_command::ConditionalState {
        let mode = match self.current_mode().engine_mode() {
            EngineMode::Vertical => tex_command::ConditionalMode::Vertical,
            EngineMode::Horizontal => tex_command::ConditionalMode::Horizontal,
            EngineMode::Math => tex_command::ConditionalMode::Math,
        };
        tex_command::ConditionalState::new(mode, self.current_mode().is_inner())
    }
}

/// The list-under-construction owned by one mode level.
#[derive(Default)]
pub struct ModeList {
    nodes: PageListId,
    active: PageMaterialActiveListBuilder,
    incomplete_fraction: Option<IncompleteFraction>,
    display_interrupt: Option<DisplayInterrupt>,
    display_eq_no: Option<DisplayEqNo>,
    display_alignment: bool,
    prev_depth: Option<Scaled>,
    prev_graf: i32,
    pending_hchars: Option<PendingHRun>,
    space_factor: i32,
    no_boundary: bool,
    hyphen_language: u8,
    left_hyphen_min: u8,
    right_hyphen_min: u8,
    initial_hyphen_context: (u8, u8, u8),
}

impl ModeList {
    fn clone_operation_projection(&self) -> Self {
        assert!(self.active.is_vacant(), "mode clone requires a sealed list");
        Self {
            nodes: self.nodes.clone(),
            active: PageMaterialActiveListBuilder::vacant(),
            incomplete_fraction: self.incomplete_fraction.clone(),
            display_interrupt: self.display_interrupt.clone(),
            display_eq_no: self.display_eq_no.clone(),
            display_alignment: self.display_alignment,
            prev_depth: self.prev_depth,
            prev_graf: self.prev_graf,
            pending_hchars: self.pending_hchars.clone(),
            space_factor: self.space_factor,
            no_boundary: self.no_boundary,
            hyphen_language: self.hyphen_language,
            left_hyphen_min: self.left_hyphen_min,
            right_hyphen_min: self.right_hyphen_min,
            initial_hyphen_context: self.initial_hyphen_context,
        }
    }

    fn clone_rootless(&self) -> Self {
        assert!(
            self.is_checkpoint_rootless(),
            "retained mode clones require a rootless list"
        );
        self.clone_operation_projection()
    }
}

impl core::fmt::Debug for ModeList {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("ModeList")
            .field("nodes", &self.nodes)
            .field("prev_depth", &self.prev_depth)
            .field("prev_graf", &self.prev_graf)
            .field("space_factor", &self.space_factor)
            .finish_non_exhaustive()
    }
}

impl PartialEq for ModeList {
    fn eq(&self, other: &Self) -> bool {
        self.nodes == other.nodes
            && self.incomplete_fraction == other.incomplete_fraction
            && self.display_interrupt == other.display_interrupt
            && self.display_eq_no == other.display_eq_no
            && self.display_alignment == other.display_alignment
            && self.prev_depth == other.prev_depth
            && self.prev_graf == other.prev_graf
            && self.pending_hchars == other.pending_hchars
            && self.space_factor == other.space_factor
            && self.no_boundary == other.no_boundary
            && self.hyphen_language == other.hyphen_language
            && self.left_hyphen_min == other.left_hyphen_min
            && self.right_hyphen_min == other.right_hyphen_min
            && self.initial_hyphen_context == other.initial_hyphen_context
    }
}

impl ModeList {
    fn is_checkpoint_rootless(&self) -> bool {
        self.nodes.is_empty()
            && self.active.is_vacant()
            && self.pending_hchars.is_none()
            && self.incomplete_fraction.is_none()
            && self.display_interrupt.is_none()
            && self.display_eq_no.is_none()
            && !self.display_alignment
    }
    #[must_use]
    pub fn nodes<'a>(&'a self, _stores: &CommandContext<'_>) -> NodeCursor<'a> {
        self.nodes.cursor()
    }

    #[must_use]
    pub fn physical_nodes<'a>(&'a self, stores: &CommandContext<'_>) -> NodeCursor<'a> {
        self.nodes(stores)
    }

    pub fn take_nodes(&mut self) -> PageListId {
        std::mem::take(&mut self.nodes)
    }

    pub(crate) fn last_node_root(&self, stores: &mut CommandContext<'_>) -> Option<PageListId> {
        let index = self.nodes.len().checked_sub(1)?;
        Some(stores.slice_page_node_sequence(&self.nodes, index..index + 1))
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    pub fn push(&mut self, stores: &mut CommandContext<'_>, node: Node) {
        let prev = std::mem::take(&mut self.nodes);
        let next = stores.publish_page_nodes(vec![node]);
        self.nodes = stores.append_page_nodes(prev, next);
    }

    pub fn construct(
        &mut self,
        stores: &mut CommandContext<'_>,
        initialize: impl FnOnce(tex_state::NodeDestination<'_>),
    ) {
        let prev = std::mem::take(&mut self.nodes);
        let next = stores.construct_page_node(initialize);
        self.nodes = stores.append_page_nodes(prev, next);
    }

    pub fn append(
        &mut self,
        stores: &mut CommandContext<'_>,
        nodes: impl IntoIterator<Item = Node>,
    ) {
        let nodes = nodes.into_iter().collect::<Vec<_>>();
        if !nodes.is_empty() {
            let prev = std::mem::take(&mut self.nodes);
            let next = stores.publish_page_nodes(nodes);
            self.nodes = stores.append_page_nodes(prev, next);
        }
    }

    pub fn append_list(&mut self, stores: &mut CommandContext<'_>, nodes: PageListId) {
        if nodes.is_empty() {
            return;
        }
        let prev = std::mem::take(&mut self.nodes);
        self.nodes = stores.append_page_nodes(prev, nodes);
    }

    /// Mutates one pre-existing node without allowing the mutable reference to
    /// escape this list's write barrier.
    pub(crate) fn with_node_mut<R>(
        &mut self,
        stores: &mut CommandContext<'_>,
        index: usize,
        mutate: impl FnOnce(&mut Node) -> R,
    ) -> Option<R> {
        let mut node = self.nodes.cursor().get(index)?.to_owned();
        let result = mutate(&mut node);
        let prefix = stores.slice_page_node_sequence(&self.nodes, 0..index);
        let middle = stores.publish_page_nodes(vec![node]);
        let suffix = stores.slice_page_node_sequence(&self.nodes, index + 1..self.nodes.len());
        self.nodes = stores.compose_page_node_sequences(&[prefix, middle, suffix]);
        Some(result)
    }

    #[cfg(test)]
    pub(crate) fn with_reconstitution_target<R>(
        &mut self,
        stores: &mut CommandContext<'_>,
        mutate: impl for<'a> FnOnce(&'a mut Vec<Node>) -> R,
    ) -> R {
        let mut nodes = self.nodes.as_slice().to_vec();
        let result = mutate(&mut nodes);
        self.nodes = stores.publish_page_nodes(nodes);
        result
    }

    #[cfg(test)]
    pub(crate) fn push_reconstituted(
        &mut self,
        stores: &mut CommandContext<'_>,
        insertion: Option<(usize, Node)>,
        first: Node,
        second: Option<Node>,
        third: Option<Node>,
    ) {
        self.with_reconstitution_target(stores, |target| {
            target.reserve(
                usize::from(insertion.is_some())
                    + 1
                    + usize::from(second.is_some())
                    + usize::from(third.is_some()),
            );
            if let Some((index, node)) = insertion {
                target.insert(index, node);
            }
            target.push(first);
            if let Some(node) = second {
                target.push(node);
            }
            if let Some(node) = third {
                target.push(node);
            }
        });
    }

    fn begin_pending_hchars(
        &mut self,
        mut source: Vec<PendingHChar>,
        font: FontId,
        ch: char,
        origin: OriginId,
    ) {
        debug_assert!(self.pending_hchars.is_none());
        debug_assert!(source.is_empty());
        source.push(PendingHChar { font, ch, origin });
        self.pending_hchars = Some(PendingHRun::new(source, self.nodes.len()));
    }

    pub(crate) fn pending_hchars(&self) -> Option<&PendingHRun> {
        self.pending_hchars.as_ref()
    }

    pub(crate) fn take_pending_hchars(&mut self) -> Option<PendingHRun> {
        self.pending_hchars.take()
    }

    #[must_use]
    pub const fn space_factor(&self) -> i32 {
        if self.space_factor == 0 {
            1000
        } else {
            self.space_factor
        }
    }

    #[must_use]
    pub const fn raw_space_factor(&self) -> i32 {
        self.space_factor
    }

    pub fn set_space_factor(&mut self, value: i32) {
        self.space_factor = value;
    }

    #[must_use]
    pub const fn no_boundary(&self) -> bool {
        self.no_boundary
    }

    pub fn set_no_boundary(&mut self, value: bool) {
        self.no_boundary = value;
    }

    #[must_use]
    pub const fn hyphen_language(&self) -> u8 {
        self.hyphen_language
    }

    pub fn set_hyphen_language(&mut self, language: u8) {
        self.hyphen_language = language;
    }

    #[must_use]
    pub const fn left_hyphen_min(&self) -> u8 {
        self.left_hyphen_min
    }

    #[must_use]
    pub const fn right_hyphen_min(&self) -> u8 {
        self.right_hyphen_min
    }

    pub fn set_hyphen_context(&mut self, language: u8, left: u8, right: u8) {
        self.hyphen_language = language;
        self.left_hyphen_min = left;
        self.right_hyphen_min = right;
    }

    #[must_use]
    pub(crate) const fn initial_hyphen_context(&self) -> (u8, u8, u8) {
        self.initial_hyphen_context
    }

    #[must_use]
    pub const fn prev_depth(&self) -> Option<Scaled> {
        self.prev_depth
    }

    pub fn set_prev_depth(&mut self, depth: Scaled) {
        self.prev_depth = Some(depth);
    }

    #[must_use]
    pub const fn prev_graf(&self) -> i32 {
        self.prev_graf
    }

    pub fn set_prev_graf(&mut self, lines: i32) {
        self.prev_graf = lines;
    }

    /// Removes TeX's `tail` only when it is an hbox or vbox.
    ///
    /// `\lastbox` must not search backwards past intervening material. The
    /// removed box also loses any raise/lower shift before it is used in its
    /// new box context, matching TeX82's `shift_amount(cur_box) := 0`.
    pub fn take_last_box(&mut self, stores: &mut CommandContext<'_>) -> Option<Node> {
        match self.nodes.cursor().last() {
            Some(tex_state::node_view::NodeView::HList(_))
            | Some(tex_state::node_view::NodeView::VList(_)) => {}
            _ => return None,
        }
        let mut node = self.nodes.cursor().last()?.to_owned();
        let end = self.nodes.len() - 1;
        self.nodes = stores.slice_page_node_sequence(&self.nodes, 0..end);
        match &mut node {
            Node::HList(box_node) | Node::VList(box_node) => {
                box_node.shift = Scaled::from_raw(0);
            }
            _ => unreachable!("tail was checked to be a box"),
        }
        Some(node)
    }

    pub fn pop_last_node(&mut self, stores: &mut CommandContext<'_>) -> Option<Node> {
        let node = self.nodes.cursor().last()?.to_owned();
        let end = self.nodes.len() - 1;
        self.nodes = stores.slice_page_node_sequence(&self.nodes, 0..end);
        Some(node)
    }

    pub(crate) fn remove_node_range(
        &mut self,
        stores: &mut CommandContext<'_>,
        range: std::ops::RangeInclusive<usize>,
    ) -> PageListId {
        let start = *range.start();
        let end = range.end().saturating_add(1);
        let removed = stores.slice_page_node_sequence(&self.nodes, start..end);
        if end == self.nodes.len() {
            self.nodes = stores.slice_page_node_sequence(&self.nodes, 0..start);
            return removed;
        }
        let prefix = stores.slice_page_node_sequence(&self.nodes, 0..start);
        let suffix = stores.slice_page_node_sequence(&self.nodes, end..self.nodes.len());
        self.nodes = stores.compose_page_node_sequences(&[prefix, suffix]);
        removed
    }

    /// Mutates the tail node without allowing its mutable reference to escape.
    pub(crate) fn with_last_node_mut<R>(
        &mut self,
        stores: &mut CommandContext<'_>,
        mutate: impl FnOnce(&mut Node) -> R,
    ) -> Option<R> {
        self.with_node_mut(stores, self.nodes.len().checked_sub(1)?, mutate)
    }

    #[must_use]
    pub fn incomplete_fraction(&self) -> Option<&IncompleteFraction> {
        self.incomplete_fraction.as_ref()
    }

    fn set_incomplete_fraction(&mut self, fraction: IncompleteFraction) {
        self.incomplete_fraction = Some(fraction);
    }

    pub fn take_incomplete_fraction(&mut self) -> Option<IncompleteFraction> {
        self.incomplete_fraction.take()
    }

    fn set_display_interrupt(&mut self, interrupt: DisplayInterrupt) {
        self.display_interrupt = Some(interrupt);
    }

    #[must_use]
    pub const fn display_interrupt(&self) -> Option<&DisplayInterrupt> {
        self.display_interrupt.as_ref()
    }

    pub fn take_display_interrupt(&mut self) -> Option<DisplayInterrupt> {
        self.display_interrupt.take()
    }

    fn set_display_eq_no(&mut self, eq_no: DisplayEqNo) {
        self.display_eq_no = Some(eq_no);
    }

    #[must_use]
    pub const fn display_eq_no(&self) -> Option<&DisplayEqNo> {
        self.display_eq_no.as_ref()
    }

    pub fn take_display_eq_no(&mut self) -> Option<DisplayEqNo> {
        self.display_eq_no.take()
    }

    fn set_display_alignment(&mut self, nodes: PageListId, prev_depth: Option<Scaled>) {
        // A display alignment owns the whole display-mode list: §1206 permits
        // assignments before the closing `$$`, but no additional material.
        debug_assert!(!self.display_alignment);
        debug_assert!(self.nodes.is_empty());
        self.nodes = nodes;
        self.prev_depth = prev_depth;
        self.display_alignment = true;
    }

    pub(crate) const fn has_display_alignment(&self) -> bool {
        self.display_alignment
    }

    pub fn take_display_alignment(&mut self) -> Option<(PageListId, Option<Scaled>)> {
        if !std::mem::take(&mut self.display_alignment) {
            return None;
        }
        let result = (self.take_nodes(), self.prev_depth);
        Some(result)
    }
}

/// Mutable handle to one mode list together with optional horizontal-mode
/// scratch storage.
///
/// Any active mode-journal frame snapshots `ModeNest` lazily when this handle
/// is acquired, so every mutation below applies directly to `ModeList`.
pub(crate) struct ModeListMutation<'a> {
    list: &'a mut ModeList,
    scratch: Option<&'a mut HorizontalModeScratch>,
}

impl ModeListMutation<'_> {
    pub(crate) fn push(&mut self, stores: &mut CommandContext<'_>, node: Node) {
        self.list.push(stores, node);
    }

    pub(crate) fn construct(
        &mut self,
        stores: &mut CommandContext<'_>,
        initialize: impl FnOnce(tex_state::NodeDestination<'_>),
    ) {
        self.list.construct(stores, initialize);
    }

    pub(crate) fn nodes<'b>(&'b self, stores: &CommandContext<'_>) -> NodeCursor<'b> {
        self.list.nodes(stores)
    }

    pub(crate) fn append(
        &mut self,
        stores: &mut CommandContext<'_>,
        nodes: impl IntoIterator<Item = Node>,
    ) {
        self.list.append(stores, nodes);
    }

    /// Runs a producer while the current pending source and reusable shaping
    /// and ligature-work scratch remain borrowed.
    pub(crate) fn append_pending_constructed(
        &mut self,
        stores: &mut CommandContext<'_>,
        produce: impl FnOnce(
            &mut CommandContext<'_>,
            &[PendingHChar],
            &mut crate::box_runtime::hmode::OpenTypeShapingScratch,
            &mut crate::box_runtime::hmode::LigatureWorkList,
            &mut PageMaterialActiveListBuilder,
        ) -> Result<(), ExecError>,
    ) -> Result<(), ExecError> {
        let list = &mut *self.list;
        let pending = list
            .pending_hchars
            .as_ref()
            .expect("pending horizontal run remains live during direct production");
        let source = &pending.source;
        let scratch = self
            .scratch
            .as_deref_mut()
            .expect("pending horizontal runs require the mode scratch owner");
        let (shaping, tfm_work) = scratch.shaping_and_tfm_work();
        stores.open_page_active_list(&mut list.active);
        let result = produce(stores, source, shaping, tfm_work, &mut list.active);
        match result {
            Ok(()) => {
                let suffix = stores.finalize_page_active_list(&mut list.active);
                let prev = std::mem::take(&mut list.nodes);
                list.nodes = stores.append_page_nodes(prev, suffix);
                Ok(())
            }
            Err(error) => {
                stores.rollback_page_active_list(&mut list.active);
                Err(error)
            }
        }
    }

    pub(crate) fn take_nodes(&mut self) -> PageListId {
        self.list.take_nodes()
    }

    pub(crate) fn append_list(&mut self, stores: &mut CommandContext<'_>, nodes: PageListId) {
        self.list.append_list(stores, nodes);
    }

    pub(crate) fn pop_last_node(&mut self, stores: &mut CommandContext<'_>) -> Option<Node> {
        self.list.pop_last_node(stores)
    }

    pub(crate) fn remove_node_range(
        &mut self,
        stores: &mut CommandContext<'_>,
        range: std::ops::RangeInclusive<usize>,
    ) -> PageListId {
        self.list.remove_node_range(stores, range)
    }

    pub(crate) fn with_node_mut<R>(
        &mut self,
        stores: &mut CommandContext<'_>,
        index: usize,
        mutate: impl for<'a> FnOnce(&'a mut Node) -> R,
    ) -> Option<R> {
        self.list.with_node_mut(stores, index, mutate)
    }

    pub(crate) fn with_last_node_mut<R>(
        &mut self,
        stores: &mut CommandContext<'_>,
        mutate: impl for<'a> FnOnce(&'a mut Node) -> R,
    ) -> Option<R> {
        self.list.with_last_node_mut(stores, mutate)
    }

    #[cfg(test)]
    pub(crate) fn with_reconstitution_target<R>(
        &mut self,
        stores: &mut CommandContext<'_>,
        mutate: impl for<'a> FnOnce(&'a mut Vec<Node>) -> R,
    ) -> R {
        self.list.with_reconstitution_target(stores, mutate)
    }

    #[cfg(test)]
    pub(crate) fn push_reconstituted(
        &mut self,
        stores: &mut CommandContext<'_>,
        insertion: Option<(usize, Node)>,
        first: Node,
        second: Option<Node>,
        third: Option<Node>,
    ) {
        self.list
            .push_reconstituted(stores, insertion, first, second, third);
    }

    pub(crate) fn begin_pending_hchars(&mut self, font: FontId, ch: char, origin: OriginId) {
        let scratch = self
            .scratch
            .as_deref_mut()
            .expect("pending horizontal runs require the mode scratch owner");
        let source = scratch.take_pending_source();
        self.list.begin_pending_hchars(source, font, ch, origin);
    }

    pub(crate) fn clear_pending_hchars(&mut self) -> bool {
        let Some(old) = self.list.take_pending_hchars() else {
            return false;
        };
        self.scratch
            .as_deref_mut()
            .expect("pending horizontal runs require the mode scratch owner")
            .recycle_pending_source(old.source);
        true
    }

    pub(crate) fn append_pending_hchar(
        &mut self,
        font: FontId,
        ch: char,
        origin: OriginId,
        script: Option<tex_fonts::Script>,
    ) -> bool {
        let Some(pending) = self.list.pending_hchars.as_mut() else {
            return false;
        };
        pending.append_character(font, ch, origin, script);
        true
    }

    pub(crate) fn pending_hchars(&self) -> Option<&PendingHRun> {
        self.list.pending_hchars()
    }

    pub(crate) fn set_space_factor(&mut self, value: i32) {
        self.list.set_space_factor(value);
    }

    pub(crate) fn space_factor(&self) -> i32 {
        self.list.space_factor()
    }

    pub(crate) fn set_no_boundary(&mut self, value: bool) {
        self.list.set_no_boundary(value);
    }

    pub(crate) fn set_hyphen_context(&mut self, language: u8, left: u8, right: u8) {
        self.list.set_hyphen_context(language, left, right);
    }

    pub(crate) fn begin_paragraph_hyphen_context(&mut self, language: u8, left: u8, right: u8) {
        self.set_hyphen_context(language, left, right);
        self.list.initial_hyphen_context = (language, left, right);
    }

    #[cfg(test)]
    pub(crate) fn set_hyphen_language(&mut self, language: u8) {
        self.list.set_hyphen_language(language);
    }

    pub(crate) fn set_prev_depth(&mut self, depth: Scaled) {
        self.list.set_prev_depth(depth);
    }

    pub(crate) fn set_prev_graf(&mut self, lines: i32) {
        self.list.set_prev_graf(lines);
    }

    pub(crate) fn set_incomplete_fraction(
        &mut self,
        _stores: &CommandContext<'_>,
        fraction: IncompleteFraction,
    ) {
        self.list.set_incomplete_fraction(fraction);
    }

    pub(crate) fn take_incomplete_fraction(&mut self) -> Option<IncompleteFraction> {
        self.list.take_incomplete_fraction()
    }

    pub(crate) fn incomplete_fraction(&self) -> Option<&IncompleteFraction> {
        self.list.incomplete_fraction()
    }

    pub(crate) fn set_display_interrupt(
        &mut self,
        _stores: &CommandContext<'_>,
        interrupt: DisplayInterrupt,
    ) {
        self.list.set_display_interrupt(interrupt);
    }

    pub(crate) fn take_display_interrupt(&mut self) -> Option<DisplayInterrupt> {
        self.list.take_display_interrupt()
    }

    pub(crate) fn set_display_eq_no(&mut self, _stores: &CommandContext<'_>, eq_no: DisplayEqNo) {
        self.list.set_display_eq_no(eq_no);
    }

    pub(crate) fn take_display_eq_no(&mut self) -> Option<DisplayEqNo> {
        self.list.take_display_eq_no()
    }

    pub(crate) fn set_display_alignment(
        &mut self,
        _stores: &CommandContext<'_>,
        nodes: PageListId,
        prev_depth: Option<Scaled>,
    ) {
        self.list.set_display_alignment(nodes, prev_depth);
    }

    pub(crate) fn take_display_alignment(&mut self) -> Option<(PageListId, Option<Scaled>)> {
        self.list.take_display_alignment()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AlignmentKind {
    HAlign,
    VAlign,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AlignmentPackSpec {
    Natural,
    Exactly(Scaled),
    Spread(Scaled),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AlignColumn {
    pub u_template: NodeTokenKey,
    pub v_template: NodeTokenKey,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AlignState {
    kind: AlignmentKind,
    pack_spec: AlignmentPackSpec,
    columns: Vec<AlignColumn>,
    tabskips: Vec<tex_state::node::GlueValue>,
    default_tabskip: tex_state::node::GlueValue,
    loop_start: Option<usize>,
    current_row: usize,
    current_col: usize,
    current_span: u16,
    suppress_redundant_cr: bool,
}

impl AlignState {
    #[must_use]
    pub fn new(
        kind: AlignmentKind,
        pack_spec: AlignmentPackSpec,
        columns: Vec<AlignColumn>,
        tabskips: Vec<tex_state::node::GlueValue>,
        default_tabskip: tex_state::node::GlueValue,
        loop_start: Option<usize>,
    ) -> Self {
        Self {
            kind,
            pack_spec,
            columns,
            tabskips,
            default_tabskip,
            loop_start,
            current_row: 0,
            current_col: 0,
            current_span: 1,
            suppress_redundant_cr: false,
        }
    }

    #[must_use]
    pub const fn kind(&self) -> AlignmentKind {
        self.kind
    }

    #[must_use]
    pub const fn pack_spec(&self) -> AlignmentPackSpec {
        self.pack_spec
    }

    #[must_use]
    pub fn columns(&self) -> &[AlignColumn] {
        &self.columns
    }

    #[must_use]
    pub fn tabskips(&self) -> &[tex_state::node::GlueValue] {
        &self.tabskips
    }

    #[must_use]
    pub fn default_tabskip(&self) -> &tex_state::node::GlueValue {
        &self.default_tabskip
    }

    #[must_use]
    pub const fn loop_start(&self) -> Option<usize> {
        self.loop_start
    }

    #[must_use]
    pub const fn current_row(&self) -> usize {
        self.current_row
    }

    #[must_use]
    pub const fn current_col(&self) -> usize {
        self.current_col
    }

    #[must_use]
    pub const fn current_span(&self) -> u16 {
        self.current_span
    }

    #[must_use]
    pub const fn suppress_redundant_cr(&self) -> bool {
        self.suppress_redundant_cr
    }

    pub fn set_suppress_redundant_cr(&mut self, value: bool) {
        self.suppress_redundant_cr = value;
    }

    #[must_use]
    pub fn column_for(&self, column: usize) -> Option<&AlignColumn> {
        if column < self.columns.len() {
            return self.columns.get(column);
        }
        let loop_start = self.loop_start?;
        let repeat_len = self.columns.len().checked_sub(loop_start)?;
        if repeat_len == 0 {
            return None;
        }
        let resolved = loop_start + (column - loop_start) % repeat_len;
        self.columns.get(resolved)
    }

    #[must_use]
    pub fn tabskip_for_boundary(&self, boundary: usize) -> &tex_state::node::GlueValue {
        if let Some(tabskip) = self.tabskips.get(boundary) {
            return tabskip;
        }
        let Some(column) = boundary.checked_sub(1) else {
            return &self.default_tabskip;
        };
        let Some(loop_start) = self.loop_start else {
            return &self.default_tabskip;
        };
        let Some(repeat_len) = self.columns.len().checked_sub(loop_start) else {
            return &self.default_tabskip;
        };
        if repeat_len == 0 || column < loop_start {
            return &self.default_tabskip;
        }
        let repeated_column = loop_start + (column - loop_start) % repeat_len;
        self.tabskips
            .get(repeated_column + 1)
            .unwrap_or(&self.default_tabskip)
    }

    pub fn start_row(&mut self) {
        self.current_col = 0;
        self.current_span = 1;
    }

    pub fn start_cell(&mut self, column: usize, span_count: u16) {
        self.current_col = column;
        self.current_span = span_count;
    }

    pub fn finish_cell(&mut self, next_column: usize) {
        self.current_col = next_column;
        self.current_span = 1;
    }

    pub fn finish_row(&mut self) {
        self.current_row += 1;
        self.current_col = 0;
        self.current_span = 1;
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PendingHChar {
    pub font: FontId,
    pub ch: char,
    pub origin: OriginId,
}

/// Reusable storage for horizontal text operations.
///
/// The buffers are deliberately outside [`ModeList`] and the mode journal:
/// only their capacity survives a handoff. A pending run owns its source
/// values while it is semantic state; once that owner is no longer needed,
/// its cleared source vector can return here for the next run. The TFM cursor
/// is cleared after each run. Final page nodes never pass through this scratch
/// owner.
///
/// Every operation commit clears the scratch, but most operations never lend
/// out the shaping or ligature buffers. `work_lent` records a loan so the
/// commit only pays for clearing buffers that may hold residue.
#[derive(Default)]
pub(crate) struct HorizontalModeScratch {
    pending_source: Vec<PendingHChar>,
    shaping: crate::box_runtime::hmode::OpenTypeShapingScratch,
    tfm_work: crate::box_runtime::hmode::LigatureWorkList,
    work_lent: bool,
}

impl HorizontalModeScratch {
    fn take_pending_source(&mut self) -> Vec<PendingHChar> {
        let mut source = std::mem::take(&mut self.pending_source);
        debug_assert!(source.is_empty());
        source.clear();
        source
    }

    fn recycle_pending_source(&mut self, mut source: Vec<PendingHChar>) {
        source.clear();
        if source.capacity() > self.pending_source.capacity() {
            std::mem::swap(&mut source, &mut self.pending_source);
        }
    }

    fn clear(&mut self) {
        self.pending_source.clear();
        if std::mem::take(&mut self.work_lent) {
            self.shaping.clear();
            self.tfm_work.clear();
        }
    }

    fn shaping_and_tfm_work(
        &mut self,
    ) -> (
        &mut crate::box_runtime::hmode::OpenTypeShapingScratch,
        &mut crate::box_runtime::hmode::LigatureWorkList,
    ) {
        self.work_lent = true;
        (&mut self.shaping, &mut self.tfm_work)
    }

    pub(crate) fn reshape_open_type_runs_list(
        &mut self,
        stores: &mut CommandContext<'_>,
        source: tex_state::page_node_arena::PageListId,
    ) -> tex_state::page_node_arena::PageListId {
        self.work_lent = true;
        crate::box_runtime::hmode::reshape_open_type_runs_list(stores, source, &mut self.shaping)
    }

    pub(crate) fn tfm_work_mut(&mut self) -> &mut crate::box_runtime::hmode::LigatureWorkList {
        self.work_lent = true;
        &mut self.tfm_work
    }
}

/// Streaming state for the unresolved tail of one horizontal character run.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PendingHRun {
    /// Absolute position in this mode list where a left-boundary node belongs.
    pub(crate) insertion_index: usize,
    pub(crate) source: Vec<PendingHChar>,
    pub(crate) script: tex_fonts::Script,
}

impl PendingHRun {
    fn new(source: Vec<PendingHChar>, insertion_index: usize) -> Self {
        let first = source
            .first()
            .expect("a pending run owns its first source character");
        let script = tex_fonts::character_script(first.ch);
        Self {
            insertion_index,
            source,
            script,
        }
    }

    fn append_character(
        &mut self,
        font: FontId,
        ch: char,
        origin: OriginId,
        script: Option<tex_fonts::Script>,
    ) {
        if let Some(script) = script {
            self.script = script;
        }
        self.source.push(PendingHChar { font, ch, origin });
    }
}

/// Current glyph and original-character range carried through ligature folding.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PendingHRunChar {
    pub(crate) font: FontId,
    pub(crate) ch: char,
    pub(crate) orig: SmallVec<[char; 4]>,
    pub(crate) origins: SmallVec<[OriginId; 4]>,
    pub(crate) ligature_present: bool,
    pub(crate) left_hit: bool,
    pub(crate) right_hit: bool,
}

impl PendingHRunChar {
    pub(crate) fn new(font: FontId, ch: char, origin: OriginId) -> Self {
        Self {
            font,
            ch,
            orig: smallvec![ch],
            origins: smallvec![origin],
            ligature_present: false,
            left_hit: false,
            right_hit: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct IncompleteFraction {
    pub numerator: PageListId,
    pub thickness: FractionThickness,
    pub left_delimiter: Option<u32>,
    pub right_delimiter: Option<u32>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DisplayInterrupt {
    pub active_directions: Vec<tex_state::node::Direction>,
    pub prototype: Option<BoxNode>,
}

impl DisplayInterrupt {
    pub(crate) fn new(
        _stores: &CommandContext<'_>,
        active_directions: Vec<tex_state::node::Direction>,
        prototype: Option<BoxNode>,
    ) -> Self {
        Self {
            active_directions,
            prototype,
        }
    }

    pub(crate) fn into_parts(self) -> (Vec<tex_state::node::Direction>, Option<BoxNode>) {
        (self.active_directions, self.prototype)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DisplayEqNo {
    pub side: EqNoSide,
    pub display: PageListId,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EqNoSide {
    Left,
    Right,
}

/// Snapshot-summary state for one mode level.
#[derive(Debug, PartialEq)]
pub struct ModeLevelSummary {
    mode: Mode,
    entry_line: i32,
    list: ModeList,
}

impl ModeLevelSummary {
    fn clone_operation_projection(&self) -> Self {
        Self {
            mode: self.mode,
            entry_line: self.entry_line,
            list: self.list.clone_operation_projection(),
        }
    }

    fn clone_rootless(&self) -> Self {
        Self {
            mode: self.mode,
            entry_line: self.entry_line,
            list: self.list.clone_rootless(),
        }
    }

    #[must_use]
    pub fn new(mode: Mode) -> Self {
        Self {
            mode,
            entry_line: 0,
            list: ModeList::default(),
        }
    }

    #[must_use]
    pub const fn entry_line(&self) -> i32 {
        self.entry_line
    }

    pub(crate) const fn set_entry_line(&mut self, line: i32) {
        self.entry_line = line;
    }

    #[must_use]
    pub const fn mode(&self) -> Mode {
        self.mode
    }

    #[must_use]
    pub fn list(&self) -> &ModeList {
        &self.list
    }

    pub(crate) fn mutate_list<R>(
        &mut self,
        mutate: impl for<'a> FnOnce(&'a mut ModeList) -> R,
    ) -> R {
        mutate(&mut self.list)
    }

    pub(crate) fn list_mutation(&mut self) -> ModeListMutation<'_> {
        ModeListMutation {
            list: &mut self.list,
            scratch: None,
        }
    }
}

/// Snapshot-coverable summary of the whole mode nest.
#[derive(Debug, PartialEq)]
pub struct ModeNestSummary {
    levels: Vec<ModeLevelSummary>,
}

impl ModeNestSummary {
    #[must_use]
    pub fn levels(&self) -> &[ModeLevelSummary] {
        &self.levels
    }

    #[cfg(test)]
    pub(crate) fn semantic_fingerprint(&self, universe: &Universe) -> u64 {
        semantic_fingerprint_levels(&self.levels, universe)
    }
}

impl Clone for ModeNestSummary {
    fn clone(&self) -> Self {
        Self {
            levels: self
                .levels
                .iter()
                .map(|level| {
                    #[cfg(test)]
                    {
                        level.clone_operation_projection()
                    }
                    #[cfg(not(test))]
                    {
                        level.clone_rootless()
                    }
                })
                .collect(),
        }
    }
}

fn semantic_fingerprint_levels(levels: &[ModeLevelSummary], universe: &Universe) -> u64 {
    #[cfg(test)]
    SEMANTIC_FINGERPRINT_CALLS.with(|calls| calls.set(calls.get() + 1));
    universe.engine_boundary_hash(0x6d6f_6465_5f6e_6573, |projection| {
        projection.usize(levels.len());
        for level in levels {
            hash_mode(level.mode, projection);
            projection.i32(level.entry_line);
            hash_mode_list(&level.list, universe, projection);
        }
    })
}

#[cfg(test)]
pub(crate) fn reset_semantic_fingerprint_calls_for_test() {
    SEMANTIC_FINGERPRINT_CALLS.with(|calls| calls.set(0));
}

#[cfg(test)]
pub(crate) fn semantic_fingerprint_calls_for_test() -> u64 {
    SEMANTIC_FINGERPRINT_CALLS.with(std::cell::Cell::get)
}

#[cfg(test)]
pub(crate) fn reset_mode_identity_capture_calls_for_test() {
    MODE_IDENTITY_CAPTURE_CALLS.with(|calls| calls.set(0));
}

#[cfg(test)]
pub(crate) fn mode_identity_capture_calls_for_test() -> u64 {
    MODE_IDENTITY_CAPTURE_CALLS.with(std::cell::Cell::get)
}

fn hash_mode(mode: Mode, projection: &mut EngineBoundaryHasher<'_>) {
    projection.u8(match mode {
        Mode::Vertical => 0,
        Mode::InternalVertical => 1,
        Mode::Horizontal => 2,
        Mode::RestrictedHorizontal => 3,
        Mode::Math => 4,
        Mode::DisplayMath => 5,
    });
}

fn hash_mode_list(list: &ModeList, universe: &Universe, projection: &mut EngineBoundaryHasher<'_>) {
    projection.nodes_iter(list.nodes.cursor().iter());
    projection.bool(false);
    match &list.incomplete_fraction {
        Some(fraction) => {
            projection.bool(true);
            projection.page_node_list(universe, &fraction.numerator);
            match fraction.thickness {
                FractionThickness::Default => projection.u8(0),
                FractionThickness::Explicit(size) => {
                    projection.u8(1);
                    projection.i32(size.raw());
                }
            }
            hash_optional_u32(fraction.left_delimiter, projection);
            hash_optional_u32(fraction.right_delimiter, projection);
        }
        None => projection.bool(false),
    }
    match &list.display_interrupt {
        Some(interrupt) => {
            projection.bool(true);
            projection.usize(interrupt.active_directions.len());
            for direction in &interrupt.active_directions {
                projection.u8(match direction {
                    tex_state::node::Direction::BeginL => 0,
                    tex_state::node::Direction::EndL => 1,
                    tex_state::node::Direction::BeginR => 2,
                    tex_state::node::Direction::EndR => 3,
                    tex_state::node::Direction::BeginM => 4,
                    tex_state::node::Direction::EndM => 5,
                });
            }
            match &interrupt.prototype {
                Some(prototype) => {
                    projection.bool(true);
                    projection.nodes(&[Node::HList(prototype.clone())]);
                }
                None => projection.bool(false),
            }
        }
        None => projection.bool(false),
    }
    match &list.display_eq_no {
        Some(eq_no) => {
            projection.bool(true);
            projection.u8(match eq_no.side {
                EqNoSide::Left => 0,
                EqNoSide::Right => 1,
            });
            projection.page_node_list(universe, &eq_no.display);
        }
        None => projection.bool(false),
    }
    projection.bool(list.display_alignment);
    match list.prev_depth {
        Some(depth) => {
            projection.bool(true);
            projection.i32(depth.raw());
        }
        None => projection.bool(false),
    }
    projection.i32(list.prev_graf);
    match &list.pending_hchars {
        Some(pending) => {
            projection.bool(true);
            let first = pending
                .source
                .first()
                .expect("a pending run owns its first source character");
            projection.font(first.font);
            projection.u32(first.ch as u32);
            projection.usize(pending.insertion_index);
            projection.usize(pending.source.len());
            for source in &pending.source {
                projection.font(source.font);
                projection.u32(source.ch as u32);
            }
            let current = pending
                .source
                .last()
                .expect("a pending run owns its current source character");
            projection.font(current.font);
            projection.u32(current.ch as u32);
            projection.usize(1);
            projection.u32(current.ch as u32);
            projection.bool(false);
        }
        None => projection.bool(false),
    }
    projection.i32(list.space_factor);
    projection.bool(list.no_boundary);
    projection.u8(list.hyphen_language);
    projection.u8(list.left_hyphen_min);
    projection.u8(list.right_hyphen_min);
    projection.u8(list.initial_hyphen_context.0);
    projection.u8(list.initial_hyphen_context.1);
    projection.u8(list.initial_hyphen_context.2);
}

fn hash_optional_u32(value: Option<u32>, projection: &mut EngineBoundaryHasher<'_>) {
    match value {
        Some(value) => {
            projection.bool(true);
            projection.u32(value);
        }
        None => projection.bool(false),
    }
}

const MODE_LIST_IDENTITY_DOMAIN: &[u8] = b"umber-mode-list-semantic-root-v1";
const MODE_NEST_IDENTITY_DOMAIN: &[u8] = b"umber-mode-nest-semantic-root-v1";

fn mode_identity_hasher(domain: &[u8]) -> ahash::AHasher {
    let state = RandomState::with_seeds(
        0x756d_6265_725f_6d6f,
        0x6465_5f69_6465_6e74,
        0x6974_795f_7631_5f66,
        0x6978_6564_5f73_6565,
    );
    let mut hasher = state.build_hasher();
    hasher.write(domain);
    hasher
}

fn mode_list_semantic_identity(list: &ModeList) -> u64 {
    assert!(
        list.is_checkpoint_rootless(),
        "mode identity is captured only at a quiescent checkpoint boundary"
    );
    let mut hasher = mode_identity_hasher(MODE_LIST_IDENTITY_DOMAIN);
    (list.nodes.len() as u64).hash(&mut hasher);
    0_u64.hash(&mut hasher);
    // These transient values cannot cross a restart boundary. Their empty
    // encodings remain part of the canonical mode-list projection.
    0_u64.hash(&mut hasher);
    0_u64.hash(&mut hasher);
    0_u64.hash(&mut hasher);
    0_u64.hash(&mut hasher);
    list.display_alignment.hash(&mut hasher);
    list.prev_depth.map(Scaled::raw).hash(&mut hasher);
    list.prev_graf.hash(&mut hasher);
    0_u64.hash(&mut hasher);
    list.space_factor.hash(&mut hasher);
    list.no_boundary.hash(&mut hasher);
    list.hyphen_language.hash(&mut hasher);
    list.left_hyphen_min.hash(&mut hasher);
    list.right_hyphen_min.hash(&mut hasher);
    list.initial_hyphen_context.hash(&mut hasher);
    hasher.finish()
}

fn mode_nest_semantic_identity(levels: &[ModeLevelSummary]) -> u64 {
    #[cfg(test)]
    MODE_IDENTITY_CAPTURE_CALLS.with(|calls| calls.set(calls.get() + 1));
    let mut hasher = mode_identity_hasher(MODE_NEST_IDENTITY_DOMAIN);
    1_u16.hash(&mut hasher);
    (levels.len() as u64).hash(&mut hasher);
    for level in levels {
        match level.mode {
            Mode::Vertical => 0_u8,
            Mode::InternalVertical => 1,
            Mode::Horizontal => 2,
            Mode::RestrictedHorizontal => 3,
            Mode::Math => 4,
            Mode::DisplayMath => 5,
        }
        .hash(&mut hasher);
        level.entry_line.hash(&mut hasher);
        mode_list_semantic_identity(&level.list).hash(&mut hasher);
    }
    hasher.finish()
}

/// Explicit stack of TeX mode levels with lazy-on-first-mutation rollback frames.
struct ModeNestStorage {
    levels: Vec<ModeLevelSummary>,
    journal_generation: u64,
    next_journal_frame_id: u64,
    journal_frames: Vec<ModeJournalFrame>,
    saved_levels_pool: Vec<Vec<ModeLevelSummary>>,
    scratch: HorizontalModeScratch,
}

impl ModeNestStorage {
    fn new(levels: Vec<ModeLevelSummary>) -> Self {
        Self {
            levels,
            journal_generation: 1,
            next_journal_frame_id: 1,
            journal_frames: Vec::new(),
            saved_levels_pool: Vec::new(),
            scratch: HorizontalModeScratch::default(),
        }
    }

    fn recycle_pending_sources_from(
        scratch: &mut HorizontalModeScratch,
        levels: &mut [ModeLevelSummary],
    ) {
        for level in levels {
            if let Some(value) = level.list.pending_hchars.take() {
                scratch.recycle_pending_source(value.source);
            }
        }
    }

    fn recycle_saved_levels(&mut self, mut saved: Vec<ModeLevelSummary>) {
        Self::recycle_pending_sources_from(&mut self.scratch, &mut saved);
        saved.clear();
        self.saved_levels_pool.push(saved);
    }

    fn recycle_level_pending_sources(&mut self) {
        Self::recycle_pending_sources_from(&mut self.scratch, &mut self.levels);
    }

    fn snapshot_before_mutation(&mut self) {
        if let Some(frame) = self.journal_frames.last_mut()
            && frame.saved.is_none()
        {
            let mut saved = self.saved_levels_pool.pop().unwrap_or_default();
            saved.clear();
            saved.extend(
                self.levels
                    .iter()
                    .map(ModeLevelSummary::clone_operation_projection),
            );
            frame.saved = Some(saved);
        }
    }

    fn validate_cursor(&self, cursor: ModeJournalCursor) -> Result<(), ModeJournalError> {
        let Some(frame) = self.journal_frames.last() else {
            return Err(ModeJournalError::NotInnermost);
        };
        if cursor.generation != self.journal_generation || cursor.generation != frame.generation {
            return Err(ModeJournalError::WrongGeneration);
        }
        if cursor.frame_id != frame.frame_id {
            return Err(ModeJournalError::NotInnermost);
        }
        Ok(())
    }

    fn begin_journal(&mut self) -> ModeJournalCursor {
        let frame_id = self.next_journal_frame_id;
        self.next_journal_frame_id = self
            .next_journal_frame_id
            .checked_add(1)
            .expect("mode journal frame identity overflow");
        self.journal_frames.push(ModeJournalFrame {
            generation: self.journal_generation,
            frame_id,
            saved: None,
        });
        ModeJournalCursor {
            generation: self.journal_generation,
            frame_id,
        }
    }

    fn commit_journal(&mut self, cursor: ModeJournalCursor) -> Result<(), ModeJournalError> {
        self.validate_cursor(cursor)?;
        let frame = self.journal_frames.pop().expect("validated frame exists");
        if let Some(saved) = frame.saved {
            if let Some(parent) = self.journal_frames.last_mut()
                && parent.saved.is_none()
            {
                parent.saved = Some(saved);
            } else {
                self.recycle_saved_levels(saved);
            }
        }
        if self.journal_frames.is_empty() {
            self.scratch.clear();
        }
        Ok(())
    }

    fn roll_journal(&mut self, cursor: &mut ModeJournalCursor) -> Result<(), ModeJournalError> {
        self.validate_cursor(*cursor)?;
        let frame = self
            .journal_frames
            .last_mut()
            .expect("validated frame exists");
        if let Some(saved) = frame.saved.take() {
            self.recycle_saved_levels(saved);
        }
        self.scratch.clear();
        Ok(())
    }

    fn rollback_journal(&mut self, cursor: ModeJournalCursor) -> Result<(), ModeJournalError> {
        self.validate_cursor(cursor)?;
        let frame = self.journal_frames.pop().expect("validated frame exists");
        if let Some(saved) = frame.saved {
            self.recycle_level_pending_sources();
            let old_levels = std::mem::replace(&mut self.levels, saved);
            self.recycle_saved_levels(old_levels);
        }
        self.scratch.clear();
        Ok(())
    }

    #[cfg(test)]
    fn reset_journal_for_test(&mut self) {
        assert!(self.journal_frames.is_empty());
        self.journal_generation = self.journal_generation.wrapping_add(1);
    }
}

static NEXT_MODE_CHECKPOINT_OWNER: AtomicUsize = AtomicUsize::new(1);

/// Opaque bounded root of one mode timeline position.
pub(crate) struct ModeCheckpoint {
    owner: usize,
    outer: ModeLevelSummary,
    reachable_state_identity_root: Option<u64>,
}

impl Clone for ModeCheckpoint {
    fn clone(&self) -> Self {
        Self {
            owner: self.owner,
            outer: self.outer.clone_rootless(),
            reachable_state_identity_root: self.reachable_state_identity_root,
        }
    }
}

impl std::fmt::Debug for ModeCheckpoint {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ModeCheckpoint")
            .field("owner", &self.owner)
            .finish_non_exhaustive()
    }
}

impl ModeCheckpoint {
    #[cfg(feature = "profiling")]
    pub(crate) fn replay_work(&self) -> u64 {
        0
    }

    pub(crate) fn retention_owner_address(&self) -> usize {
        self.owner
    }

    pub(crate) const fn reachable_state_identity_root(&self) -> Option<u64> {
        self.reachable_state_identity_root
    }

    pub(crate) fn retained_owner_bytes(&self) -> usize {
        std::mem::size_of::<ModeLevelSummary>()
    }

    pub(crate) fn retains_page_node_handles(&self) -> bool {
        false
    }

    pub(crate) fn summary(&self) -> ModeNestSummary {
        ModeNestSummary {
            levels: vec![self.outer.clone_rootless()],
        }
    }
}

pub struct ModeNest {
    storage: ModeNestStorage,
    /// TeX82 §216's maximum pre-push `nest_ptr`. This runtime diagnostic is
    /// intentionally absent from summaries, semantic equality, and hashes.
    max_nest_stack: usize,
}

impl std::fmt::Debug for ModeNest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ModeNest")
            .field("levels", &self.storage.levels)
            .finish()
    }
}

impl PartialEq for ModeNest {
    fn eq(&self, other: &Self) -> bool {
        self.storage.levels == other.storage.levels
    }
}

impl Default for ModeNest {
    fn default() -> Self {
        Self::new()
    }
}

impl ModeNest {
    /// TeX82 §11's maximum number of simultaneously saved semantic levels.
    const TEX82_NEST_SIZE: usize = 40;
    const MAX_LIVE_LEVELS: usize = Self::TEX82_NEST_SIZE + 1;

    /// Creates the outer main vertical nest level.
    #[must_use]
    pub fn new() -> Self {
        let mut levels = Vec::with_capacity(Self::MAX_LIVE_LEVELS);
        levels.push(ModeLevelSummary::new(Mode::Vertical));
        Self {
            storage: ModeNestStorage::new(levels),
            max_nest_stack: 0,
        }
    }

    /// Rehydrates a nest from snapshot summary state.
    pub fn from_summary(summary: ModeNestSummary) -> Result<Self, ExecError> {
        if summary.levels.is_empty() {
            return Err(ExecError::EmptyModeNestSummary);
        }
        if summary.levels.len() > Self::MAX_LIVE_LEVELS {
            return Err(ExecError::Fatal(tex_command::FatalError::overflow(
                "semantic nest size",
                Self::TEX82_NEST_SIZE as i32,
            )));
        }
        Ok(Self {
            storage: ModeNestStorage::new(summary.levels),
            max_nest_stack: 0,
        })
    }

    #[cfg(test)]
    pub(super) fn reset_journal_for_test(&mut self) {
        self.storage.reset_journal_for_test();
    }

    pub(crate) fn begin_journal(&mut self) -> ModeJournalCursor {
        self.storage.begin_journal()
    }

    pub(crate) fn commit_journal(
        &mut self,
        cursor: ModeJournalCursor,
    ) -> Result<(), ModeJournalError> {
        self.storage.commit_journal(cursor)
    }

    pub(crate) fn roll_journal(
        &mut self,
        cursor: &mut ModeJournalCursor,
    ) -> Result<(), ModeJournalError> {
        self.storage.roll_journal(cursor)
    }

    pub(crate) fn rollback_journal(
        &mut self,
        cursor: ModeJournalCursor,
    ) -> Result<(), ModeJournalError> {
        self.storage.rollback_journal(cursor)
    }

    #[must_use]
    pub fn summary(&self) -> ModeNestSummary {
        ModeNestSummary {
            levels: self
                .storage
                .levels
                .iter()
                .map(|level| {
                    #[cfg(test)]
                    {
                        level.clone_operation_projection()
                    }
                    #[cfg(not(test))]
                    {
                        level.clone_rootless()
                    }
                })
                .collect(),
        }
    }

    pub(crate) fn levels(&self) -> &[ModeLevelSummary] {
        &self.storage.levels
    }

    pub(crate) fn semantic_fingerprint(&self, universe: &Universe) -> u64 {
        semantic_fingerprint_levels(&self.storage.levels, universe)
    }

    #[doc(hidden)]
    pub fn enable_reachable_state_identity(&mut self) {}

    pub(crate) fn checkpoint_with_identity(
        &mut self,
        wants_reachable_state_identity: bool,
    ) -> ModeCheckpoint {
        assert!(
            self.restart_checkpoint_is_quiescent(),
            "restart checkpoint requires one quiescent empty outer vertical mode"
        );
        self.storage.scratch.clear();
        let reachable_state_identity_root = wants_reachable_state_identity
            .then(|| mode_nest_semantic_identity(&self.storage.levels));
        let owner = NEXT_MODE_CHECKPOINT_OWNER.fetch_add(1, Ordering::Relaxed);
        assert_ne!(owner, 0, "mode checkpoint owner identity exhausted");
        ModeCheckpoint {
            owner,
            outer: self.storage.levels[0].clone_rootless(),
            reachable_state_identity_root,
        }
    }

    pub(crate) fn restart_checkpoint_is_quiescent(&self) -> bool {
        self.storage.levels.len() == 1
            && self.storage.levels[0].mode == Mode::Vertical
            && self.storage.levels[0].list.is_checkpoint_rootless()
    }

    pub(crate) fn restore_checkpoint(
        &mut self,
        checkpoint: &ModeCheckpoint,
    ) -> Result<(), ExecError> {
        self.storage.recycle_level_pending_sources();
        self.storage.levels.clear();
        self.storage.levels.push(checkpoint.outer.clone_rootless());
        self.storage.journal_frames.clear();
        self.storage.journal_generation = self.storage.journal_generation.wrapping_add(1);
        self.storage.scratch.clear();
        Ok(())
    }

    pub(crate) fn fork_checkpoint(checkpoint: &ModeCheckpoint) -> Result<Self, ExecError> {
        let mut levels = Vec::with_capacity(Self::MAX_LIVE_LEVELS);
        levels.push(checkpoint.outer.clone_rootless());
        Ok(Self {
            storage: ModeNestStorage::new(levels),
            max_nest_stack: 0,
        })
    }

    #[must_use]
    pub fn depth(&self) -> usize {
        self.storage.levels.len()
    }

    /// TeX82 §216's maximum `nest_ptr` observed before a semantic push.
    #[must_use]
    pub const fn maximum_saved_depth(&self) -> usize {
        self.max_nest_stack
    }

    pub(crate) fn retain_maximum_saved_depth(&mut self, maximum: usize) {
        self.max_nest_stack = self.max_nest_stack.max(maximum);
    }

    #[must_use]
    pub fn current_mode(&self) -> Mode {
        self.storage
            .levels
            .last()
            .expect("ModeNest always has at least one level")
            .mode()
    }

    pub fn push(&mut self, mode: Mode) -> Result<(), ExecError> {
        self.push_at_line(mode, 0)
    }

    pub(crate) fn push_at_line(&mut self, mode: Mode, entry_line: i32) -> Result<(), ExecError> {
        let depth = self.storage.levels.len();
        if depth > Self::TEX82_NEST_SIZE {
            return Err(ExecError::Fatal(tex_command::FatalError::overflow(
                "semantic nest size",
                Self::TEX82_NEST_SIZE as i32,
            )));
        }
        self.max_nest_stack = self.max_nest_stack.max(depth.saturating_sub(1));
        self.storage.snapshot_before_mutation();
        let mut level = ModeLevelSummary::new(mode);
        level.set_entry_line(entry_line);
        if matches!(mode, Mode::Horizontal | Mode::RestrictedHorizontal) {
            level.mutate_list(|list| list.set_space_factor(1000));
        }
        self.storage.levels.push(level);
        Ok(())
    }

    pub fn pop(&mut self) -> Result<ModeLevelSummary, ExecError> {
        if self.storage.levels.len() == 1 {
            return Err(ExecError::CannotPopBaseMode);
        }
        if self.current_list().pending_hchars().is_some() {
            return Err(ExecError::UncommittedPendingHchars);
        }
        self.storage.snapshot_before_mutation();
        let popped = self
            .storage
            .levels
            .pop()
            .expect("length checked before popping mode level");
        self.storage.scratch.clear();
        Ok(popped)
    }

    pub fn current_list(&self) -> &ModeList {
        self.storage
            .levels
            .last()
            .expect("ModeNest always has at least one level")
            .list()
    }

    pub(crate) fn horizontal_mode_scratch_mut(&mut self) -> &mut HorizontalModeScratch {
        &mut self.storage.scratch
    }

    pub(crate) fn reshape_open_type_runs_list(
        &mut self,
        stores: &mut CommandContext<'_>,
        source: tex_state::page_node_arena::PageListId,
    ) -> tex_state::page_node_arena::PageListId {
        self.storage
            .scratch
            .reshape_open_type_runs_list(stores, source)
    }

    pub fn push_current_node(&mut self, stores: &mut CommandContext<'_>, node: Node) {
        self.current_list_mutation().push(stores, node);
    }

    pub(crate) fn current_list_mutation(&mut self) -> ModeListMutation<'_> {
        self.storage.snapshot_before_mutation();
        let (levels, scratch) = (&mut self.storage.levels, &mut self.storage.scratch);
        let list = &mut levels
            .last_mut()
            .expect("ModeNest always has at least one level")
            .list;
        ModeListMutation {
            list,
            scratch: Some(scratch),
        }
    }

    pub(crate) fn list_mutation(&mut self, index: usize) -> Option<ModeListMutation<'_>> {
        self.storage.levels.get(index)?;
        self.storage.snapshot_before_mutation();
        let (levels, scratch) = (&mut self.storage.levels, &mut self.storage.scratch);
        let list = &mut levels[index].list;
        Some(ModeListMutation {
            list,
            scratch: Some(scratch),
        })
    }

    #[must_use]
    pub fn enclosing_vertical_prev_graf(&self) -> i32 {
        let storage = &self.storage;
        let index = enclosing_vertical_index(&storage.levels);
        storage.levels[index].list().prev_graf()
    }

    #[must_use]
    pub fn enclosing_vertical_prev_depth(&self) -> Option<Scaled> {
        let storage = &self.storage;
        let index = enclosing_vertical_index(&storage.levels);
        storage.levels[index].list().prev_depth()
    }

    pub fn set_enclosing_vertical_prev_graf(&mut self, lines: i32) {
        let index = enclosing_vertical_index(&self.storage.levels);
        self.list_mutation(index)
            .expect("enclosing vertical level exists")
            .set_prev_graf(lines);
    }
}

fn enclosing_vertical_index(levels: &[ModeLevelSummary]) -> usize {
    levels
        .iter()
        .rposition(|level| matches!(level.mode(), Mode::Vertical | Mode::InternalVertical))
        .expect("base vertical level is always present")
}

#[cfg(test)]
mod tests;
