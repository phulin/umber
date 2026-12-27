//! Snapshot-owned page-builder state backed by ref-counted [`PageListId`]s.

use crate::glue::GlueSpec;
use crate::node::{GlueSpecOrigin, Node, NodeTokenKey};
use crate::node_sequence::SemanticSequenceIdentity;
use crate::node_view::{NodeCursor, NodeCursorIter};
use crate::page_node_arena::{PageListError, PageListId};
use crate::scaled::Scaled;
use ahash::RandomState;
use serde::{Deserialize, Serialize};
use std::hash::{BuildHasher, Hash, Hasher};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_PAGE_OWNER: AtomicU64 = AtomicU64::new(1);

/// TeX's `awful_bad` sentinel, `2^30 - 1`.
pub const AWFUL_BAD: i32 = 0o7777777777;

/// TeX's infinite penalty threshold.
pub const INF_PENALTY: i32 = 10_000;

/// TeX's forced-eject penalty threshold.
pub const EJECT_PENALTY: i32 = -INF_PENALTY;

/// TeX.web's page-break cost for infinitely bad, non-awful breaks.
pub const DEPLORABLE: i32 = 100_000;

/// One of TeX's user-visible `page_so_far` dimensions.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum PageDimension {
    Goal,
    Total,
    Stretch,
    FilStretch,
    FillStretch,
    FilllStretch,
    Shrink,
    Depth,
}

impl PageDimension {
    #[must_use]
    pub const fn index(self) -> u8 {
        match self {
            Self::Goal => 0,
            Self::Total => 1,
            Self::Stretch => 2,
            Self::FilStretch => 3,
            Self::FillStretch => 4,
            Self::FilllStretch => 5,
            Self::Shrink => 6,
            Self::Depth => 7,
        }
    }

    #[must_use]
    pub const fn from_index(index: u8) -> Option<Self> {
        match index {
            0 => Some(Self::Goal),
            1 => Some(Self::Total),
            2 => Some(Self::Stretch),
            3 => Some(Self::FilStretch),
            4 => Some(Self::FillStretch),
            5 => Some(Self::FilllStretch),
            6 => Some(Self::Shrink),
            7 => Some(Self::Depth),
            _ => None,
        }
    }
}

/// Page-builder integer quantities that are not Env integer parameters.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum PageInteger {
    DeadCycles,
    InsertPenalties,
}

impl PageInteger {
    #[must_use]
    pub const fn index(self) -> u8 {
        match self {
            Self::DeadCycles => 0,
            Self::InsertPenalties => 1,
        }
    }

    #[must_use]
    pub const fn from_index(index: u8) -> Option<Self> {
        match index {
            0 => Some(Self::DeadCycles),
            1 => Some(Self::InsertPenalties),
            _ => None,
        }
    }
}

/// TeX82's single mark-class page mark slots.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum PageMark {
    Top,
    First,
    Bot,
    SplitFirst,
    SplitBot,
}

impl PageMark {
    #[must_use]
    pub const fn index(self) -> u8 {
        match self {
            Self::Top => 0,
            Self::First => 1,
            Self::Bot => 2,
            Self::SplitFirst => 3,
            Self::SplitBot => 4,
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct MarkClassState {
    marks: [Option<NodeTokenKey>; 5],
}

impl MarkClassState {
    fn get(&self, mark: PageMark) -> Option<&NodeTokenKey> {
        self.marks[usize::from(mark.index())].as_ref()
    }

    fn set(&mut self, mark: PageMark, value: NodeTokenKey) {
        self.marks[usize::from(mark.index())] = Some(value);
    }

    fn clear(&mut self, mark: PageMark) {
        self.marks[usize::from(mark.index())] = None;
    }

    fn is_empty(&self) -> bool {
        self.marks.iter().all(Option::is_none)
    }
}

/// The page contents state machine from TeX.web.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum PageContents {
    #[default]
    Empty,
    InsertsOnly,
    BoxThere,
}

impl PageContents {
    #[must_use]
    pub const fn has_box(self) -> bool {
        matches!(self, Self::BoxThere)
    }

    #[must_use]
    pub const fn is_empty(self) -> bool {
        matches!(self, Self::Empty)
    }
}

/// A recorded best page break.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub struct PageBreak {
    index: usize,
}

impl PageBreak {
    #[must_use]
    pub const fn new(index: usize) -> Self {
        Self { index }
    }

    #[must_use]
    pub const fn index(self) -> usize {
        self.index
    }
}

/// A pending call to the output-routine fire-up implementation.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub struct PageFireUp {
    best_break: PageBreak,
    best_size: Scaled,
    trigger: PageBreak,
}

impl PageFireUp {
    #[must_use]
    pub const fn new(best_break: PageBreak, best_size: Scaled, trigger: PageBreak) -> Self {
        Self {
            best_break,
            best_size,
            trigger,
        }
    }

    #[must_use]
    pub const fn best_break(self) -> PageBreak {
        self.best_break
    }

    #[must_use]
    pub const fn best_size(self) -> Scaled {
        self.best_size
    }

    #[must_use]
    pub const fn trigger(self) -> PageBreak {
        self.trigger
    }
}

/// Opaque page-builder position bracketing one TeX82 §1054 end-job ejection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PageBuilderProgressToken(u64);

/// Per-class insertion status while the current page is being built.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub enum PageInsertionStatus {
    Inserting,
    SplitUp {
        broken_ins_index: usize,
        broken_at: Option<usize>,
    },
}

/// TeX.web page insertion record for one insertion class.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub struct PageInsertion {
    class: u16,
    status: PageInsertionStatus,
    height: Scaled,
    last_ins_index: Option<usize>,
    best_ins_index: Option<usize>,
}

impl PageInsertion {
    #[must_use]
    pub const fn new(class: u16, height: Scaled) -> Self {
        Self {
            class,
            status: PageInsertionStatus::Inserting,
            height,
            last_ins_index: None,
            best_ins_index: None,
        }
    }

