//! Session epoch plus one admitted revision-generation state owner.

use crate::definition_arena::{DefinitionAllocationError, DefinitionRef};
#[cfg(test)]
use crate::durable_arena::ProvenanceId;
use crate::durable_arena::{DurableAllocationError, GlueId, TokenListId};
use crate::env::{
    AssignmentScope, DenseState, DenseStateCheckpoint, DurableBoxCheckpoint, DurableBoxState,
    DurableFormState, DynamicMemoryRoot, StateError,
};
use crate::font::{FontStore, FontStoreMark};
use crate::generation::{Generation, GenerationCursor, GenerationOwner};
use crate::glue::GlueSpec;
use crate::hyphenation::{HyphenationCheckpoint, HyphenationTable};
use crate::interner::{
    Interner, InternerAccessError, InternerBudget, InternerError, InternerRetirement,
    InternerUsage, Symbol, SymbolId,
};
use crate::journal::JournalCursor;
use crate::meaning::{Meaning, MeaningWord};
use crate::node::Node;
use crate::page::{PageBuilderState, PageCheckpoint};
use crate::page_node_arena::{PageListError, PageListId};
use crate::pdf::PdfState;
use crate::print::ErrorContextWidths;
#[cfg(test)]
use crate::provenance::OriginRecord;
use crate::session_epoch::{InternerLease, SessionEpochError, SessionInternerEpoch};
use crate::shipout_scratch::{ShipoutScratchArena, ShipoutScratchMark};
use crate::source_map::{SourceMap, SourceMapMark};
use crate::token::TokenWord;
use crate::world::World;
use std::cell::{Ref, RefMut};
use std::rc::Rc;

enum CheckpointValidation {
    Restore,
    ReplayRestore,
    Release,
}

/// Canonical projection builder for executor-owned roots at memo/checkpoint
/// boundaries. Runtime coordinates are resolved and masked before hashing.
pub struct EngineBoundaryHasher<'a> {
    universe: &'a Universe,
    hasher: crate::state_hash::StateHasher,
}

impl EngineBoundaryHasher<'_> {
    pub fn tag(&mut self, value: u8) {
        self.hasher.tag(value);
    }
    pub fn bool(&mut self, value: bool) {
        self.hasher.bool(value);
    }
    pub fn u8(&mut self, value: u8) {
        self.hasher.u8(value);
    }
    pub fn u16(&mut self, value: u16) {
        self.hasher.u16(value);
    }
    pub fn u32(&mut self, value: u32) {
        self.hasher.u32(value);
    }
    pub fn u64(&mut self, value: u64) {
        self.hasher.u64(value);
    }
    pub fn i32(&mut self, value: i32) {
        self.hasher.i32(value);
    }
    pub fn usize(&mut self, value: usize) {
        self.hasher.usize(value);
    }
    pub fn str(&mut self, value: &str) {
        self.hasher.str(value);
    }

    pub fn token_list(&mut self, id: TokenListId) {
        let generation = self.universe.generation();
        let words = generation.token_lists().get(id);
        self.hasher.usize(words.len());
        for word in words {
            self.hasher.u32(word.raw());
        }
    }

    pub fn node_token_key(&mut self, key: crate::node::NodeTokenKey) {
        let generation = self.universe.generation();
        let words = generation
            .token_lists()
            .node_words(key)
            .expect("node token key belongs to the live boundary generation");
        self.hasher.usize(words.len());
        for word in words {
            self.hasher.u32(word.raw());
        }
    }

    pub fn glue(&mut self, id: GlueId) {
        self.glue_value(self.universe.glue_value(id));
    }

    fn glue_value(&mut self, value: GlueSpec) {
        self.hasher.i32(value.width.raw());
        self.hasher.i32(value.stretch.raw());
        self.hasher.u8(value.stretch_order as u8);
        self.hasher.i32(value.shrink.raw());
        self.hasher.u8(value.shrink_order as u8);
    }

    pub fn font(&mut self, id: crate::ids::FontId) {
        let recipe = self.universe.fonts.artifact_recipe(id);
        self.hasher.str(&format!("{recipe:?}"));
        self.universe
            .state
            .hash_font_runtime(id, self.universe.fonts.get(id), &mut self.hasher)
            .expect("live font has runtime state");
    }

    pub fn nodes(&mut self, nodes: &[Node]) {
        self.nodes_iter(nodes.iter().map(crate::NodeView::from));
    }

    pub fn nodes_iter<'a>(&mut self, nodes: impl ExactSizeIterator<Item = crate::NodeView<'a>>) {
        self.hasher.usize(nodes.len());
        for node in nodes {
            self.node(node);
        }
    }

    pub fn page_node_list(&mut self, _universe: &Universe, list: &PageListId) {
        self.nodes_iter(list.cursor().iter());
    }

    fn node(&mut self, node: crate::NodeView<'_>) {
        node.visit_semantic_node_lists(|child| {
            self.hasher.tag(0xf0);
            self.nodes_iter(child.cursor().iter());
        });
        let mut value = node.to_owned();
        value.visit_node_lists_mut(|child| *child = PageListId::empty());
        match &mut value {
            Node::Char { font, .. } => {
                self.font(*font);
                *font = crate::font::NULL_FONT;
            }
            Node::Lig { font, .. } => {
                self.font(*font);
                *font = crate::font::NULL_FONT;
            }
            Node::MarginKern { font, .. } => {
                self.font(*font);
                *font = crate::font::NULL_FONT;
            }
            _ => {}
        }
        value.erase_diagnostic_sidecars();
        let generation = self.universe.generation();
        let value = value
            .resolve_token_payloads(|key| generation.token_lists().node_words(key))
            .expect("node token key belongs to the live boundary generation");
        self.hasher.str(&format!("{value:?}"));
    }
}

/// Aggregate rollback roots retained while one shipout is speculative.
struct ShipoutRollback {
    state: Box<crate::env::DenseState>,
    durable_boxes: DurableBoxState,
    page: PageCheckpoint,
    pdf: crate::pdf::PdfStateSnapshot,
    world: crate::world::WorldSnapshot,
    prepared_mag: Option<i32>,
    engine_usage: crate::command_context::EngineUsageCheckpoint,
}

#[derive(Default)]
pub(super) struct PrimitiveRegistry {
    pub(super) names: Vec<String>,
    pub(super) meanings: Vec<MeaningWord>,
}

/// Coarse generation owner plus every runtime root needed by an aggregate
/// executor checkpoint.
///
/// The value is opaque outside `tex-state`: consumers can retain and clone it
/// but cannot extract arena marks or individual store owners.
pub struct RuntimeCheckpoint {
    state: StateCheckpoint,
    generation: GenerationCursor,
    page: PageCheckpoint,
    pdf: crate::pdf::PdfStateSnapshot,
    world: crate::world::WorldSnapshot,
    fonts: FontStoreMark,
    sources: SourceMapMark,
    hyphenation: HyphenationCheckpoint,
    interaction_mode: InteractionMode,
    prepared_mag: Option<i32>,
    engine_usage: crate::command_context::EngineUsageCheckpoint,
    identity_roots: RuntimeCheckpointIdentityRoots,
    retention: RuntimeCheckpointRetention,
}

/// Consumed proof that the destination still owns every runtime coordinate
/// needed by replay. The opaque addresses keep the proof tied to the exact
/// Universe and checkpoint without copying engine roots.
pub struct PreparedRuntimeCheckpointReplay {
    universe: usize,
    checkpoint: usize,
}

/// Owner-published semantic roots for the state-layer checkpoint families.
///
/// Every field is optional independently so aggregate composition can fail
/// closed while an ownership branch is being integrated. The aggregate layer
/// cannot construct this value from cursors, owner ids, or payload scans.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RuntimeCheckpointIdentityRoots {
    page: Option<u64>,
    world: Option<u64>,
    hyphenation: Option<u64>,
    pdf: Option<u64>,
    source: Option<u64>,
    font: Option<u64>,
    core: Option<u64>,
}

impl RuntimeCheckpointIdentityRoots {
    #[must_use]
    pub const fn page(self) -> Option<u64> {
        self.page
    }
    #[must_use]
    pub const fn world(self) -> Option<u64> {
        self.world
    }
    #[must_use]
    pub const fn hyphenation(self) -> Option<u64> {
        self.hyphenation
    }
    #[must_use]
    pub const fn pdf(self) -> Option<u64> {
        self.pdf
    }
    #[must_use]
    pub const fn source(self) -> Option<u64> {
        self.source
    }
    #[must_use]
    pub const fn font(self) -> Option<u64> {
        self.font
    }
    #[must_use]
    pub const fn core(self) -> Option<u64> {
        self.core
    }
}