    #[must_use]
    pub const fn class(&self) -> u16 {
        self.class
    }

    #[must_use]
    pub const fn status(&self) -> PageInsertionStatus {
        self.status
    }

    pub fn set_status(&mut self, status: PageInsertionStatus) {
        self.status = status;
    }

    #[must_use]
    pub const fn height(&self) -> Scaled {
        self.height
    }

    pub fn set_height(&mut self, height: Scaled) {
        self.height = height;
    }

    #[must_use]
    pub const fn last_ins_index(&self) -> Option<usize> {
        self.last_ins_index
    }

    pub fn set_last_ins_index(&mut self, index: Option<usize>) {
        self.last_ins_index = index;
    }

    #[must_use]
    pub const fn best_ins_index(&self) -> Option<usize> {
        self.best_ins_index
    }
}

/// Borrowed canonical contribution list.
#[derive(Clone, Copy)]
pub struct PageContributionView<'a> {
    nodes: NodeCursor<'a>,
}

impl<'a> PageContributionView<'a> {
    #[must_use]
    pub fn len(self) -> usize {
        self.nodes.len()
    }

    #[must_use]
    pub fn is_empty(self) -> bool {
        self.len() == 0
    }

    #[must_use]
    pub fn get(self, index: usize) -> Option<crate::NodeView<'a>> {
        self.nodes.get(index)
    }

    #[must_use]
    pub fn front(self) -> Option<crate::NodeView<'a>> {
        self.get(0)
    }

    #[must_use]
    pub fn back(self) -> Option<crate::NodeView<'a>> {
        self.len().checked_sub(1).and_then(|index| self.get(index))
    }

    pub fn iter(self) -> PageContributionIter<'a> {
        self.nodes.iter()
    }

    #[must_use]
    pub fn to_vec(self) -> Vec<Node> {
        self.iter().map(|node| node.to_owned()).collect()
    }
}

pub type PageContributionIter<'a> = NodeCursorIter<'a>;
pub(crate) type PageCurrentIter<'a> = NodeCursorIter<'a>;

pub struct PageInsertionView<'a> {
    insertions: &'a [PageInsertion],
}

impl<'a> PageInsertionView<'a> {
    pub fn iter(&self) -> core::iter::Copied<core::slice::Iter<'a, PageInsertion>> {
        self.insertions.iter().copied()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.insertions.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.insertions.is_empty()
    }

    #[must_use]
    pub fn to_vec(&self) -> Vec<PageInsertion> {
        self.insertions.to_vec()
    }
}

/// Detached page node carrier returned when popping or removing from a page list.
#[must_use = "a detached page node must be returned to a page destination or explicitly discarded"]
#[derive(Clone, Debug)]
pub struct PageNodeCarrier {
    list: PageListId,
}

impl PageNodeCarrier {
    #[must_use]
    pub fn list(&self) -> PageListId {
        self.list.clone()
    }

    #[must_use]
    pub fn node(&self) -> crate::NodeView<'_> {
        self.list
            .cursor()
            .get(0)
            .expect("page carrier contains one node")
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct PageSemanticRoots {
    insertions: u64,
    marks: u64,
}

/// Ref-counted checkpoint snapshot of [`PageBuilderState`].
#[derive(Clone, Debug)]
pub(crate) struct PageCheckpoint {
    owner: u64,
    snapshot: Arc<PageBuilderState>,
    reachable_state_identity_root: Option<u64>,
}

impl PageCheckpoint {
    #[must_use]
    pub(crate) const fn reachable_state_identity_root(&self) -> Option<u64> {
        self.reachable_state_identity_root
    }
}

/// Snapshot-owned state for TeX.web's page builder.
#[derive(Clone, Debug)]
pub(crate) struct PageBuilderState {
    owner: u64,
    contribution: PageListId,
    current_page: PageListId,
    page_discards: PageListId,
    split_discards: PageListId,
    page_goal: Scaled,
    page_total: Scaled,
    page_stretch: Scaled,
    page_fil_stretch: Scaled,
    page_fill_stretch: Scaled,
    page_filll_stretch: Scaled,
    page_shrink: Scaled,
    page_depth: Scaled,
    page_max_depth: Scaled,
    contents: PageContents,
    last_glue: Option<(GlueSpec, GlueSpecOrigin)>,
    last_penalty: i32,
    last_kern: Scaled,
    last_node_type: i32,
    insert_penalties: i32,
    dead_cycles: i32,
    least_page_cost: i32,
    best_page_break: Option<PageBreak>,
    best_size: Scaled,
    fire_up: Option<PageFireUp>,
    progress: PageBuilderProgressToken,
    end_job_ejection: Option<PageBuilderProgressToken>,
    resume_after_output: bool,
    insertions: Vec<PageInsertion>,
    insertion_positions: Vec<Option<u16>>,
    top_mark: Option<NodeTokenKey>,
    first_mark: Option<NodeTokenKey>,
    bot_mark: Option<NodeTokenKey>,
    split_first_mark: Option<NodeTokenKey>,
    split_bot_mark: Option<NodeTokenKey>,
    mark_classes: Vec<(u16, MarkClassState)>,
    mark_class_positions: Vec<Option<u16>>,
    tex82_dynamic_words: usize,
    etex_dynamic_words: usize,
    identity_enabled: bool,
    semantic_roots: PageSemanticRoots,
}

impl Default for PageBuilderState {
    fn default() -> Self {
        Self {
            owner: NEXT_PAGE_OWNER.fetch_add(1, Ordering::Relaxed),
            contribution: PageListId::empty(),
            current_page: PageListId::empty(),
            page_discards: PageListId::empty(),
            split_discards: PageListId::empty(),
            page_goal: Scaled::from_raw(0),
            page_total: Scaled::from_raw(0),
            page_stretch: Scaled::from_raw(0),
            page_fil_stretch: Scaled::from_raw(0),
            page_fill_stretch: Scaled::from_raw(0),
            page_filll_stretch: Scaled::from_raw(0),
            page_shrink: Scaled::from_raw(0),
            page_depth: Scaled::from_raw(0),
            page_max_depth: Scaled::from_raw(0),
            contents: PageContents::Empty,
            last_glue: None,
            last_penalty: 0,
            last_kern: Scaled::from_raw(0),
            last_node_type: -1,
            insert_penalties: 0,
            dead_cycles: 0,
            least_page_cost: AWFUL_BAD,
            best_page_break: None,
            best_size: Scaled::from_raw(0),
            fire_up: None,
            progress: PageBuilderProgressToken(0),
            end_job_ejection: None,
            resume_after_output: false,
            insertions: Vec::new(),
            insertion_positions: Vec::new(),
            top_mark: None,
            first_mark: None,
            bot_mark: None,
            split_first_mark: None,
            split_bot_mark: None,
            mark_classes: Vec::new(),
            mark_class_positions: Vec::new(),
            tex82_dynamic_words: 0,
            etex_dynamic_words: 0,
            identity_enabled: false,
            semantic_roots: PageSemanticRoots::default(),
        }
    }
}

/// Replaces one box wrapper's width/height/depth dimension while sharing its
/// child list via O(1) ref-count clone.
pub(crate) fn set_box_list_dimension(
    root: &PageListId,
    dimension: crate::command_context::BoxDimension,
    value: Scaled,
    track_identity: bool,
) -> Option<(Scaled, PageListId)> {
    let mut node = root.as_slice().first()?.clone();
    let box_node = match &mut node {
        Node::HList(box_node) | Node::VList(box_node) => box_node,
        _ => return None,
    };
    let slot = match dimension {
        crate::command_context::BoxDimension::Width => &mut box_node.width,
        crate::command_context::BoxDimension::Height => &mut box_node.height,
        crate::command_context::BoxDimension::Depth => &mut box_node.depth,
    };
    let previous = *slot;
    *slot = value;
    Some((previous, PageListId::from_vec(vec![node], track_identity)))
}

impl PageBuilderState {
    pub(crate) fn owner_id(&self) -> crate::CheckpointOwnerId {
        crate::CheckpointOwnerId::from_owner(self)
    }