/// Allocation-independent logical retained-byte charge for the runtime-owned
/// component families captured by one aggregate checkpoint.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RuntimeCheckpointRetention {
    core_owner: crate::CheckpointOwnerId,
    page_owner: crate::CheckpointOwnerId,
    world_owner: crate::CheckpointOwnerId,
    hyphenation_owner: crate::CheckpointOwnerId,
    pdf_owner: crate::CheckpointOwnerId,
    source_font_owner: crate::CheckpointOwnerId,
    core: usize,
    page: usize,
    world: usize,
    hyphenation: usize,
    pdf: usize,
    source_font: usize,
}

/// Whole-root font work performed by ordinary runtime checkpoint operations.
///
impl RuntimeCheckpointRetention {
    #[must_use]
    pub const fn core_owner(self) -> crate::CheckpointOwnerId {
        self.core_owner
    }
    #[must_use]
    pub const fn page_owner(self) -> crate::CheckpointOwnerId {
        self.page_owner
    }
    #[must_use]
    pub const fn world_owner(self) -> crate::CheckpointOwnerId {
        self.world_owner
    }
    #[must_use]
    pub const fn hyphenation_owner(self) -> crate::CheckpointOwnerId {
        self.hyphenation_owner
    }
    #[must_use]
    pub const fn pdf_owner(self) -> crate::CheckpointOwnerId {
        self.pdf_owner
    }
    #[must_use]
    pub const fn source_font_owner(self) -> crate::CheckpointOwnerId {
        self.source_font_owner
    }

    #[must_use]
    pub const fn core_bytes(self) -> usize {
        self.core
    }

    #[must_use]
    pub const fn page_bytes(self) -> usize {
        self.page
    }

    #[must_use]
    pub const fn world_bytes(self) -> usize {
        self.world
    }

    #[must_use]
    pub const fn hyphenation_bytes(self) -> usize {
        self.hyphenation
    }

    #[must_use]
    pub const fn pdf_bytes(self) -> usize {
        self.pdf
    }

    #[must_use]
    pub const fn source_font_bytes(self) -> usize {
        self.source_font
    }
}

impl Clone for RuntimeCheckpoint {
    fn clone(&self) -> Self {
        Self {
            state: self.state.clone(),
            generation: self.generation,
            page: self.page.clone(),
            pdf: self.pdf.clone(),
            world: self.world.clone(),
            fonts: self.fonts,
            sources: self.sources,
            hyphenation: self.hyphenation.clone(),
            interaction_mode: self.interaction_mode,
            prepared_mag: self.prepared_mag,
            engine_usage: self.engine_usage.clone(),
            identity_roots: self.identity_roots,
            retention: self.retention,
        }
    }
}

impl RuntimeCheckpoint {
    #[must_use]
    pub const fn retention(&self) -> RuntimeCheckpointRetention {
        self.retention
    }

    #[must_use]
    pub const fn reachable_state_identity_roots(&self) -> RuntimeCheckpointIdentityRoots {
        self.identity_roots
    }
}

impl std::fmt::Debug for RuntimeCheckpoint {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("RuntimeCheckpoint(..)")
    }
}

/// Exclusive aggregate transaction for one staged shipout.
pub struct ShipoutTransaction<'a> {
    universe: &'a mut Universe,
    rollback: Option<ShipoutRollback>,
    scratch: Option<ShipoutScratchMark>,
    empty_tokens: TokenListId,
}

impl std::ops::Deref for ShipoutTransaction<'_> {
    type Target = Universe;

    fn deref(&self) -> &Self::Target {
        self.universe
    }
}

impl std::ops::DerefMut for ShipoutTransaction<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.universe
    }
}

impl Drop for ShipoutTransaction<'_> {
    fn drop(&mut self) {
        if let Some(rollback) = self.rollback.take() {
            self.universe
                .page
                .restore_checkpoint(&rollback.page)
                .expect("shipout page snapshot remains valid");
            let form_count = rollback.pdf.form_count();
            self.universe.pdf.rollback(rollback.pdf);
            self.universe.durable_forms.truncate(form_count);
            self.universe.world.rollback(&rollback.world);
            self.universe.prepared_mag = rollback.prepared_mag;
            self.universe
                .engine_usage
                .restore_checkpoint(&rollback.engine_usage);
            self.universe.state = *rollback.state;
            self.universe.durable_boxes = rollback.durable_boxes;
        }
        self.universe.shipout_scratch.reset(
            self.scratch
                .take()
                .expect("shipout transaction owns one scratch suffix"),
        );
    }
}

#[cfg(test)]
#[path = "universe/tests.rs"]
mod tests;

/// Once-only scalar evidence from retiring one complete physical generation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetainedStateRetirement {
    pub definitions: usize,
    pub token_lists: usize,
    pub glue_values: usize,
    pub provenance_records: usize,
    pub journal_entries: usize,
    pub allocated_overflow_pages: usize,
}

/// Failure to construct, use, or retire the aggregate lifetime owners.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UniverseError {
    Interner(InternerError),
    InternerAccess(InternerAccessError),
    DefinitionAllocation(DefinitionAllocationError),
    DurableAllocation(DurableAllocationError),
    PageNodes(PageListError),
    State(StateError),
    Retired,
}

/// Current engine interaction mode.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum InteractionMode {
    Batch,
    Nonstop,
    Scroll,
    #[default]
    ErrorStop,
}

/// Destination-local coordinates produced by cold format admission.
///
/// Definition positions retain the wire row numbering so sparse environment
/// roots can relocate directly without materializing unreachable history.
pub(crate) struct FormatPromotionReceipt {
    pub definitions: Vec<Option<DefinitionRef>>,
    pub token_lists: Vec<TokenListId>,
    pub glue: Vec<GlueId>,
}

/// Failure to reserve or validate an atomic promotion batch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PromotionError {
    CapacityOverflow,
    AllocationFailed,
    InvalidDefinition,
    Retired,
    GenerationInUse,
}

impl From<DefinitionAllocationError> for PromotionError {
    fn from(error: DefinitionAllocationError) -> Self {
        match error {
            DefinitionAllocationError::CapacityOverflow => Self::CapacityOverflow,
            DefinitionAllocationError::AllocationFailed => Self::AllocationFailed,
            DefinitionAllocationError::InvalidDefinition => Self::InvalidDefinition,
        }
    }
}

impl From<crate::DefinitionBuildError> for PromotionError {
    fn from(error: crate::DefinitionBuildError) -> Self {
        match error {
            crate::DefinitionBuildError::AllocationFailed => Self::AllocationFailed,
            crate::DefinitionBuildError::CapacityOverflow => Self::CapacityOverflow,
            crate::DefinitionBuildError::InvalidPhase
            | crate::DefinitionBuildError::InvalidProgram(_) => Self::InvalidDefinition,
        }
    }
}

impl From<DurableAllocationError> for PromotionError {
    fn from(error: DurableAllocationError) -> Self {
        match error {
            DurableAllocationError::CapacityOverflow => Self::CapacityOverflow,
            DurableAllocationError::AllocationFailed => Self::AllocationFailed,
        }
    }
}

/// Coarse generation owner plus copy-on-write dense state and box checkpoints.
#[derive(Clone)]
pub struct StateCheckpoint {
    pub(crate) owner: GenerationOwner,
    pub(crate) dense: DenseStateCheckpoint,
    pub(crate) durable: DurableBoxCheckpoint,
}

impl std::fmt::Debug for StateCheckpoint {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("StateCheckpoint(..)")
    }
}

impl From<InternerError> for UniverseError {
    fn from(error: InternerError) -> Self {
        Self::Interner(error)
    }
}

impl From<InternerAccessError> for UniverseError {
    fn from(error: InternerAccessError) -> Self {
        Self::InternerAccess(error)
    }
}

impl From<StateError> for UniverseError {
    fn from(error: StateError) -> Self {
        Self::State(error)
    }
}

impl From<DefinitionAllocationError> for UniverseError {
    fn from(error: DefinitionAllocationError) -> Self {
        Self::DefinitionAllocation(error)
    }
}

impl From<DurableAllocationError> for UniverseError {
    fn from(error: DurableAllocationError) -> Self {
        Self::DurableAllocation(error)
    }
}

impl From<PageListError> for UniverseError {
    fn from(error: PageListError) -> Self {
        Self::PageNodes(error)
    }
}

/// Coarse owner of one session interning epoch and current generation.
pub struct Universe {
    pub(crate) interner: Option<InternerLease>,
    pub(crate) error_context_widths: ErrorContextWidths,
    pub(super) primitive_registry: Rc<PrimitiveRegistry>,
    pub(crate) fonts: FontStore,
    pub(crate) pdf: Box<PdfState>,
    pub(crate) sources: SourceMap,
    pub(crate) hyphenation: HyphenationTable,
    pub(crate) world: World,
    pub(crate) interaction_mode: InteractionMode,
    /// TeX82 §288's job-level `mag_set`; deliberately absent from formats.
    pub(crate) prepared_mag: Option<i32>,
    pub(crate) engine_usage: crate::command_context::EngineUsageRuntime,
    pub(crate) durable_boxes: DurableBoxState,
    pub(crate) durable_forms: DurableFormState,
    pub(crate) shipout_scratch: ShipoutScratchArena,
    pub(crate) page: PageBuilderState,
    pub(crate) generation: Option<GenerationOwner>,
    pub(crate) state: DenseState,
    pub(crate) provenance_demand: crate::ProvenanceDemand,
    pub(crate) provenance_budgets: crate::ProvenanceBudgets,
}

pub(crate) type CapturedFormatValues = (
    Vec<crate::format::schema::FormatDefinition>,
    Vec<(DefinitionRef, u32)>,
    Vec<Vec<u32>>,
    Vec<crate::format::schema::FormatGlue>,
);

impl Universe {
    #[inline(always)]
    pub(crate) fn interner(&self) -> &Interner {
        self.interner
            .as_ref()
            .expect("live Universe has an admitted session epoch")
    }