    pub(crate) const fn identity_enabled(&self) -> bool {
        self.identity_enabled
    }

    pub(crate) fn capture_checkpoint(&self) -> PageCheckpoint {
        PageCheckpoint {
            owner: self.owner,
            reachable_state_identity_root: self.reachable_state_identity_root(),
            snapshot: Arc::new(self.clone()),
        }
    }

    pub(crate) fn validates_checkpoint(&self, checkpoint: &PageCheckpoint) -> bool {
        checkpoint.owner == self.owner
    }

    pub(crate) fn restore_checkpoint(
        &mut self,
        checkpoint: &PageCheckpoint,
    ) -> Result<(), PageListError> {
        if !self.validates_checkpoint(checkpoint) {
            return Err(PageListError::InvalidCheckpoint);
        }
        *self = (*checkpoint.snapshot).clone();
        Ok(())
    }

    pub(crate) fn fork_checkpoint(
        &self,
        checkpoint: &PageCheckpoint,
    ) -> Result<Self, PageListError> {
        if !self.validates_checkpoint(checkpoint) {
            return Err(PageListError::InvalidCheckpoint);
        }
        Ok((*checkpoint.snapshot).clone())
    }

    fn advance_progress(&mut self) {
        self.progress.0 = self.progress.0.wrapping_add(1);
    }

    pub(crate) fn begin_end_job_ejection(
        &mut self,
    ) -> Result<PageBuilderProgressToken, PageBuilderProgressToken> {
        let position = self.progress;
        if self.end_job_ejection == Some(position) {
            #[cfg(feature = "profiling")]
            crate::measurement::record_hot_core_page_builder_transition(
                crate::measurement::HotCorePageBuilderTransition::EndJobIdenticalState,
            );
            return Err(position);
        }
        self.end_job_ejection = Some(position);
        #[cfg(feature = "profiling")]
        crate::measurement::record_hot_core_page_builder_transition(
            crate::measurement::HotCorePageBuilderTransition::EndJobEjectionStarted,
        );
        Ok(position)
    }

    pub(crate) fn complete_end_job_ejection(&mut self, started: PageBuilderProgressToken) -> bool {
        let progressed = self.progress.0 != started.0;
        #[cfg(feature = "profiling")]
        crate::measurement::record_hot_core_page_builder_transition(if progressed {
            crate::measurement::HotCorePageBuilderTransition::EndJobEjectionProgressed
        } else {
            crate::measurement::HotCorePageBuilderTransition::EndJobIdenticalState
        });
        progressed
    }

    pub(crate) fn finish_end_job(&mut self) {
        self.end_job_ejection = None;
        self.resume_after_output = false;
    }

    pub(crate) const fn resume_after_output_pending(&self) -> bool {
        self.resume_after_output
    }

    pub(crate) fn take_resume_after_output(&mut self) -> bool {
        if !self.resume_after_output {
            return false;
        }
        self.resume_after_output = false;
        #[cfg(feature = "profiling")]
        crate::measurement::record_hot_core_page_builder_transition(
            crate::measurement::HotCorePageBuilderTransition::OutputBuilderResumed,
        );
        true
    }

    pub(crate) fn enable_reachable_state_identity(&mut self) {
        if self.identity_enabled {
            return;
        }
        assert!(
            self.contribution.is_empty()
                && self.current_page.is_empty()
                && self.page_discards.is_empty()
                && self.split_discards.is_empty()
                && self.insertions.is_empty()
                && self.mark_classes.is_empty()
                && self.top_mark.is_none()
                && self.first_mark.is_none()
                && self.bot_mark.is_none()
                && self.split_first_mark.is_none()
                && self.split_bot_mark.is_none(),
            "page semantic identity must be selected before execution"
        );
        self.identity_enabled = true;
        self.semantic_roots.insertions = self
            .insertions
            .iter()
            .fold(0_u64, |root, value| root ^ insertion_identity(*value));
        self.semantic_roots.marks = self.current_marks_identity();
    }

    pub(crate) fn reachable_state_identity_root(&self) -> Option<u64> {
        if !self.identity_enabled {
            return None;
        }
        let mut hasher = page_identity_hasher(b"umber-page-semantic-root-v1");
        1_u16.hash(&mut hasher);
        match self.contents {
            PageContents::Empty => 0_u8,
            PageContents::InsertsOnly => 1,
            PageContents::BoxThere => 2,
        }
        .hash(&mut hasher);
        for value in [
            self.page_goal,
            self.page_total,
            self.page_stretch,
            self.page_fil_stretch,
            self.page_fill_stretch,
            self.page_filll_stretch,
            self.page_shrink,
            self.page_depth,
            self.page_max_depth,
        ] {
            value.raw().hash(&mut hasher);
        }
        match self.last_glue {
            Some((glue, origin)) => {
                1_u8.hash(&mut hasher);
                hash_page_glue(glue, &mut hasher);
                origin.hash(&mut hasher);
            }
            None => 0_u8.hash(&mut hasher),
        }
        self.last_penalty.hash(&mut hasher);
        self.last_kern.raw().hash(&mut hasher);
        self.last_node_type.hash(&mut hasher);
        self.insert_penalties.hash(&mut hasher);
        self.dead_cycles.hash(&mut hasher);
        self.least_page_cost.hash(&mut hasher);
        self.best_page_break
            .map(|value| value.index() as u64)
            .hash(&mut hasher);
        self.best_size.raw().hash(&mut hasher);
        self.fire_up
            .map(|value| {
                (
                    value.best_break().index() as u64,
                    value.best_size().raw(),
                    value.trigger().index() as u64,
                )
            })
            .hash(&mut hasher);
        for sequence in [
            list_identity(&self.contribution),
            list_identity(&self.current_page),
            list_identity(&self.page_discards),
            list_identity(&self.split_discards),
        ] {
            (sequence.len() as u64).hash(&mut hasher);
            sequence.raw().hash(&mut hasher);
        }
        self.semantic_roots.insertions.hash(&mut hasher);
        self.semantic_roots.marks.hash(&mut hasher);
        Some(hasher.finish())
    }

    fn current_marks_identity(&self) -> u64 {
        let mut marks = 0_u64;
        for (mark, value) in [
            (PageMark::Top, self.top_mark.as_ref()),
            (PageMark::First, self.first_mark.as_ref()),
            (PageMark::Bot, self.bot_mark.as_ref()),
            (PageMark::SplitFirst, self.split_first_mark.as_ref()),
            (PageMark::SplitBot, self.split_bot_mark.as_ref()),
        ] {
            if let Some(value) = value {
                marks ^= mark_identity(0, mark, value);
            }
        }
        for (class, state) in &self.mark_classes {
            for mark in [
                PageMark::Top,
                PageMark::First,
                PageMark::Bot,
                PageMark::SplitFirst,
                PageMark::SplitBot,
            ] {
                if let Some(value) = state.get(mark) {
                    marks ^= mark_identity(*class, mark, value);
                }
            }
        }
        marks
    }