    #[inline(always)]
    pub(crate) fn generation(&self) -> Ref<'_, Generation> {
        self.generation
            .as_ref()
            .expect("live Universe has not been retired")
            .generation()
    }

    #[inline(always)]
    pub(crate) fn generation_mut(&self) -> RefMut<'_, Generation> {
        self.generation
            .as_ref()
            .expect("live Universe has not been retired")
            .generation_mut()
    }

    /// Direct immutable access to the pdfTeX state ledger.
    #[must_use]
    pub fn pdf(&self) -> &PdfState {
        &self.pdf
    }

    /// Direct mutable access to the pdfTeX state ledger.
    pub fn pdf_mut(&mut self) -> &mut PdfState {
        &mut self.pdf
    }

    /// Direct immutable access to the page builder state.
    #[must_use]
    pub const fn page(&self) -> &PageBuilderState {
        &self.page
    }

    /// Direct mutable access to the page builder state.
    pub const fn page_mut(&mut self) -> &mut PageBuilderState {
        &mut self.page
    }

    /// Direct immutable access to the loaded font store.
    #[must_use]
    pub const fn fonts(&self) -> &FontStore {
        &self.fonts
    }

    /// Direct mutable access to the loaded font store.
    pub const fn fonts_mut(&mut self) -> &mut FontStore {
        &mut self.fonts
    }

    /// Direct immutable access to the hyphenation pattern and exception table.
    #[must_use]
    pub const fn hyphenation(&self) -> &HyphenationTable {
        &self.hyphenation
    }

    /// Direct mutable access to the hyphenation pattern and exception table.
    pub const fn hyphenation_mut(&mut self) -> &mut HyphenationTable {
        &mut self.hyphenation
    }

    /// Direct immutable access to the source provenance map.
    #[must_use]
    pub const fn sources(&self) -> &SourceMap {
        &self.sources
    }

    /// Direct mutable access to the source provenance map.
    pub const fn sources_mut(&mut self) -> &mut SourceMap {
        &mut self.sources
    }

    pub(crate) fn capture_node_token_list(
        &self,
        key: crate::node::NodeTokenKey,
    ) -> Option<Vec<u32>> {
        self.generation()
            .token_lists()
            .node_words(key)
            .map(|words| words.iter().map(|word| word.raw()).collect())
    }

    pub(crate) fn capture_format_values(
        &self,
        extra_roots: impl IntoIterator<Item = DynamicMemoryRoot>,
    ) -> CapturedFormatValues {
        let generation = self.generation();
        let mut definitions = Vec::new();
        let mut definition_rows = Vec::new();
        let mut token_lists = vec![None; generation.token_lists().len()];
        let mut capture_root = |root| match root {
            DynamicMemoryRoot::Definition(definition) => {
                if definition_rows
                    .iter()
                    .any(|(candidate, _)| *candidate == definition)
                {
                    return;
                }
                let row = u32::try_from(definitions.len()).expect("format definitions fit u32");
                definitions.push(generation.definitions().get(definition).capture_format());
                definition_rows.push((definition, row));
            }
            DynamicMemoryRoot::TokenList(tokens) => {
                token_lists[tokens.format_index() as usize] = Some(tokens.capture_format());
            }
        };
        self.state.visit_dynamic_memory_roots(&mut capture_root);
        for root in extra_roots {
            capture_root(root);
        }
        (
            definitions,
            definition_rows,
            token_lists
                .into_iter()
                .map(|row| row.unwrap_or_default())
                .collect(),
            generation.glue().capture_format_rows(),
        )
    }

    fn core_retained_bytes(&self) -> usize {
        let (variable, dynamic) = self.generation().memory_accounting().words(false);
        std::mem::size_of::<DenseState>()
            .saturating_add(
                variable
                    .saturating_add(dynamic)
                    .saturating_mul(std::mem::size_of::<usize>()),
            )
            .saturating_add(self.state.journal_retained_bytes())
    }

    /// Compares only macro-definition-bearing eqtb meanings against one
    /// retained accepted checkpoint. All other reachable-state components are
    /// covered by the aggregate identity before this cold path is entered.
    #[doc(hidden)]
    pub fn definitions_match_accepted_checkpoint(&self, prior: &RuntimeCheckpoint) -> bool {
        let Some(owner) = self.generation.as_ref() else {
            return false;
        };
        if !owner.same_generation(&prior.state.owner) {
            return false;
        }
        let generation = owner.generation();
        self.state
            .definition_meanings_match_accepted_checkpoint(&prior.state.dense, |current, prior| {
                generation.definitions().contents_equal(current, prior)
            })
    }

    fn checkpoint_state_is_ready(&self, checkpoint: &RuntimeCheckpoint) -> bool {
        self.checkpoint_state_is_ready_with_durable(
            checkpoint,
            self.durable_boxes
                .validates_checkpoint(&checkpoint.state.durable),
            CheckpointValidation::Restore,
        )
    }

    fn checkpoint_state_is_ready_after_replay(&self, checkpoint: &RuntimeCheckpoint) -> bool {
        self.checkpoint_state_is_ready_with_durable(
            checkpoint,
            self.durable_boxes
                .validates_checkpoint(&checkpoint.state.durable),
            CheckpointValidation::ReplayRestore,
        )
    }

    fn checkpoint_state_is_ready_with_durable(
        &self,
        checkpoint: &RuntimeCheckpoint,
        durable_ready: bool,
        validation: CheckpointValidation,
    ) -> bool {
        let Some(owner) = self.generation.as_ref() else {
            return false;
        };
        owner.same_generation(&checkpoint.state.owner)
            && match validation {
                CheckpointValidation::Restore => {
                    self.state.validate_restore(&checkpoint.state.dense).is_ok()
                }
                CheckpointValidation::ReplayRestore => self
                    .state
                    .validate_restore_after_replay(&checkpoint.state.dense)
                    .is_ok(),
                CheckpointValidation::Release => self
                    .state
                    .validate_checkpoint_release(&checkpoint.state.dense),
            }
            && durable_ready
            && owner.generation().validates_cursor(checkpoint.generation)
            && self.page.validates_checkpoint(&checkpoint.page)
    }

    fn activate_checkpoint_state(
        &mut self,
        checkpoint: &RuntimeCheckpoint,
        after_direct_replay_discard: bool,
    ) -> Result<(), UniverseError> {
        let owner = self.generation.as_ref().ok_or(UniverseError::Retired)?;
        if after_direct_replay_discard {
            self.state.restore_after_replay(&checkpoint.state.dense)?;
        } else {
            self.state.restore(&checkpoint.state.dense)?;
        }
        owner.generation_mut().close_open_definition_groups();
        self.durable_boxes.restore(&checkpoint.state.durable);
        Ok(())
    }

    /// Creates a destination-local runtime from one retained checkpoint.
    /// Validation is complete before the returned fork becomes visible.
    #[doc(hidden)]
    pub fn fork_runtime_checkpoint(
        &mut self,
        checkpoint: &RuntimeCheckpoint,
    ) -> Result<Self, UniverseError> {
        if !self.checkpoint_eligible() {
            return Err(UniverseError::State(StateError::CheckpointIneligible));
        }
        if !self.world.snapshot_is_forkable(&checkpoint.world)
            || !self.pdf.snapshot_is_retained(&checkpoint.pdf)
            || !self.fonts.validates(checkpoint.fonts)
            || !self.sources.validates(checkpoint.sources)
            || !self.page.validates_checkpoint(&checkpoint.page)
            || !self.checkpoint_state_is_ready(checkpoint)
        {
            return Err(UniverseError::State(StateError::InvalidCursor));
        }

        let owner = self.generation.as_ref().ok_or(UniverseError::Retired)?;
        let state = self.state.fork_checkpoint(&checkpoint.state.dense)?;
        if !owner.generation().validates_cursor(checkpoint.generation) {
            return Err(UniverseError::State(StateError::InvalidCursor));
        }
        let durable_boxes = self
            .durable_boxes
            .fork_checkpoint(&checkpoint.state.durable);
        let mut durable_forms = self.durable_forms.clone();
        durable_forms.truncate(checkpoint.pdf.form_count());
        let page = self
            .page
            .fork_checkpoint(&checkpoint.page)
            .expect("prevalidated page checkpoint can fork");
        let world = self.world.fork_for_candidate(&checkpoint.world);
        let sources = self.sources.fork_at(checkpoint.sources);
        let fonts = self.fonts.fork_at(checkpoint.fonts);
        let hyphenation = self.hyphenation.fork_checkpoint(&checkpoint.hyphenation);
        let engine_usage =
            crate::command_context::EngineUsageRuntime::fork_checkpoint(&checkpoint.engine_usage);
        let pdf = PdfState::fork_checkpoint(&checkpoint.pdf);
        let fork = Self {
            interner: None,
            error_context_widths: self.error_context_widths,
            primitive_registry: Rc::clone(&self.primitive_registry),
            fonts,
            pdf,
            sources,
            hyphenation,
            world,
            interaction_mode: checkpoint.interaction_mode,
            prepared_mag: checkpoint.prepared_mag,
            engine_usage,
            durable_boxes,
            durable_forms,
            shipout_scratch: ShipoutScratchArena::default(),
            page,
            generation: Some(owner.clone()),
            state,
            provenance_demand: self.provenance_demand,
            provenance_budgets: self.provenance_budgets,
        };
        Ok(fork)
    }

    #[doc(hidden)]
    pub fn new_in_epoch(
        epoch: &SessionInternerEpoch,
        world: World,
    ) -> Result<Self, SessionEpochError> {
        let interner = epoch.lease()?;
        let meaning_capacity = usize::try_from(interner.physical_slot_capacity())
            .expect("interner Symbol capacity fits native usize");
        let state = DenseState::new_with_meaning_capacity(meaning_capacity)
            .map_err(|_| SessionEpochError::Retired)?;
        let mut universe = Self::new(interner, Generation::new(), state);
        *universe.world_mut() = world;
        drop(universe.release_session_epoch());
        Ok(universe)
    }

    #[doc(hidden)]
    pub fn from_format_in_epoch(
        epoch: &SessionInternerEpoch,
        world: World,
        image: crate::DetachedFormatImage,
        wants_page_node_semantic_identity: bool,
    ) -> Result<Self, crate::FormatError> {
        let interner = epoch.lease().map_err(|error| {
            crate::FormatError::InvalidState(format!("session epoch is not available: {error:?}"))
        })?;
        let mut universe = crate::format::materialize_retained_format(
            interner,
            Generation::new(),
            world,
            image,
            wants_page_node_semantic_identity,
        )?;
        drop(universe.release_session_epoch());
        Ok(universe)
    }

    #[doc(hidden)]
    pub fn with_session_epoch<R>(
        &mut self,
        epoch: &SessionInternerEpoch,
        operation: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let interner = epoch
            .lease()
            .expect("one retained generation is admitted at a time");
        self.admit_session_epoch(interner);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| operation(self)));
        drop(self.release_session_epoch());
        match result {
            Ok(output) => output,
            Err(payload) => std::panic::resume_unwind(payload),
        }
    }

    #[doc(hidden)]
    pub fn retire_in_epoch(
        &mut self,
        epoch: &SessionInternerEpoch,
    ) -> Result<RetainedStateRetirement, UniverseError> {
        let interner = epoch
            .lease()
            .expect("retirement exclusively admits its session epoch");
        self.admit_session_epoch(interner);
        let retired = match self.retire_generation() {
            Ok(retired) => Ok(retired),
            Err(UniverseError::State(StateError::GenerationInUse)) => {
                self.durable_boxes = DurableBoxState::new();
                self.durable_forms = DurableFormState::new();
                self.generation = None;
                Ok(RetainedStateRetirement {
                    definitions: 0,
                    token_lists: 0,
                    glue_values: 0,
                    provenance_records: 0,
                    journal_entries: 0,
                    allocated_overflow_pages: 0,
                })
            }
            Err(error) => Err(error),
        };
        drop(self.release_session_epoch());
        retired
    }

    pub(crate) fn interner_mut(&mut self) -> &mut Interner {
        self.interner
            .as_deref_mut()
            .expect("live Universe has an admitted session epoch")
    }

    pub(crate) fn release_session_epoch(&mut self) -> InternerLease {
        self.interner
            .take()
            .expect("retained generation releases one admitted session epoch")
    }

    pub(crate) fn admit_session_epoch(&mut self, interner: InternerLease) {
        assert!(
            self.interner.replace(interner).is_none(),
            "retained generation admits its session epoch exactly once"
        );
    }

    /// Atomically installs one canonical fresh profile layer in dense state.
    pub fn install_fresh_parameter_profile(
        &mut self,
        profile: crate::FreshParameterProfile,
        defaults: &[crate::FreshParameterDefault],
    ) -> Result<crate::FreshParameterInstallation, crate::FreshParameterInstallError> {
        if self.generation.is_none() {
            return Err(crate::FreshParameterInstallError::Retired);
        }
        let installation = self
            .state
            .install_fresh_parameter_profile(profile, defaults)?;
        if profile == crate::FreshParameterProfile::Etex26 {
            self.engine_usage.select_etex26_profile();
        }
        Ok(installation)
    }

    /// Refreshes tex.web §241's four volatile clock parameters from the
    /// current host world without changing any restored format-owned cell.
    pub fn refresh_job_clock_parameters(&mut self) -> Result<(), UniverseError> {
        if self.generation.is_none() {
            return Err(UniverseError::Retired);
        }
        let clock = self.world.job_clock();
        self.state.refresh_job_clock(clock);
        Ok(())
    }

    pub fn set_provenance_config(
        &mut self,
        demand: crate::ProvenanceDemand,
        budgets: crate::ProvenanceBudgets,
    ) {
        self.provenance_demand = demand;
        self.provenance_budgets = budgets;
    }

    #[must_use]
    pub fn with_provenance_demand(mut self, demand: crate::ProvenanceDemand) -> Self {
        self.provenance_demand = demand;
        self
    }

    #[must_use]
    pub const fn provenance_demand(&self) -> crate::ProvenanceDemand {
        self.provenance_demand
    }

    #[must_use]
    pub const fn provenance_budgets(&self) -> crate::ProvenanceBudgets {
        self.provenance_budgets
    }

    pub(crate) fn new(
        interner: InternerLease,
        generation: Generation,
        mut state: DenseState,
    ) -> Self {
        let fonts = FontStore::new();
        let null_font = fonts.get(crate::font::NULL_FONT);
        let prepared = state
            .prepare_font_runtime(null_font.parameters(), i32::from(b'-'), -1)
            .expect("null-font runtime row fits state storage");
        state
            .install_font_runtime(crate::font::NULL_FONT, prepared)
            .expect("null-font runtime row is first");
        if let Some(last) = interner.len().checked_sub(1) {
            let last = u32::try_from(last).expect("interner Symbol rows fit u32");
            state
                .admit_symbol(Symbol::from_packed_slot(last))
                .expect("session Symbol prefix fits the reserved meaning bank");
        }
        Self {
            interner: Some(interner),
            error_context_widths: ErrorContextWidths::default(),
            primitive_registry: Rc::new(PrimitiveRegistry::default()),
            fonts,
            pdf: Box::default(),
            sources: SourceMap::default(),
            hyphenation: HyphenationTable::new(),
            world: World::default(),
            interaction_mode: InteractionMode::default(),
            prepared_mag: None,
            engine_usage: crate::command_context::EngineUsageRuntime::default(),
            durable_boxes: DurableBoxState::new(),
            durable_forms: DurableFormState::new(),
            shipout_scratch: ShipoutScratchArena::default(),
            page: PageBuilderState::default(),
            generation: Some(GenerationOwner::new(generation)),
            state,
            provenance_demand: crate::ProvenanceDemand::default(),
            provenance_budgets: crate::ProvenanceBudgets::default(),
        }
    }

    /// Observes one TeX82 §259 lookup outside every group and rollback cursor,
    /// then admits the issued compact slot into the dense meaning bank.
    pub fn intern(&mut self, name: &str) -> Result<SymbolId, UniverseError> {
        if self.generation.is_none() {
            return Err(UniverseError::Retired);
        }
        let (symbol, created) = self.interner_mut().intern_hash_with_status(name)?;
        if created && name.chars().nth(1).is_some() {
            self.engine_usage.make_string(name);
        }
        self.state.admit_symbol(symbol.symbol())?;
        Ok(symbol)
    }

    #[must_use]
    pub fn qualify_symbol(&self, symbol: Symbol) -> Option<SymbolId> {
        self.interner().qualify_local(symbol)
    }

    /// Records one immutable primitive-table row without changing eqtb.
    pub fn register_primitive_meaning(&mut self, name: &str, meaning: Meaning) {
        self.register_primitive_word(name, MeaningWord::from_static(meaning));
    }

    /// Records a static or generation-local frozen primitive meaning.
    pub fn register_primitive_word(&mut self, name: &str, meaning: MeaningWord) {
        if let Some(font) = meaning.font() {
            assert!(
                self.fonts.contains(font),
                "frozen font meaning retains a live Universe font"
            );
        }
        if let Some(index) = self
            .primitive_registry
            .names
            .iter()
            .position(|candidate| candidate == name)
        {
            assert_eq!(self.primitive_registry.meanings[index], meaning);
            return;
        }
        let registry = Rc::get_mut(&mut self.primitive_registry)
            .expect("primitive registration completes before a checkpoint shares the registry");
        let index = registry.names.len();
        assert!(
            index < 60_000 - 2,
            "primitive registry exceeds frozen-token capacity"
        );
        registry.names.push(name.to_owned());
        registry.meanings.push(meaning);
    }

    /// Records and installs one static primitive meaning.
    pub fn install_primitive_meaning(&mut self, name: &str, meaning: Meaning) {
        self.register_primitive_meaning(name, meaning);
        let symbol = self
            .intern(name)
            .expect("primitive name exceeds interner budget");
        self.assign_meaning(
            symbol,
            MeaningWord::from_static(meaning),
            AssignmentScope::Global,
        )
        .expect("primitive meaning installation must target admitted state");
    }

    #[must_use]
    pub fn primitive_meaning(&self, name: &str) -> Option<Meaning> {
        self.primitive_registry
            .names
            .iter()
            .position(|candidate| candidate == name)
            .and_then(
                |index| match self.primitive_registry.meanings[index].resolve() {
                    crate::ResolvedMeaning::Static(meaning) => Some(meaning),
                    crate::ResolvedMeaning::Macro { .. } => None,
                },
            )
    }

    #[must_use]
    pub fn primitive_handle(&self, name: &str) -> Option<crate::PrimitiveHandle> {
        let index = self
            .primitive_registry
            .names
            .iter()
            .position(|candidate| candidate == name)?;
        self.primitive_registry.meanings[index].static_meaning()?;
        Some(crate::PrimitiveHandle::new(
            self.interner().epoch_identity(),
            u16::try_from(index).ok()?,
            u16::try_from(self.primitive_registry.meanings.len()).ok()?,
        ))
    }

    #[doc(hidden)]
    #[must_use]
    pub fn primitive_registry_len(&self) -> usize {
        self.primitive_registry.meanings.len()
    }

    #[must_use]
    pub const fn world(&self) -> &World {
        &self.world
    }

    pub const fn world_mut(&mut self) -> &mut World {
        &mut self.world
    }

    #[must_use]
    pub fn capture_terminal_input_position(&self) -> crate::TerminalInputPosition {
        self.world.terminal_input_position()
    }

    pub fn restore_terminal_input_position(
        &mut self,
        position: crate::TerminalInputPosition,
    ) -> Result<(), crate::WorldError> {
        self.world.restore_terminal_input_position(position)
    }

    #[must_use]
    pub const fn interaction_mode(&self) -> InteractionMode {
        self.interaction_mode
    }

    pub const fn set_interaction_mode(&mut self, mode: InteractionMode) {
        self.interaction_mode = mode;
    }

    pub fn begin_retained_session(&mut self) -> Result<(), crate::WorldError> {
        self.world.begin_retained_session()
    }

    #[doc(hidden)]
    pub fn reopen_empty_hyphenation_patterns_for_initex_job_start(&mut self) -> bool {
        self.hyphenation
            .reopen_empty_patterns_for_initex_job_start()
    }

    pub fn export_retained_effects(&mut self) -> Result<(), crate::WorldError> {
        self.world.export_retained_effects()
    }

    pub fn enable_pdf_output(&mut self) {
        self.pdf.enable();
    }

    #[must_use]
    pub fn fixed_pdf_output_parameters(&self) -> Option<crate::PdfOutputParameters> {
        self.pdf.output_parameters()
    }

    #[must_use]
    pub fn engine_boundary_hash(
        &self,
        domain: u64,
        build: impl FnOnce(&mut EngineBoundaryHasher<'_>),
    ) -> u64 {
        let mut projection = EngineBoundaryHasher {
            universe: self,
            hasher: crate::state_hash::StateHasher::new_exact(domain),
        };
        build(&mut projection);
        projection.hasher.finish()
    }

    fn current_pdf_output_parameters(&self) -> crate::PdfOutputParameters {
        use crate::env::banks::IntParam;
        crate::PdfOutputParameters {
            output: self.int_param(IntParam::PDF_OUTPUT),
            major_version: self.int_param(IntParam::PDF_MAJOR_VERSION),
            minor_version: self.int_param(IntParam::PDF_MINOR_VERSION),
            compress_level: self.int_param(IntParam::PDF_COMPRESS_LEVEL),
            object_compress_level: self.int_param(IntParam::PDF_OBJ_COMPRESS_LEVEL),
            decimal_digits: self.int_param(IntParam::PDF_DECIMAL_DIGITS),
            gamma: self.int_param(IntParam::PDF_GAMMA),
            image_gamma: self.int_param(IntParam::PDF_IMAGE_GAMMA),
            image_hicolor: self.int_param(IntParam::PDF_IMAGE_HICOLOR),
            image_apply_gamma: self.int_param(IntParam::PDF_IMAGE_APPLY_GAMMA),
            draft_mode: self.int_param(IntParam::PDF_DRAFT_MODE),
            inclusion_copy_fonts: self.int_param(IntParam::PDF_INCLUSION_COPY_FONTS),
            pk_resolution: self.int_param(IntParam::PDF_PK_RESOLUTION),
            unique_resource_names: self.int_param(IntParam::PDF_UNIQUE_RESNAME),
        }
        .normalized()
    }

    pub(crate) fn pdf_token_parameter(&self, tokens: TokenListId) -> crate::pdf::PdfTokenParameter {
        let generation = self.generation();
        let words = generation.token_lists().get(tokens.clone());
        let semantic_id = crate::state_hash::StateHashFragment::from_exact_builder(
            0x7064_665f_746f_6b70,
            |hasher| {
                hasher.usize(words.len());
                for word in words {
                    hasher.u32(word.raw());
                }
            },
        );
        crate::pdf::PdfTokenParameter {
            tokens,
            semantic_id,
        }
    }

    fn current_pdf_page_parameters(
        &self,
        empty_tokens: TokenListId,
    ) -> crate::pdf::PdfPageParameters {
        use crate::env::banks::{DimenParam, IntParam, TokParam};
        let token_parameter = |parameter| {
            self.pdf_token_parameter(
                self.token_parameter(parameter)
                    .expect("PDF token parameter is admitted")
                    .unwrap_or_else(|| empty_tokens.clone()),
            )
        };
        crate::pdf::PdfPageParameters {
            h_origin: self.dimen_param(DimenParam::PDF_H_ORIGIN),
            v_origin: self.dimen_param(DimenParam::PDF_V_ORIGIN),
            width: self.dimen_param(DimenParam::PDF_PAGE_WIDTH),
            height: self.dimen_param(DimenParam::PDF_PAGE_HEIGHT),
            link_margin: self.dimen_param(DimenParam::PDF_LINK_MARGIN),
            page_attr: token_parameter(TokParam::PDF_PAGE_ATTR),
            resources: token_parameter(TokParam::PDF_PAGE_RESOURCES),
            omit_procset: self.int_param(IntParam::PDF_OMIT_PROCSET),
            space_font_name: self.pdf.current_space_font_name_id(),
        }
    }

    pub const fn set_error_context_widths(&mut self, widths: ErrorContextWidths) {
        self.error_context_widths = widths;
    }

    pub fn mu_glue_register(&self, index: u16) -> Result<Option<GlueId>, UniverseError> {
        Ok(self.live_state()?.mu_glue_register(index)?)
    }

    pub fn glue_parameter(
        &self,
        parameter: crate::env::banks::GlueParam,
    ) -> Result<Option<GlueId>, UniverseError> {
        Ok(self.live_state()?.glue_parameter(parameter)?)
    }

    pub fn allocate_definition(
        &mut self,
        parameter_text: &[TokenWord],
        replacement_text: &[TokenWord],
    ) -> Result<DefinitionRef, UniverseError> {
        let id = self
            .generation
            .as_ref()
            .ok_or(UniverseError::Retired)?
            .generation_mut()
            .definitions_mut()
            .allocate(parameter_text, replacement_text)?;
        self.engine_usage.observe_transient_memory(
            0,
            parameter_text
                .len()
                .saturating_add(replacement_text.len())
                .saturating_add(2),
        );
        Ok(id)
    }

    pub(crate) fn glue_value(&self, id: GlueId) -> GlueSpec {
        self.generation().glue().get(id)
    }

    #[cfg(test)]
    pub(crate) fn provenance_record(&self, id: ProvenanceId) -> OriginRecord {
        self.generation().provenance().get(id)
    }

    #[cfg(test)]
    pub(crate) fn allocate_provenance(
        &mut self,
        value: OriginRecord,
    ) -> Result<ProvenanceId, UniverseError> {
        Ok(self
            .generation
            .as_ref()
            .ok_or(UniverseError::Retired)?
            .generation_mut()
            .provenance_mut()
            .allocate(value)?)
    }

    pub(crate) fn promote_format_values(
        &mut self,
        definitions: Vec<crate::format::schema::FormatDefinition>,
        live_definitions: Vec<bool>,
        token_lists: Vec<Vec<u32>>,
        glue_values: Vec<GlueSpec>,
    ) -> Result<FormatPromotionReceipt, PromotionError> {
        let mut generation = self
            .generation
            .as_ref()
            .ok_or(PromotionError::Retired)?
            .generation_mut();
        if definitions.len() != live_definitions.len() {
            return Err(PromotionError::CapacityOverflow);
        }
        let definition_rows = live_definitions.iter().filter(|&&live| live).count();
        let definition_words = definitions
            .iter()
            .zip(&live_definitions)
            .filter(|(_, live)| **live)
            .try_fold(0usize, |total, (definition, _)| {
                total
                    .checked_add(definition.parameter_text.len())
                    .and_then(|total| total.checked_add(definition.replacement_text.len()))
            })
            .ok_or(PromotionError::CapacityOverflow)?;
        generation
            .definitions_mut()
            .reserve_format_batch(definition_rows, definition_words)?;
        generation.glue_mut().reserve_batch(glue_values.len())?;

        let mut promoted_definitions = Vec::new();
        promoted_definitions
            .try_reserve_exact(definitions.len())
            .map_err(|_| PromotionError::AllocationFailed)?;
        promoted_definitions.resize(definitions.len(), None);
        let mut promoted_glue = Vec::new();
        promoted_glue
            .try_reserve_exact(glue_values.len())
            .map_err(|_| PromotionError::AllocationFailed)?;

        for (row, definition) in definitions.iter().enumerate() {
            if !live_definitions[row] {
                continue;
            }
            let id = generation
                .definitions_mut()
                .publish_format_row(definition)?;
            promoted_definitions[row] = Some(id);
        }
        let promoted_token_lists = generation
            .token_lists_mut()
            .install_format_rows(token_lists)?;
        for glue in glue_values {
            promoted_glue.push(
                generation
                    .glue_mut()
                    .allocate(glue)
                    .expect("the complete format glue batch was reserved"),
            );
        }

        Ok(FormatPromotionReceipt {
            definitions: promoted_definitions,
            token_lists: promoted_token_lists,
            glue: promoted_glue,
        })
    }

    pub fn publish_page_nodes_owned(&mut self, nodes: Vec<Node>) -> PageListId {
        self.publish_page_nodes(nodes)
    }

    #[cfg(test)]
    pub(crate) fn shipout_scratch_high_water(&self) -> (usize, Vec<usize>) {
        self.shipout_scratch.high_water()
    }

    pub fn assign_meaning(
        &mut self,
        symbol: SymbolId,
        value: MeaningWord,
        scope: AssignmentScope,
    ) -> Result<(), UniverseError> {
        self.interner().resolve_id(symbol)?;
        if value.font().is_some_and(|font| !self.fonts.contains(font)) {
            return Err(UniverseError::State(StateError::ForeignSession));
        }
        if self.generation.is_none() {
            return Err(UniverseError::Retired);
        }
        self.state.assign_meaning(symbol.symbol(), value, scope)?;
        Ok(())
    }

    pub fn assign_page_box_local(&mut self, index: u16, value: PageListId) {
        self.assign_page_box(index, Some(value), AssignmentScope::Local);
    }

    pub fn durable_child_node_list<'a>(
        &self,
        id: &'a PageListId,
    ) -> Result<crate::node_view::NodeCursor<'a>, UniverseError> {
        Ok(id.cursor())
    }

    pub fn journal_cursor(&mut self) -> Result<JournalCursor, UniverseError> {
        if !self.checkpoint_eligible() {
            return Err(UniverseError::State(StateError::CheckpointIneligible));
        }
        Ok(self.live_state()?.journal_cursor()?)
    }

    pub fn state_journal_bytes(&self) -> Result<usize, UniverseError> {
        Ok(self.live_state()?.journal_retained_bytes())
    }

    /// Retains one coarse generation beside bounded state cursors.
    pub fn state_checkpoint(&mut self) -> Result<StateCheckpoint, UniverseError> {
        if !self.checkpoint_eligible() {
            return Err(UniverseError::State(StateError::CheckpointIneligible));
        }
        let owner = self
            .generation
            .as_ref()
            .ok_or(UniverseError::Retired)?
            .clone();
        let dense = self.state.capture_checkpoint()?;
        Ok(StateCheckpoint {
            owner,
            dense,
            durable: self.durable_boxes.capture_checkpoint(),
        })
    }

    pub fn runtime_checkpoint(&mut self) -> Result<RuntimeCheckpoint, UniverseError> {
        self.runtime_checkpoint_with_page_roots(false)
    }

    #[doc(hidden)]
    pub fn enable_reachable_state_identity(&mut self) -> bool {
        let Some(owner) = self.generation.as_ref() else {
            return false;
        };
        let core = owner.generation_mut().enable_semantic_identity()
            && self.state.enable_reachable_state_identity();
        let boxes = self.durable_boxes.enable_semantic_identity();
        let world = self.world.enable_reachable_state_identity();
        let hyphenation = self.hyphenation.enable_reachable_state_identity();
        let sources = self.sources.enable_reachable_state_identity();
        let fonts = self.fonts.enable_reachable_state_identity();
        self.page.enable_reachable_state_identity();
        core && boxes && world && hyphenation && sources && fonts
    }

    #[doc(hidden)]
    pub fn runtime_checkpoint_with_page_roots(
        &mut self,
        external_page_roots: bool,
    ) -> Result<RuntimeCheckpoint, UniverseError> {
        self.runtime_checkpoint_with_page_roots_and_identity(external_page_roots, false)
    }

    #[doc(hidden)]
    pub fn runtime_checkpoint_with_page_roots_and_identity(
        &mut self,
        _external_page_roots: bool,
        wants_reachable_state_identity: bool,
    ) -> Result<RuntimeCheckpoint, UniverseError> {
        if !self.checkpoint_eligible() {
            return Err(UniverseError::State(StateError::CheckpointIneligible));
        }
        let page = self.page.capture_checkpoint();
        let live_state = self.state_checkpoint()?;
        let font_mark = self.fonts.watermark();
        let core_retained_bytes = self
            .core_retained_bytes()
            .saturating_add(
                self.primitive_registry
                    .names
                    .len()
                    .saturating_mul(std::mem::size_of::<String>()),
            )
            .saturating_add(
                self.primitive_registry
                    .meanings
                    .len()
                    .saturating_mul(std::mem::size_of::<MeaningWord>()),
            );
        let core_owner = live_state.owner.checkpoint_owner_id();
        let generation = self.generation().cursor();
        let source_mark = self.sources.watermark();
        let retention = RuntimeCheckpointRetention {
            core_owner,
            page_owner: self.page.owner_id(),
            world_owner: crate::CheckpointOwnerId::from_owner(&self.world),
            hyphenation_owner: crate::CheckpointOwnerId::from_owner(&self.hyphenation),
            pdf_owner: crate::CheckpointOwnerId::from_owner(&self.pdf),
            source_font_owner: crate::CheckpointOwnerId::from_owner(&self.sources),
            core: core_retained_bytes,
            page: self.page.retained_bytes(),
            world: self.world.checkpoint_retained_bytes(),
            hyphenation: self.hyphenation.checkpoint_retained_bytes(),
            pdf: self.pdf.checkpoint_retained_bytes(),
            source_font: source_mark
                .checkpoint_retained_bytes()
                .saturating_add(self.fonts.checkpoint_retained_bytes(font_mark)),
        };
        let pdf = self.pdf.snapshot();
        let core_identity = {
            let gen_ref = self.generation();
            self.state
                .reachable_state_identity_root(|definition| {
                    gen_ref.definitions().get(definition).semantic_identity()
                })
                .zip(self.durable_boxes.semantic_identity_root())
                .map(|(core, boxes)| {
                    crate::state_hash::semantic_scalar_root(0x636f_7265_5f61_6767, |hasher| {
                        hasher.u64(core);
                        hasher.u64(boxes);
                        hasher.u8(self.interaction_mode as u8);
                        match self.prepared_mag {
                            Some(mag) => {
                                hasher.bool(true);
                                hasher.i32(mag);
                            }
                            None => hasher.bool(false),
                        }
                    })
                })
        };
        let identity_roots = RuntimeCheckpointIdentityRoots {
            page: wants_reachable_state_identity
                .then(|| page.reachable_state_identity_root())
                .flatten(),
            pdf: wants_reachable_state_identity.then(|| pdf.reachable_state_identity_root()),
            world: wants_reachable_state_identity
                .then(|| self.world.reachable_state_identity_root())
                .flatten(),
            hyphenation: wants_reachable_state_identity
                .then(|| self.hyphenation.reachable_state_identity_root())
                .flatten(),
            source: wants_reachable_state_identity
                .then(|| self.sources.reachable_state_identity_root())
                .flatten(),
            font: wants_reachable_state_identity
                .then(|| self.fonts.reachable_state_identity_root())
                .flatten(),
            core: wants_reachable_state_identity
                .then_some(core_identity)
                .flatten(),
        };
        Ok(RuntimeCheckpoint {
            state: live_state,
            generation,
            page,
            pdf,
            world: self.world.snapshot(),
            fonts: font_mark,
            sources: source_mark,
            hyphenation: self.hyphenation.checkpoint(),
            interaction_mode: self.interaction_mode,
            prepared_mag: self.prepared_mag,
            engine_usage: self.engine_usage.checkpoint(),
            identity_roots,
            retention,
        })
    }

    #[doc(hidden)]
    pub fn validate_runtime_checkpoint_release(
        &self,
        released: &RuntimeCheckpoint,
        oldest_retained: Option<&RuntimeCheckpoint>,
    ) -> Result<(), UniverseError> {
        let retained = |checkpoint: &RuntimeCheckpoint| {
            let durable_ready = self
                .durable_boxes
                .validates_checkpoint(&checkpoint.state.durable);
            self.world.snapshot_is_retained(&checkpoint.world)
                && self.pdf.snapshot_is_retained(&checkpoint.pdf)
                && self.fonts.validates(checkpoint.fonts)
                && self.sources.validates(checkpoint.sources)
                && self.checkpoint_state_is_ready_with_durable(
                    checkpoint,
                    durable_ready,
                    CheckpointValidation::Release,
                )
        };
        if !retained(released) || oldest_retained.is_some_and(|checkpoint| !retained(checkpoint)) {
            return Err(UniverseError::State(StateError::InvalidCursor));
        }
        Ok(())
    }

    #[doc(hidden)]
    pub fn release_runtime_checkpoint(
        &mut self,
        released: &RuntimeCheckpoint,
        oldest_retained: Option<&RuntimeCheckpoint>,
    ) -> Result<(), UniverseError> {
        self.validate_runtime_checkpoint_release(released, oldest_retained)?;
        Ok(())
    }

    pub fn restore_runtime_checkpoint_with_roots(
        &mut self,
        checkpoint: &RuntimeCheckpoint,
        transfer_external_roots: impl FnOnce(),
    ) -> Result<(), UniverseError> {
        self.restore_runtime_checkpoint_with_roots_mode(
            checkpoint,
            transfer_external_roots,
            false,
            false,
        )
    }

    pub fn prepare_runtime_checkpoint_after_replay(
        &self,
        checkpoint: &RuntimeCheckpoint,
    ) -> Result<PreparedRuntimeCheckpointReplay, UniverseError> {
        if !self.runtime_checkpoint_roots_ready(checkpoint, false, true) {
            return Err(UniverseError::State(StateError::InvalidCursor));
        }
        Ok(PreparedRuntimeCheckpointReplay {
            universe: std::ptr::from_ref(self) as usize,
            checkpoint: std::ptr::from_ref(checkpoint) as usize,
        })
    }

    pub fn apply_prepared_runtime_checkpoint_after_replay(
        &mut self,
        checkpoint: &RuntimeCheckpoint,
        prepared: PreparedRuntimeCheckpointReplay,
        transfer_external_roots: impl FnOnce(),
    ) -> Result<(), UniverseError> {
        if prepared.universe != std::ptr::from_ref(self) as usize
            || prepared.checkpoint != std::ptr::from_ref(checkpoint) as usize
        {
            return Err(UniverseError::State(StateError::InvalidCursor));
        }
        self.restore_runtime_checkpoint_with_roots_mode(
            checkpoint,
            transfer_external_roots,
            false,
            true,
        )
    }

    fn restore_runtime_checkpoint_with_roots_mode(
        &mut self,
        checkpoint: &RuntimeCheckpoint,
        transfer_external_roots: impl FnOnce(),
        generation_fork: bool,
        after_direct_replay_discard: bool,
    ) -> Result<(), UniverseError> {
        if self.generation.is_none() {
            return Err(UniverseError::Retired);
        }
        if !after_direct_replay_discard && !self.checkpoint_eligible() {
            return Err(UniverseError::State(StateError::CheckpointIneligible));
        }
        let roots_ready = self.runtime_checkpoint_roots_ready(
            checkpoint,
            generation_fork,
            after_direct_replay_discard,
        );
        if !roots_ready {
            return Err(UniverseError::State(StateError::InvalidCursor));
        }
        self.activate_checkpoint_state(checkpoint, after_direct_replay_discard)?;
        self.page
            .restore_checkpoint(&checkpoint.page)
            .expect("runtime restore prevalidated the page checkpoint");
        if !generation_fork {
            let form_count = checkpoint.pdf.form_count();
            self.pdf.rollback(checkpoint.pdf.clone());
            self.durable_forms.truncate(form_count);
            self.world.rollback(&checkpoint.world);
            self.hyphenation.restore_checkpoint(&checkpoint.hyphenation);
        }
        self.interaction_mode = checkpoint.interaction_mode;
        self.prepared_mag = checkpoint.prepared_mag;
        self.engine_usage
            .restore_checkpoint(&checkpoint.engine_usage);
        transfer_external_roots();
        self.fonts.truncate_to(checkpoint.fonts);
        self.sources.truncate_to(checkpoint.sources);
        Ok(())
    }

    fn runtime_checkpoint_roots_ready(
        &self,
        checkpoint: &RuntimeCheckpoint,
        generation_fork: bool,
        after_direct_replay_discard: bool,
    ) -> bool {
        (if generation_fork {
            self.world.snapshot_is_forkable(&checkpoint.world)
        } else {
            self.world.snapshot_is_retained(&checkpoint.world)
        }) && self.pdf.snapshot_is_retained(&checkpoint.pdf)
            && self.fonts.validates(checkpoint.fonts)
            && self.sources.validates(checkpoint.sources)
            && if after_direct_replay_discard {
                self.checkpoint_state_is_ready_after_replay(checkpoint)
            } else {
                self.checkpoint_state_is_ready(checkpoint)
            }
            && self.page.validates_checkpoint(&checkpoint.page)
    }

    #[must_use]
    pub fn begin_shipout(&mut self) -> ShipoutTransaction<'_> {
        let state = Box::new(self.state.clone());
        let rollback = ShipoutRollback {
            state,
            durable_boxes: self.durable_boxes.clone(),
            page: self.page.capture_checkpoint(),
            pdf: self.pdf.snapshot(),
            world: self.world.snapshot(),
            prepared_mag: self.prepared_mag,
            engine_usage: self.engine_usage.checkpoint(),
        };
        let empty_tokens = self
            .allocate_token_list(&[])
            .expect("shipout can allocate its canonical empty token root");
        ShipoutTransaction {
            scratch: Some(self.shipout_scratch.mark()),
            universe: self,
            rollback: Some(rollback),
            empty_tokens,
        }
    }

    pub fn publish_effect_prefix(
        &mut self,
        effect_pos: crate::EffectPos,
    ) -> Result<(), crate::WorldError> {
        if self.world.commit_mode() == crate::WorldCommitMode::Retained {
            return Ok(());
        }
        self.world.commit_effects(effect_pos)
    }

    pub fn restore_state_checkpoint(
        &mut self,
        checkpoint: &StateCheckpoint,
    ) -> Result<(), UniverseError> {
        let owner = self.generation.as_ref().ok_or(UniverseError::Retired)?;
        if !owner.same_generation(&checkpoint.owner) {
            return Err(UniverseError::State(StateError::InvalidCursor));
        }
        if !self.checkpoint_eligible() {
            return Err(UniverseError::State(StateError::CheckpointIneligible));
        }
        self.state.validate_restore(&checkpoint.dense)?;
        if !self.durable_boxes.validates_checkpoint(&checkpoint.durable) {
            return Err(UniverseError::State(StateError::InvalidCursor));
        }
        self.state
            .restore(&checkpoint.dense)
            .expect("prevalidated dense state");
        self.durable_boxes.restore(&checkpoint.durable);
        Ok(())
    }

    pub fn set_engine_capacity_profile(&mut self, profile: crate::EngineCapacityProfile) {
        self.interner_mut()
            .select_capacity_profile(profile)
            .expect("executable interner profile cannot shrink live session usage");
        self.engine_usage.select_capacity_profile(profile);
        self.hyphenation
            .set_trie_capacity(profile.configuration().trie_nodes);
        self.hyphenation
            .select_process_exception_capacity(profile.configuration().hyphenation_exceptions);
    }

    pub fn set_hyphenation_exception_capacity(&mut self, capacity: usize) {
        self.hyphenation.set_exception_capacity(capacity);
    }

    pub fn generation_owner(&self) -> Result<GenerationOwner, UniverseError> {
        self.generation.clone().ok_or(UniverseError::Retired)
    }

    #[must_use]
    pub fn owns_generation(&self, owner: &GenerationOwner) -> bool {
        self.generation
            .as_ref()
            .is_some_and(|current| current.same_generation(owner))
    }

    pub(crate) fn live_state(&self) -> Result<&DenseState, StateError> {
        if self.generation.is_none() {
            return Err(StateError::InvalidCursor);
        }
        Ok(&self.state)
    }

    #[must_use]
    pub fn checkpoint_eligible(&self) -> bool {
        self.generation.is_some()
            && self.state.checkpoint_eligible()
            && self.durable_boxes.checkpoint_eligible()
    }

    pub fn retire(&mut self) -> Result<UniverseRetirement, UniverseError> {
        if !self
            .interner
            .as_ref()
            .expect("live Universe has an admitted session epoch")
            .is_last_owner()
            || self
                .generation
                .as_ref()
                .is_some_and(|owner| !owner.is_unique())
        {
            return Err(UniverseError::State(StateError::GenerationInUse));
        }
        let interner = self.interner_mut().retire()?;
        Ok(UniverseRetirement {
            interner,
            state: self.retire_generation()?,
        })
    }

    pub(crate) fn retire_generation(&mut self) -> Result<RetainedStateRetirement, UniverseError> {
        let Some(owner) = self.generation.as_ref() else {
            return Err(UniverseError::Retired);
        };
        if !owner.is_unique() {
            return Err(UniverseError::State(StateError::GenerationInUse));
        }
        let owner = self.generation.take().expect("checked above");
        let journal_entries = self.state.journal_len();
        let allocated_overflow_pages = self.state.allocated_overflow_pages();
        self.durable_boxes = DurableBoxState::new();
        self.durable_forms = DurableFormState::new();
        let generation = owner
            .retire()
            .map_err(|_| UniverseError::State(StateError::GenerationInUse))?;
        Ok(RetainedStateRetirement {
            definitions: generation.definitions,
            token_lists: generation.token_lists,
            glue_values: generation.glue_values,
            provenance_records: generation.provenance_records,
            journal_entries,
            allocated_overflow_pages,
        })
    }

    #[must_use]
    pub const fn is_retired(&self) -> bool {
        self.generation.is_none()
    }
}