    pub(crate) fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(
                self.insertions
                    .capacity()
                    .saturating_mul(std::mem::size_of::<PageInsertion>()),
            )
            .saturating_add(
                self.insertion_positions
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Option<u16>>()),
            )
            .saturating_add(
                self.mark_classes
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(u16, MarkClassState)>()),
            )
            .saturating_add(
                self.mark_class_positions
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Option<u16>>()),
            )
    }

    pub(crate) fn is_format_empty(&self) -> bool {
        self.contribution.is_empty()
            && self.current_page.is_empty()
            && self.page_goal == Scaled::from_raw(0)
            && self.page_total == Scaled::from_raw(0)
            && self.page_stretch == Scaled::from_raw(0)
            && self.page_fil_stretch == Scaled::from_raw(0)
            && self.page_fill_stretch == Scaled::from_raw(0)
            && self.page_filll_stretch == Scaled::from_raw(0)
            && self.page_shrink == Scaled::from_raw(0)
            && self.page_depth == Scaled::from_raw(0)
            && self.page_max_depth == Scaled::from_raw(0)
            && self.contents == PageContents::Empty
            && self.last_glue.is_none()
            && self.last_penalty == 0
            && self.last_kern == Scaled::from_raw(0)
            && self.last_node_type == -1
            && self.insert_penalties == 0
            && self.dead_cycles == 0
            && self.least_page_cost == AWFUL_BAD
            && self.best_page_break.is_none()
            && self.best_size == Scaled::from_raw(0)
            && self.fire_up.is_none()
            && self.insertions.is_empty()
            && self.insertion_positions.is_empty()
            && self.top_mark.is_none()
            && self.first_mark.is_none()
            && self.bot_mark.is_none()
            && self.split_first_mark.is_none()
            && self.split_bot_mark.is_none()
            && self.mark_classes.is_empty()
            && self.mark_class_positions.is_empty()
    }

    pub(crate) fn dimension(
        &self,
        dimension: PageDimension,
        output_routine_active: bool,
    ) -> Scaled {
        if self.contents.is_empty() && !output_routine_active {
            return match dimension {
                PageDimension::Goal => Scaled::MAX_DIMEN,
                _ => Scaled::from_raw(0),
            };
        }
        self.raw_dimension(dimension)
    }

    pub(crate) const fn raw_dimension(&self, dimension: PageDimension) -> Scaled {
        match dimension {
            PageDimension::Goal => self.page_goal,
            PageDimension::Total => self.page_total,
            PageDimension::Stretch => self.page_stretch,
            PageDimension::FilStretch => self.page_fil_stretch,
            PageDimension::FillStretch => self.page_fill_stretch,
            PageDimension::FilllStretch => self.page_filll_stretch,
            PageDimension::Shrink => self.page_shrink,
            PageDimension::Depth => self.page_depth,
        }
    }

    pub(crate) fn set_dimension(&mut self, dimension: PageDimension, value: Scaled) {
        match dimension {
            PageDimension::Goal => self.page_goal = value,
            PageDimension::Total => self.page_total = value,
            PageDimension::Stretch => self.page_stretch = value,
            PageDimension::FilStretch => self.page_fil_stretch = value,
            PageDimension::FillStretch => self.page_fill_stretch = value,
            PageDimension::FilllStretch => self.page_filll_stretch = value,
            PageDimension::Shrink => self.page_shrink = value,
            PageDimension::Depth => self.page_depth = value,
        }
    }

    pub(crate) const fn integer(&self, integer: PageInteger) -> i32 {
        match integer {
            PageInteger::DeadCycles => self.dead_cycles,
            PageInteger::InsertPenalties => self.insert_penalties,
        }
    }

    pub(crate) fn set_integer(&mut self, integer: PageInteger, value: i32) {
        match integer {
            PageInteger::DeadCycles => self.dead_cycles = value,
            PageInteger::InsertPenalties => self.insert_penalties = value,
        }
    }

    pub(crate) fn mark(&self, mark: PageMark) -> NodeTokenKey {
        self.mark_root(mark).copied().unwrap_or_default()
    }

    pub(crate) fn mark_value(&self, mark: PageMark) -> Option<&NodeTokenKey> {
        self.mark_root(mark)
    }

    pub(crate) fn mark_root(&self, mark: PageMark) -> Option<&NodeTokenKey> {
        match mark {
            PageMark::Top => self.top_mark.as_ref(),
            PageMark::First => self.first_mark.as_ref(),
            PageMark::Bot => self.bot_mark.as_ref(),
            PageMark::SplitFirst => self.split_first_mark.as_ref(),
            PageMark::SplitBot => self.split_bot_mark.as_ref(),
        }
    }

    pub(crate) fn set_mark(&mut self, mark: PageMark, value: NodeTokenKey) {
        if self.identity_enabled {
            if let Some(old) = self.mark_value(mark) {
                self.semantic_roots.marks ^= mark_identity(0, mark, old);
            }
            self.semantic_roots.marks ^= mark_identity(0, mark, &value);
        }
        *match mark {
            PageMark::Top => &mut self.top_mark,
            PageMark::First => &mut self.first_mark,
            PageMark::Bot => &mut self.bot_mark,
            PageMark::SplitFirst => &mut self.split_first_mark,
            PageMark::SplitBot => &mut self.split_bot_mark,
        } = Some(value);
    }

    pub(crate) fn clear_mark(&mut self, mark: PageMark) {
        if self.identity_enabled
            && let Some(old) = self.mark_value(mark)
        {
            self.semantic_roots.marks ^= mark_identity(0, mark, old);
        }
        *match mark {
            PageMark::Top => &mut self.top_mark,
            PageMark::First => &mut self.first_mark,
            PageMark::Bot => &mut self.bot_mark,
            PageMark::SplitFirst => &mut self.split_first_mark,
            PageMark::SplitBot => &mut self.split_bot_mark,
        } = None;
    }

    pub(crate) fn mark_class_value(&self, mark: PageMark, class: u16) -> Option<&NodeTokenKey> {
        if class == 0 {
            return self.mark_value(mark);
        }
        self.mark_class_position(class)
            .and_then(|position| self.mark_classes[position].1.get(mark))
    }

    pub(crate) fn set_mark_class(&mut self, mark: PageMark, class: u16, value: NodeTokenKey) {
        if class == 0 {
            self.set_mark(mark, value);
            return;
        }
        if self.identity_enabled {
            if let Some(old) = self.mark_class_value(mark, class) {
                self.semantic_roots.marks ^= mark_identity(class, mark, old);
            }
            self.semantic_roots.marks ^= mark_identity(class, mark, &value);
        }
        self.ensure_mark_class(class).set(mark, value);
    }

    pub(crate) fn clear_mark_class(&mut self, mark: PageMark, class: u16) {
        if class == 0 {
            self.clear_mark(mark);
            return;
        }
        let Some(position) = self.mark_class_position(class) else {
            return;
        };
        if self.identity_enabled
            && let Some(old) = self.mark_classes[position].1.get(mark)
        {
            self.semantic_roots.marks ^= mark_identity(class, mark, old);
        }
        self.mark_classes[position].1.clear(mark);
        if self.mark_classes[position].1.is_empty() {
            self.remove_mark_class(class, position);
        }
    }

    pub(crate) fn mark_class_ids(&self) -> impl Iterator<Item = u16> + '_ {
        self.mark_classes.iter().map(|(class, _)| *class)
    }

    fn mark_class_position(&self, class: u16) -> Option<usize> {
        self.mark_class_positions
            .get(usize::from(class))
            .copied()
            .flatten()
            .map(usize::from)
    }

    fn ensure_mark_class(&mut self, class: u16) -> &mut MarkClassState {
        let class_index = usize::from(class);
        if self.mark_class_positions.len() <= class_index {
            self.mark_class_positions.resize(class_index + 1, None);
        }
        if let Some(position) = self.mark_class_positions[class_index] {
            return &mut self.mark_classes[usize::from(position)].1;
        }
        let position = self
            .mark_classes
            .iter()
            .position(|(active, _)| *active > class)
            .unwrap_or(self.mark_classes.len());
        self.mark_classes
            .insert(position, (class, MarkClassState::default()));
        for active in self.mark_class_positions.iter_mut().flatten() {
            if usize::from(*active) >= position {
                *active = active
                    .checked_add(1)
                    .expect("active mark-class count fits u16");
            }
        }
        self.mark_class_positions[class_index] = Some(
            u16::try_from(position).expect("active mark-class count fits the e-TeX register space"),
        );
        &mut self.mark_classes[position].1
    }

    fn remove_mark_class(&mut self, class: u16, position: usize) {
        self.mark_classes.remove(position);
        self.mark_class_positions[usize::from(class)] = None;
        for active in self.mark_class_positions.iter_mut().flatten() {
            if usize::from(*active) > position {
                *active -= 1;
            }
        }
    }

    pub(crate) fn freeze_specs(
        &mut self,
        contents: PageContents,
        vsize: Scaled,
        max_depth: Scaled,
    ) {
        self.insertions.clear();
        self.insertion_positions.clear();
        self.semantic_roots.insertions = 0;
        self.contents = contents;
        self.page_goal = vsize;
        self.page_max_depth = max_depth;
        self.page_depth = Scaled::from_raw(0);
        self.page_total = Scaled::from_raw(0);
        self.page_stretch = Scaled::from_raw(0);
        self.page_fil_stretch = Scaled::from_raw(0);
        self.page_fill_stretch = Scaled::from_raw(0);
        self.page_filll_stretch = Scaled::from_raw(0);
        self.page_shrink = Scaled::from_raw(0);
        self.least_page_cost = AWFUL_BAD;
        self.best_page_break = None;
        self.best_size = Scaled::from_raw(0);
    }

    pub(crate) fn start_new_page(&mut self) {
        self.start_page_after_output();
        self.resume_after_output = false;
        self.page_goal = Scaled::from_raw(0);
        self.page_total = Scaled::from_raw(0);
        self.page_stretch = Scaled::from_raw(0);
        self.page_fil_stretch = Scaled::from_raw(0);
        self.page_fill_stretch = Scaled::from_raw(0);
        self.page_filll_stretch = Scaled::from_raw(0);
        self.page_shrink = Scaled::from_raw(0);
    }

    pub(crate) fn start_page_after_output(&mut self) {
        self.advance_progress();
        self.resume_after_output = true;
        let released = list_dynamic_words(self.current_page.cursor());
        self.current_page = PageListId::empty();
        self.insertions.clear();
        self.insertion_positions.clear();
        self.release_dynamic_word_totals(released);
        self.semantic_roots.insertions = 0;
        self.contents = PageContents::Empty;
        self.last_glue = None;
        self.last_penalty = 0;
        self.last_kern = Scaled::from_raw(0);
        self.last_node_type = -1;
        self.page_depth = Scaled::from_raw(0);
        self.page_max_depth = Scaled::from_raw(0);
        self.insert_penalties = 0;
        self.least_page_cost = AWFUL_BAD;
        self.best_page_break = None;
        self.best_size = Scaled::from_raw(0);
        self.fire_up = None;
    }

    pub(crate) const fn contents(&self) -> PageContents {
        self.contents
    }

    pub(crate) fn set_contents(&mut self, contents: PageContents) {
        self.contents = contents;
    }

    pub(crate) const fn page_max_depth(&self) -> Scaled {
        self.page_max_depth
    }

    pub(crate) const fn insert_penalties(&self) -> i32 {
        self.insert_penalties
    }

    pub(crate) const fn least_page_cost(&self) -> i32 {
        self.least_page_cost
    }

    pub(crate) fn record_best_break(&mut self, break_index: usize, best_size: Scaled, cost: i32) {
        self.best_page_break = Some(PageBreak::new(break_index));
        self.best_size = best_size;
        self.least_page_cost = cost;
        for insertion in &mut self.insertions {
            if self.identity_enabled {
                self.semantic_roots.insertions ^= insertion_identity(*insertion);
            }
            insertion.best_ins_index = insertion.last_ins_index;
            if self.identity_enabled {
                self.semantic_roots.insertions ^= insertion_identity(*insertion);
            }
        }
    }

    pub(crate) fn record_fire_up(&mut self, trigger_index: usize) {
        self.advance_progress();
        let best_break = self
            .best_page_break
            .unwrap_or_else(|| PageBreak::new(trigger_index));
        self.fire_up = Some(PageFireUp::new(
            best_break,
            self.best_size,
            PageBreak::new(trigger_index),
        ));
    }

    pub(crate) const fn fire_up(&self) -> Option<PageFireUp> {
        self.fire_up
    }

    pub(crate) fn push_contribution(&mut self, node: Node) {
        self.allocate_dynamic_node(&node);
        let suffix = PageListId::from_vec(vec![node], self.identity_enabled);
        let prev = core::mem::take(&mut self.contribution);
        self.contribution = PageListId::append(prev, suffix, self.identity_enabled);
    }

    pub(crate) fn remove_contribution_range(
        &mut self,
        range: std::ops::RangeInclusive<usize>,
    ) -> PageNodeCarrier {
        let start = *range.start();
        let end = range.end().saturating_add(1);
        assert!(start <= end && end <= self.contribution.len());
        let removed = self
            .contribution
            .slice(start..end, self.identity_enabled)
            .expect("removed contribution range is in bounds");
        let prefix = self
            .contribution
            .slice(0..start, self.identity_enabled)
            .expect("contribution prefix is in bounds");
        let suffix = self
            .contribution
            .slice(end..self.contribution.len(), self.identity_enabled)
            .expect("contribution suffix is in bounds");
        let words = list_dynamic_words(removed.cursor());
        self.release_dynamic_word_totals(words);
        self.contribution = PageListId::compose(&[prefix, suffix], self.identity_enabled);
        PageNodeCarrier { list: removed }
    }

    pub(crate) fn prepend_contribution(&mut self, node: Node) {
        self.allocate_dynamic_node(&node);
        let prefix = PageListId::from_vec(vec![node], self.identity_enabled);
        let prev = core::mem::take(&mut self.contribution);
        self.contribution = PageListId::compose(&[prefix, prev], self.identity_enabled);
    }

    pub(crate) fn contribution(&self) -> PageContributionView<'_> {
        PageContributionView {
            nodes: self.contribution.cursor(),
        }
    }

    pub(crate) fn contribution_front(&self) -> Option<crate::NodeView<'_>> {
        self.contribution().front()
    }

    pub(crate) fn contribution_second(&self) -> Option<crate::NodeView<'_>> {
        self.contribution().get(1)
    }

    pub(crate) fn pop_contribution_front(&mut self) -> Option<PageNodeCarrier> {
        if self.contribution.is_empty() {
            return None;
        }
        let node = self.contribution.cursor().get(0)?;
        let words = (
            node.tex_memory_words(false).1,
            node.tex_memory_words(true).1,
        );
        self.advance_progress();
        let removed = self.contribution.slice(0..1, self.identity_enabled).ok()?;
        self.contribution = self
            .contribution
            .slice(1..self.contribution.len(), self.identity_enabled)
            .ok()?;
        self.release_dynamic_word_totals(words);
        Some(PageNodeCarrier { list: removed })
    }

    pub(crate) fn prepend_contributions(&mut self, nodes: PageListId) {
        if nodes.is_empty() {
            return;
        }
        let words = list_dynamic_words(nodes.cursor());
        self.allocate_dynamic_word_totals(words);
        let prev = core::mem::take(&mut self.contribution);
        self.contribution = PageListId::compose(&[nodes, prev], self.identity_enabled);
    }

    pub(crate) fn append_contributions(&mut self, nodes: PageListId) {
        if nodes.is_empty() {
            return;
        }
        let words = list_dynamic_words(nodes.cursor());
        self.allocate_dynamic_word_totals(words);
        let prev = core::mem::take(&mut self.contribution);
        self.contribution = PageListId::append(prev, nodes, self.identity_enabled);
    }

    pub(crate) fn current_page(&self) -> PageCurrentIter<'_> {
        self.current_page.cursor().iter()
    }

    pub(crate) fn push_page_discard(&mut self, node: Node) {
        self.allocate_dynamic_node(&node);
        let suffix = PageListId::from_vec(vec![node], self.identity_enabled);
        let prev = core::mem::take(&mut self.page_discards);
        self.page_discards = PageListId::append(prev, suffix, self.identity_enabled);
    }

    pub(crate) fn push_page_discard_carrier(&mut self, carrier: PageNodeCarrier) {
        let words = list_dynamic_words(carrier.list.cursor());
        self.allocate_dynamic_word_totals(words);
        let prev = core::mem::take(&mut self.page_discards);
        self.page_discards = PageListId::append(prev, carrier.list, self.identity_enabled);
    }

    pub(crate) fn take_page_discards(&mut self) -> PageListId {
        let nodes = core::mem::take(&mut self.page_discards);
        let words = list_dynamic_words(nodes.cursor());
        self.release_dynamic_word_totals(words);
        nodes
    }

    pub(crate) fn clear_page_discards(&mut self) {
        let nodes = core::mem::take(&mut self.page_discards);
        let words = list_dynamic_words(nodes.cursor());
        self.release_dynamic_word_totals(words);
    }

    pub(crate) fn set_split_discards(&mut self, nodes: PageListId) {
        let old = core::mem::take(&mut self.split_discards);
        self.release_dynamic_word_totals(list_dynamic_words(old.cursor()));
        self.allocate_dynamic_word_totals(list_dynamic_words(nodes.cursor()));
        self.split_discards = if self.identity_enabled {
            nodes.with_semantic_identity()
        } else {
            nodes
        };
    }

    pub(crate) fn take_split_discards(&mut self) -> PageListId {
        let nodes = core::mem::take(&mut self.split_discards);
        self.release_dynamic_word_totals(list_dynamic_words(nodes.cursor()));
        nodes
    }

    pub(crate) fn clear_split_discards(&mut self) {
        let nodes = core::mem::take(&mut self.split_discards);
        self.release_dynamic_word_totals(list_dynamic_words(nodes.cursor()));
    }

    pub(crate) fn current_page_tail(&self) -> Option<crate::node_view::NodeView<'_>> {
        self.current_page.cursor().last()
    }

    pub(crate) fn current_page_len(&self) -> usize {
        self.current_page.len()
    }

    pub(crate) fn push_current_page(&mut self, node: Node) {
        self.allocate_dynamic_node(&node);
        let suffix = PageListId::from_vec(vec![node], self.identity_enabled);
        let prev = core::mem::take(&mut self.current_page);
        self.current_page = PageListId::append(prev, suffix, self.identity_enabled);
    }

    pub(crate) fn push_current_page_carrier(&mut self, carrier: PageNodeCarrier) {
        self.allocate_dynamic_word_totals(list_dynamic_words(carrier.list.cursor()));
        let prev = core::mem::take(&mut self.current_page);
        self.current_page = PageListId::append(prev, carrier.list, self.identity_enabled);
    }

    pub(crate) fn push_current_page_list(&mut self, list: PageListId) {
        if list.is_empty() {
            return;
        }
        self.allocate_dynamic_word_totals(list_dynamic_words(list.cursor()));
        let prev = core::mem::take(&mut self.current_page);
        self.current_page = PageListId::append(prev, list, self.identity_enabled);
    }

    pub(crate) fn push_current_page_replacement(
        &mut self,
        carrier: PageNodeCarrier,
        replacement: Node,
    ) {
        self.discard_carrier(carrier);
        self.push_current_page(replacement);
    }

    pub(crate) fn discard_carrier(&mut self, _carrier: PageNodeCarrier) {}

    pub(crate) fn page_insertions(&self) -> PageInsertionView<'_> {
        PageInsertionView {
            insertions: &self.insertions,
        }
    }

    pub(crate) fn page_insertion(&self, class: u16) -> Option<PageInsertion> {
        self.insertion_positions
            .get(usize::from(class))
            .copied()
            .flatten()
            .map(|index| self.insertions[usize::from(index)])
    }

    pub(crate) fn upsert_page_insertion(&mut self, insertion: PageInsertion) {
        let class = insertion.class();
        if self.identity_enabled {
            if let Some(old) = self.page_insertion(class) {
                self.semantic_roots.insertions ^= insertion_identity(old);
            }
            self.semantic_roots.insertions ^= insertion_identity(insertion);
        }
        let class_index = usize::from(class);
        if self.insertion_positions.len() <= class_index {
            self.insertion_positions.resize(class_index + 1, None);
        }
        if let Some(index) = self.insertion_positions[class_index] {
            self.insertions[usize::from(index)] = insertion;
            return;
        }
        let index = self
            .insertions
            .iter()
            .position(|active| active.class() > class)
            .unwrap_or(self.insertions.len());
        self.insertions.insert(index, insertion);
        for position in self.insertion_positions.iter_mut().flatten() {
            if usize::from(*position) >= index {
                *position = position
                    .checked_add(1)
                    .expect("active insertion-class count fits u16");
            }
        }
        self.insertion_positions[class_index] = Some(
            u16::try_from(index).expect("active insertion-class count fits the TeX register space"),
        );
    }

    pub(crate) fn take_current_page_prefix(
        &mut self,
        split_index: usize,
    ) -> (PageListId, PageListId) {
        let split_index = split_index.min(self.current_page.len());
        let prefix = self
            .current_page
            .slice(0..split_index, self.identity_enabled)
            .expect("current-page prefix is in bounds");
        let suffix = self
            .current_page
            .slice(split_index..self.current_page.len(), self.identity_enabled)
            .expect("current-page suffix is in bounds");
        let words = list_dynamic_words(self.current_page.cursor());
        self.current_page = PageListId::empty();
        self.release_dynamic_word_totals(words);
        (prefix, suffix)
    }

    fn allocate_dynamic_node(&mut self, node: &Node) {
        self.allocate_dynamic_word_totals((
            node.tex_memory_words(false).1,
            node.tex_memory_words(true).1,
        ));
    }

    fn allocate_dynamic_word_totals(&mut self, words: (usize, usize)) {
        self.tex82_dynamic_words = self
            .tex82_dynamic_words
            .checked_add(words.0)
            .expect("page dynamic-memory accounting overflow");
        self.etex_dynamic_words = self
            .etex_dynamic_words
            .checked_add(words.1)
            .expect("page dynamic-memory accounting overflow");
    }

    fn release_dynamic_word_totals(&mut self, words: (usize, usize)) {
        self.tex82_dynamic_words = self
            .tex82_dynamic_words
            .checked_sub(words.0)
            .expect("released more page dynamic memory than was live");
        self.etex_dynamic_words = self
            .etex_dynamic_words
            .checked_sub(words.1)
            .expect("released more page dynamic memory than was live");
    }

    pub(crate) fn update_last_from_node(&mut self, node: &Node) {
        self.last_glue = None;
        self.last_penalty = 0;
        self.last_kern = Scaled::from_raw(0);
        self.last_node_type = node.etex_type();
        match node {
            Node::Glue { spec, origin, .. } => self.last_glue = Some((*spec, *origin)),
            Node::Penalty(value) => self.last_penalty = *value,
            Node::Kern { amount, .. } => self.last_kern = *amount,
            _ => {}
        }
    }

    pub(crate) fn last_skip_ref(&self) -> Option<(GlueSpec, GlueSpecOrigin)> {
        self.last_glue
    }

    pub(crate) const fn last_penalty(&self) -> i32 {
        self.last_penalty
    }

    pub(crate) const fn last_kern(&self) -> Scaled {
        self.last_kern
    }

    pub(crate) const fn last_node_type(&self) -> i32 {
        self.last_node_type
    }

    #[must_use]
    pub(crate) const fn has_last_glue(&self) -> bool {
        self.last_glue.is_some()
    }
}