impl ShipoutTransaction<'_> {
    fn commit_state_operation(&mut self) {
        self.rollback
            .take()
            .expect("shipout owns its rollback mark");
    }

    #[cfg(test)]
    fn commit_for_test(mut self) {
        self.commit_state_operation();
    }

    pub fn commit(
        mut self,
        artifact: crate::VerifiedArtifact,
        effect_pos: crate::EffectPos,
    ) -> Result<crate::ContentHash, crate::WorldError> {
        let output_parameters = self.current_pdf_output_parameters();
        let page_parameters = self.current_pdf_page_parameters(self.empty_tokens.clone());
        let pk_mode = self.pdf_token_parameter(
            self.token_parameter(crate::env::banks::TokParam::PDF_PK_MODE)
                .expect("PDF token parameter is admitted")
                .unwrap_or_else(|| self.empty_tokens.clone()),
        );
        self.pdf
            .ensure_page_capacity(output_parameters)
            .map_err(|()| crate::WorldError::pdf_object_ids_exhausted())?;
        let hash = self.world.store_verified_artifact(&artifact)?;
        if self.world.commit_mode() != crate::WorldCommitMode::Retained
            && let Err(error) = self.world.commit_effects(effect_pos)
        {
            self.commit_state_operation();
            return Err(error);
        }
        self.universe
            .page
            .set_integer(crate::page::PageInteger::DeadCycles, 0);
        let font_watermark = u32::try_from(self.fonts.len().saturating_sub(1))
            .expect("font store capacity is bounded by u32");
        self.pdf.commit_page(
            hash,
            output_parameters,
            page_parameters,
            pk_mode,
            font_watermark,
        );
        let (bytes, render_provenance, open_out_occurrences) = artifact.into_parts();
        self.world
            .record_artifact_commit(hash, bytes, render_provenance, open_out_occurrences);
        self.world.finish_page_effect_interval();
        self.commit_state_operation();
        Ok(hash)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UniverseRetirement {
    interner: InternerRetirement,
    state: RetainedStateRetirement,
}

impl UniverseRetirement {
    #[must_use]
    pub const fn interner_usage(self) -> InternerUsage {
        self.interner.usage()
    }

    #[must_use]
    pub const fn definition_rows(self) -> usize {
        self.state.definitions
    }

    #[must_use]
    pub const fn token_list_rows(self) -> usize {
        self.state.token_lists
    }

    #[must_use]
    pub const fn glue_rows(self) -> usize {
        self.state.glue_values
    }

    #[must_use]
    pub const fn provenance_rows(self) -> usize {
        self.state.provenance_records
    }

    #[must_use]
    pub const fn journal_entries(self) -> usize {
        self.state.journal_entries
    }
}

/// Introduces one fresh generation brand and keeps it inside `use_universe`.
pub fn with_universe<R>(
    budget: InternerBudget,
    use_universe: impl FnOnce(&mut Universe) -> R,
) -> Result<R, StateError> {
    let epoch = SessionInternerEpoch::new(budget);
    let interner = epoch.lease().map_err(|_| StateError::ForeignSession)?;
    let meaning_capacity = usize::try_from(interner.physical_slot_capacity())
        .expect("interner Symbol capacity fits native usize");
    drop(epoch);
    let state = DenseState::new_with_meaning_capacity(meaning_capacity)?;
    let mut universe = Universe::new(interner, Generation::new(), state);
    Ok(use_universe(&mut universe))
}

/// Introduces one fresh generation with storage reserved from an executable
/// capacity profile.
pub fn with_universe_for_profile<R>(
    profile: crate::EngineCapacityProfile,
    use_universe: impl FnOnce(&mut Universe) -> R,
) -> Result<R, StateError> {
    let epoch = SessionInternerEpoch::new_for_profile(profile);
    let interner = epoch.lease().map_err(|_| StateError::ForeignSession)?;
    let meaning_capacity = usize::try_from(interner.physical_slot_capacity())
        .expect("interner Symbol capacity fits native usize");
    drop(epoch);
    let state = DenseState::new_with_meaning_capacity(meaning_capacity)?;
    let mut universe = Universe::new(interner, Generation::new(), state);
    Ok(use_universe(&mut universe))
}

/// Introduces one fresh revision generation under an existing session epoch.
pub fn with_universe_in_epoch<R>(
    epoch: &SessionInternerEpoch,
    use_universe: impl FnOnce(&mut Universe) -> R,
) -> Result<R, SessionEpochError> {
    let interner = epoch.lease()?;
    let meaning_capacity = usize::try_from(interner.physical_slot_capacity())
        .expect("interner Symbol capacity fits native usize");
    let state = DenseState::new_with_meaning_capacity(meaning_capacity)
        .map_err(|_| SessionEpochError::Retired)?;
    let mut universe = Universe::new(interner, Generation::new(), state);
    Ok(use_universe(&mut universe))
}