fn page_identity_hasher(domain: &[u8]) -> ahash::AHasher {
    let state = RandomState::with_seeds(
        0x756d_6265_725f_7061,
        0x6765_5f69_6465_6e74,
        0x6974_795f_7631_5f66,
        0x6978_6564_5f73_6565,
    );
    let mut hasher = state.build_hasher();
    hasher.write(domain);
    hasher
}

fn hash_page_glue(glue: GlueSpec, hasher: &mut impl Hasher) {
    glue.width.raw().hash(hasher);
    glue.stretch.raw().hash(hasher);
    (glue.stretch_order as u8).hash(hasher);
    glue.shrink.raw().hash(hasher);
    (glue.shrink_order as u8).hash(hasher);
}

fn insertion_identity(insertion: PageInsertion) -> u64 {
    let mut hasher = page_identity_hasher(b"umber-page-insertion-v1");
    insertion.class.hash(&mut hasher);
    match insertion.status {
        PageInsertionStatus::Inserting => 0_u8.hash(&mut hasher),
        PageInsertionStatus::SplitUp {
            broken_ins_index,
            broken_at,
        } => {
            1_u8.hash(&mut hasher);
            (broken_ins_index as u64).hash(&mut hasher);
            broken_at.map(|value| value as u64).hash(&mut hasher);
        }
    }
    insertion.height.raw().hash(&mut hasher);
    insertion
        .last_ins_index
        .map(|value| value as u64)
        .hash(&mut hasher);
    insertion
        .best_ins_index
        .map(|value| value as u64)
        .hash(&mut hasher);
    hasher.finish()
}

fn mark_identity(class: u16, mark: PageMark, value: &NodeTokenKey) -> u64 {
    let mut hasher = page_identity_hasher(b"umber-page-mark-v1");
    class.hash(&mut hasher);
    mark.index().hash(&mut hasher);
    value.hash(&mut hasher);
    hasher.finish()
}

fn list_dynamic_words(nodes: NodeCursor<'_>) -> (usize, usize) {
    let mut words = (0_usize, 0_usize);
    nodes.for_each_direct(|node| {
        words.0 = words.0.saturating_add(node.tex_memory_words(false).1);
        words.1 = words.1.saturating_add(node.tex_memory_words(true).1);
    });
    words
}

fn list_identity(list: &PageListId) -> SemanticSequenceIdentity {
    SemanticSequenceIdentity::from_raw(list.semantic_identity().unwrap_or(0), list.len())
}
