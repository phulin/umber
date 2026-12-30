//! Retained executor generations, session reachability store, and checkpoint keys.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};

use tex_state::interner::InternerBudget;
use tex_state::{
    DetachedFormatImage, EngineCapacityProfile, FormatError, RetainedStateRetirement,
    SessionEpochError, SessionInternerEpoch, Universe, UniverseError, World,
};

use crate::EngineCheckpoint;

static NEXT_BOUNDARY_LANE_OWNER: AtomicU64 = AtomicU64::new(1);

const RETAINED_GENERATION_SLOTS: usize = 2;

struct PhysicalEngineGeneration {
    universe: Universe,
    boundaries: BoundaryLane,
    command: Option<tex_command::CommandState>,
    control: Option<crate::MainControl>,
    ledger: crate::OutputLedger,
}

impl PhysicalEngineGeneration {
    fn new(universe: Universe) -> Self {
        Self {
            universe,
            boundaries: BoundaryLane::default(),
            command: None,
            control: None,
            ledger: crate::OutputLedger::new(),
        }
    }
}

/// Coarse owner of the two-slot prior/current reachability domain and shared
/// session interning epoch.
#[derive(Clone)]
pub struct ReachabilityStore {
    epoch: SessionInternerEpoch,
    live_generations: Rc<Cell<usize>>,
}

impl core::fmt::Debug for ReachabilityStore {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("ReachabilityStore")
            .field("live_generations", &self.live_generation_count())
            .finish_non_exhaustive()
    }
}

impl ReachabilityStore {
    #[must_use]
    pub fn new(interner_budget: InternerBudget) -> Self {
        Self {
            epoch: SessionInternerEpoch::new(interner_budget),
            live_generations: Rc::new(Cell::new(0)),
        }
    }

    #[must_use]
    pub fn new_for_profile(profile: EngineCapacityProfile) -> Self {
        Self {
            epoch: SessionInternerEpoch::new_for_profile(profile),
            live_generations: Rc::new(Cell::new(0)),
        }
    }

    /// Whether two coarse owners name the same physical reachability domain.
    #[must_use]
    pub fn same_store(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.live_generations, &other.live_generations)
    }

    /// Number of occupied prior/current slots.
    #[must_use]
    pub fn live_generation_count(&self) -> usize {
        self.live_generations.get()
    }

    fn check_slot_available(&self) -> Result<(), SessionEpochError> {
        if self.live_generations.get() >= RETAINED_GENERATION_SLOTS {
            return Err(SessionEpochError::GenerationSlotsExhausted);
        }
        Ok(())
    }

    fn increment_slot(&self) {
        self.live_generations
            .set(self.live_generations.get().saturating_add(1));
    }

    fn release_slot(&self) {
        self.live_generations
            .set(self.live_generations.get().saturating_sub(1));
    }
}

/// Admitted mutable borrow of one retained executor generation.
pub struct AdmittedEngineGeneration<'a> {
    universe: &'a mut Universe,
    boundaries: &'a mut BoundaryLane,
    command: &'a mut Option<tex_command::CommandState>,
    control: &'a mut Option<crate::MainControl>,
    ledger: &'a mut crate::OutputLedger,
}

/// Temporarily detached `MainControl` guard for one admitted candidate episode.
#[doc(hidden)]
pub struct AttachedCheckpointControl<'a> {
    universe: &'a mut Universe,
    boundaries: &'a mut BoundaryLane,
    control_slot: &'a mut Option<crate::MainControl>,
    ledger: &'a mut crate::OutputLedger,
    control: Option<crate::MainControl>,
}

impl AttachedCheckpointControl<'_> {
    /// Mutable control slot used while constructing a fresh candidate runtime.
    pub fn control_slot(&mut self) -> &mut Option<crate::MainControl> {
        &mut self.control
    }

    /// Rewinds the attached candidate to a retained full checkpoint.
    pub fn rewind_to_checkpoint(
        &mut self,
        key: &RetainedCheckpointKey,
    ) -> Result<(), RetainedEngineAccessError> {
        let checkpoint = self.boundaries.get(key)?;
        if checkpoint.output_ledger_checkpoint().is_none() {
            return Err(RetainedEngineAccessError::StaleCheckpoint);
        }
        let control = self
            .control
            .as_mut()
            .ok_or(RetainedEngineAccessError::StaleAttachment)?;
        if control
            .restore_checkpoint_after_replay(checkpoint, self.universe, self.ledger)
            .is_err()
        {
            return Err(RetainedEngineAccessError::StaleCheckpoint);
        }
        control.reset_checkpoint_replay_runtime(checkpoint.boundary());
        Ok(())
    }

    pub fn initialization_parts(
        &mut self,
    ) -> (
        &mut Universe,
        &mut crate::OutputLedger,
        RetainedCheckpointStore<'_>,
        &mut Option<crate::MainControl>,
    ) {
        (
            &mut *self.universe,
            &mut *self.ledger,
            RetainedCheckpointStore {
                boundaries: &mut *self.boundaries,
            },
            &mut self.control,
        )
    }

    pub fn parts(
        &mut self,
    ) -> (
        &mut Universe,
        &mut crate::OutputLedger,
        RetainedCheckpointStore<'_>,
        &mut crate::MainControl,
    ) {
        (
            &mut *self.universe,
            &mut *self.ledger,
            RetainedCheckpointStore {
                boundaries: &mut *self.boundaries,
            },
            self.control
                .as_mut()
                .expect("the attached episode owns main control"),
        )
    }

    pub fn park(mut self) {
        self.restore();
    }

    fn restore(&mut self) {
        if let Some(control) = self.control.take() {
            *self.control_slot = Some(control);
        }
    }
}

impl Drop for AttachedCheckpointControl<'_> {
    fn drop(&mut self) {
        self.restore();
    }
}

impl AdmittedEngineGeneration<'_> {
    pub fn universe(&mut self) -> &mut Universe {
        self.universe
    }

    /// Splits the aggregate state and checkpoint store for an executor loop.
    pub fn parts(
        &mut self,
    ) -> (
        &mut Universe,
        &mut crate::OutputLedger,
        RetainedCheckpointStore<'_>,
    ) {
        (
            self.universe,
            self.ledger,
            RetainedCheckpointStore {
                boundaries: self.boundaries,
            },
        )
    }

    pub fn retain_checkpoint(&mut self, checkpoint: EngineCheckpoint) -> RetainedCheckpointKey {
        let mut checkpoint = checkpoint;
        if !checkpoint.has_output_ledger() {
            let output = self.ledger.checkpoint();
            checkpoint.set_output_ledger(output);
        }
        let evidence = RetainedBoundaryEvidence::from_checkpoint(0, 0, &checkpoint);
        self.boundaries.append(checkpoint, evidence)
    }

    pub fn checkpoint(
        &self,
        key: &RetainedCheckpointKey,
    ) -> Result<&EngineCheckpoint, RetainedEngineAccessError> {
        self.boundaries.get(key)
    }

    #[must_use]
    pub fn has_checkpoint_control(&self) -> bool {
        self.control.is_some()
    }

    pub fn take_checkpoint_control(
        &mut self,
    ) -> Result<crate::MainControl, RetainedEngineAccessError> {
        self.control
            .take()
            .ok_or(RetainedEngineAccessError::StaleAttachment)
    }

    /// Opens the existing live `MainControl` through an unwind-safe guard.
    pub fn open_checkpoint_control(
        &mut self,
    ) -> Result<AttachedCheckpointControl<'_>, RetainedEngineAccessError> {
        let control = self
            .control
            .take()
            .ok_or(RetainedEngineAccessError::StaleAttachment)?;
        Ok(AttachedCheckpointControl {
            universe: self.universe,
            boundaries: self.boundaries,
            control_slot: self.control,
            ledger: self.ledger,
            control: Some(control),
        })
    }

    /// Opens an unwind-safe guard for initializing a fresh `MainControl` into an
    /// empty control slot.
    pub fn begin_checkpoint_control(
        &mut self,
    ) -> Result<AttachedCheckpointControl<'_>, RetainedEngineAccessError> {
        if self.control.is_some() || self.command.is_some() {
            return Err(RetainedEngineAccessError::LiveAttachment);
        }
        Ok(AttachedCheckpointControl {
            universe: self.universe,
            boundaries: self.boundaries,
            control_slot: self.control,
            ledger: self.ledger,
            control: None,
        })
    }

    /// Parks the sole quiescent command owner.
    pub fn prepare_checkpoint_control(
        &mut self,
        control: crate::MainControl,
    ) -> Result<(), RetainedEngineAccessError> {
        if self.command.is_some() {
            return Err(RetainedEngineAccessError::LiveAttachment);
        }
        *self.command = Some(control.into_parked_command());
        Ok(())
    }
}

/// Restricted checkpoint-store borrow used by a synchronous sink.
pub struct RetainedCheckpointStore<'a> {
    boundaries: &'a mut BoundaryLane,
}

impl RetainedCheckpointStore<'_> {
    pub fn detached_checkpoint_at(
        &self,
        position: usize,
        boundary: crate::EngineBoundary,
        ordinal: u32,
    ) -> Option<&EngineCheckpoint> {
        self.boundaries
            .detached_checkpoint_at(position, boundary, ordinal)
    }

    pub fn retain(&mut self, checkpoint: EngineCheckpoint) -> RetainedCheckpointKey {
        let evidence = RetainedBoundaryEvidence::from_checkpoint(0, 0, &checkpoint);
        self.boundaries.append(checkpoint, evidence)
    }

    pub fn retain_boundary(
        &mut self,
        checkpoint: EngineCheckpoint,
        evidence: RetainedBoundaryEvidence,
    ) -> RetainedCheckpointKey {
        self.boundaries.append(checkpoint, evidence)
    }

    /// Retains schedule/comparison evidence without a live restart root.
    pub fn retain_evidence(&mut self, evidence: RetainedBoundaryEvidence) {
        self.boundaries.append_evidence(evidence);
    }

    /// Releases one restart root during publication-time budget enforcement.
    pub fn release(
        &mut self,
        key: RetainedCheckpointKey,
    ) -> Result<crate::EngineCheckpointRelease, RetainedEngineAccessError> {
        self.boundaries.release_key(key)
    }

    /// Releases a candidate-local JobStart root after the candidate reaches a
    /// terminal boundary.
    #[doc(hidden)]
    pub fn release_job_start(
        &mut self,
        key: RetainedCheckpointKey,
    ) -> Result<crate::EngineCheckpointRelease, RetainedEngineAccessError> {
        self.boundaries.release_job_start(key)
    }
}

/// Fixed detached evidence stored alongside its optional restart root.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetainedBoundaryEvidence {
    revision: u64,
    position: usize,
    boundary: crate::EngineBoundary,
    ordinal: u32,
    effect_prefix: usize,
    artifact_prefix: usize,
    reachable_state_identity: Option<crate::ReachableStateIdentity>,
}

impl RetainedBoundaryEvidence {
    #[must_use]
    pub const fn new(
        revision: u64,
        position: usize,
        boundary: crate::EngineBoundary,
        ordinal: u32,
        effect_prefix: usize,
        artifact_prefix: usize,
        reachable_state_identity: Option<crate::ReachableStateIdentity>,
    ) -> Self {
        Self {
            revision,
            position,
            boundary,
            ordinal,
            effect_prefix,
            artifact_prefix,
            reachable_state_identity,
        }
    }

    fn from_checkpoint(revision: u64, ordinal: u32, checkpoint: &EngineCheckpoint) -> Self {
        Self::new(
            revision,
            checkpoint.root_anchor(),
            checkpoint.boundary(),
            ordinal,
            checkpoint.effect_prefix_len(),
            checkpoint.artifact_prefix_len(),
            checkpoint.reachable_state_identity(),
        )
    }

    #[must_use]
    pub const fn revision(self) -> u64 {
        self.revision
    }
    #[must_use]
    pub const fn position(self) -> usize {
        self.position
    }
    #[must_use]
    pub const fn boundary(self) -> crate::EngineBoundary {
        self.boundary
    }
    #[must_use]
    pub const fn ordinal(self) -> u32 {
        self.ordinal
    }
    #[must_use]
    pub const fn effect_prefix(self) -> usize {
        self.effect_prefix
    }
    #[must_use]
    pub const fn artifact_prefix(self) -> usize {
        self.artifact_prefix
    }
    #[must_use]
    pub const fn reachable_state_identity(self) -> Option<crate::ReachableStateIdentity> {
        self.reachable_state_identity
    }
}

/// Private owner-relative identity of one named retained checkpoint.
#[derive(Debug, Eq, PartialEq)]
pub struct RetainedCheckpointKey {
    owner: u64,
    record: u64,
}

/// Mutation-free retained executor admission failure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RetainedEngineAccessError {
    ForeignGeneration,
    StaleCheckpoint,
    StaleAttachment,
    LiveAttachment,
    ProtectedCheckpoint,
}

#[derive(Debug)]
pub enum RetainedEngineForkError {
    Access(RetainedEngineAccessError),
    Restore(crate::CheckpointRestoreError),
    SlotsExhausted,
    IdentityExhausted,
}

impl core::fmt::Display for RetainedEngineForkError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Access(error) => write!(formatter, "checkpoint fork access failed: {error:?}"),
            Self::Restore(error) => write!(formatter, "checkpoint fork restore failed: {error}"),
            Self::SlotsExhausted => formatter.write_str("both retained generation slots are live"),
            Self::IdentityExhausted => {
                formatter.write_str("retained generation identity space is exhausted")
            }
        }
    }
}

impl std::error::Error for RetainedEngineForkError {}

/// Once-only whole-generation retirement receipt.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetainedEngineRetirement {
    state: RetainedStateRetirement,
}

impl RetainedEngineRetirement {
    #[must_use]
    pub const fn state(self) -> RetainedStateRetirement {
        self.state
    }
}

/// Move-only handle to one retained revision generation associated with its
/// session's [`ReachabilityStore`].
pub struct RetainedEngineGeneration {
    store: ReachabilityStore,
    physical: Option<PhysicalEngineGeneration>,
    liveness: Arc<()>,
}

/// Complete move-only result of forking one retained named boundary.
pub struct RetainedBoundaryFork {
    pub generation: RetainedEngineGeneration,
    pub budget_counters: crate::ExecutionBudgetCounters,
    pub selected: RetainedBoundaryEvidence,
    pub selected_key: RetainedCheckpointKey,
    pub retention: crate::CheckpointRetention,
}

/// Copy-only boundary and output-coordinate plan for one accepted revision
/// rehome.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetainedEditorRevisionRehomePlan {
    pub revision: u64,
    pub old_start: usize,
    pub old_end: usize,
    pub new_end: usize,
    pub restart: (usize, crate::EngineBoundary, u32),
    pub convergence: (usize, crate::EngineBoundary, u32),
    pub new_effect_prefix: usize,
    pub new_artifact_prefix: usize,
}

/// Source owners and coordinate plan consumed by one atomic accepted revision
/// rehome.
pub struct RetainedEditorRevisionRehome<'a> {
    pub accepted: &'a [u8],
    pub bytes: Arc<[u8]>,
    pub plan: RetainedEditorRevisionRehomePlan,
}

/// Weak coarse-owner witness used by lifecycle tests and host diagnostics.
#[derive(Clone, Debug)]
pub struct RetainedEngineGenerationWitness(Weak<()>);

impl RetainedEngineGenerationWitness {
    #[must_use]
    pub fn is_live(&self) -> bool {
        self.0.strong_count() != 0
    }
}

impl core::fmt::Debug for RetainedEngineGeneration {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("RetainedEngineGeneration")
            .field("store", &self.store)
            .finish_non_exhaustive()
    }
}

impl RetainedEngineGeneration {
    pub fn new(store: &ReachabilityStore, world: World) -> Result<Self, SessionEpochError> {
        Self::new_owned(store.clone(), world)
    }

    #[doc(hidden)]
    pub fn new_owned(store: ReachabilityStore, world: World) -> Result<Self, SessionEpochError> {
        store.check_slot_available()?;
        let universe = Universe::new_in_epoch(&store.epoch, world)?;
        store.increment_slot();
        Ok(Self {
            store,
            physical: Some(PhysicalEngineGeneration::new(universe)),
            liveness: Arc::new(()),
        })
    }

    pub fn from_format(
        store: &ReachabilityStore,
        world: World,
        image: DetachedFormatImage,
    ) -> Result<Self, FormatError> {
        Self::from_format_owned(store.clone(), world, image)
    }

    #[doc(hidden)]
    pub fn from_format_owned(
        store: ReachabilityStore,
        world: World,
        image: DetachedFormatImage,
    ) -> Result<Self, FormatError> {
        Self::from_format_owned_with_page_node_identity_demand(store, world, image, false)
    }

    #[doc(hidden)]
    pub fn from_format_owned_with_page_node_identity_demand(
        store: ReachabilityStore,
        world: World,
        image: DetachedFormatImage,
        wants_page_node_semantic_identity: bool,
    ) -> Result<Self, FormatError> {
        store.check_slot_available().map_err(|error| {
            FormatError::InvalidState(format!("reachability store rejected generation: {error:?}"))
        })?;
        let universe = Universe::from_format_in_epoch(
            &store.epoch,
            world,
            image,
            wants_page_node_semantic_identity,
        )?;
        store.increment_slot();
        Ok(Self {
            store,
            physical: Some(PhysicalEngineGeneration::new(universe)),
            liveness: Arc::new(()),
        })
    }

    pub fn with_admitted<R>(
        &mut self,
        operation: impl FnOnce(AdmittedEngineGeneration<'_>) -> R,
    ) -> Result<R, RetainedEngineAccessError> {
        let physical = self
            .physical
            .as_mut()
            .ok_or(RetainedEngineAccessError::StaleAttachment)?;
        let epoch = self.store.epoch.clone();
        let PhysicalEngineGeneration {
            universe,
            boundaries,
            command,
            control,
            ledger,
        } = physical;
        Ok(universe.with_session_epoch(&epoch, |universe| {
            operation(AdmittedEngineGeneration {
                universe,
                boundaries,
                command,
                control,
                ledger,
            })
        }))
    }

    /// Creates an independent candidate generation from one accepted named
    /// checkpoint without mutating `self`.
    pub fn fork_checkpoint(
        &mut self,
        checkpoint: &RetainedCheckpointKey,
    ) -> Result<(Self, crate::ExecutionBudgetCounters), RetainedEngineForkError> {
        self.store
            .check_slot_available()
            .map_err(|_| RetainedEngineForkError::SlotsExhausted)?;
        let source = self
            .physical
            .as_mut()
            .ok_or(RetainedEngineForkError::Access(
                RetainedEngineAccessError::StaleAttachment,
            ))?;
        if source.control.is_some() {
            return Err(RetainedEngineForkError::Access(
                RetainedEngineAccessError::LiveAttachment,
            ));
        }
        let retained = source
            .boundaries
            .get(checkpoint)
            .map_err(RetainedEngineForkError::Access)?;
        let budget_counters = retained.budget_counters();
        let (universe, control, ledger) = retained
            .fork_state(
                &mut source.universe,
                source.command.as_ref(),
                &source.ledger,
            )
            .map_err(RetainedEngineForkError::Restore)?;
        let boundaries = source
            .boundaries
            .fork_at(checkpoint)
            .map_err(RetainedEngineForkError::Access)?;
        self.store.increment_slot();
        Ok((
            Self {
                store: self.store.clone(),
                physical: Some(PhysicalEngineGeneration {
                    universe,
                    boundaries,
                    command: None,
                    control: Some(control),
                    ledger,
                }),
                liveness: Arc::new(()),
            },
            budget_counters,
        ))
    }

    /// Selects an accepted boundary cell directly from the canonical record
    /// lane.
    pub fn fork_boundary(
        &mut self,
        selected: Option<(usize, crate::EngineBoundary, u32)>,
    ) -> Result<RetainedBoundaryFork, RetainedEngineForkError> {
        let (key, evidence, retention) = self
            .with_admitted(|admitted| {
                let (key, evidence) = admitted.boundaries.select(selected)?;
                let retention = admitted.boundaries.get(&key)?.retention();
                Ok((key, evidence, retention))
            })
            .map_err(RetainedEngineForkError::Access)?
            .map_err(RetainedEngineForkError::Access)?;
        let (generation, counters) = self.fork_checkpoint(&key)?;
        Ok(RetainedBoundaryFork {
            generation,
            budget_counters: counters,
            selected: evidence,
            selected_key: key,
            retention,
        })
    }

    /// Forks the latest live restart root whose conservative root-source
    /// anchor does not exceed `position`.
    pub fn fork_latest_boundary_at_or_before(
        &mut self,
        position: usize,
    ) -> Result<Option<RetainedBoundaryFork>, RetainedEngineForkError> {
        let selected = self
            .with_admitted(|admitted| {
                let Some((key, evidence)) =
                    admitted.boundaries.latest_restart_at_or_before(position)
                else {
                    return Ok(None);
                };
                let retention = admitted.boundaries.get(&key)?.retention();
                Ok(Some((key, evidence, retention)))
            })
            .map_err(RetainedEngineForkError::Access)?
            .map_err(RetainedEngineForkError::Access)?;
        let Some((key, evidence, retention)) = selected else {
            return Ok(None);
        };
        let (generation, counters) = self.fork_checkpoint(&key)?;
        Ok(Some(RetainedBoundaryFork {
            generation,
            budget_counters: counters,
            selected: evidence,
            selected_key: key,
            retention,
        }))
    }

    /// Rehomes detached boundary metadata after a byte-identical revision
    /// converges and its candidate has been rejected.
    pub fn rehome_identical_revision_boundaries(
        &mut self,
        revision: u64,
    ) -> Result<(), RetainedEngineAccessError> {
        self.with_admitted(|admitted| admitted.boundaries.rehome_identical_revision(revision))?
    }

    /// Atomically retargets the accepted editor backing and detached boundary
    /// revision metadata after the current generation has converged and been
    /// rejected.
    pub fn rehome_editor_revision(
        &mut self,
        rehome: RetainedEditorRevisionRehome<'_>,
    ) -> Result<usize, RetainedEngineAccessError> {
        let RetainedEditorRevisionRehome {
            accepted,
            bytes,
            plan,
        } = rehome;
        self.with_admitted(|admitted| {
            let command = admitted
                .command
                .as_mut()
                .ok_or(RetainedEngineAccessError::StaleAttachment)?;
            admitted.boundaries.validate_revision_rehome(plan)?;
            let _ = command
                .rehome_generated_editor_source(
                    accepted,
                    Arc::clone(&bytes),
                    plan.old_start,
                    plan.old_end,
                    plan.new_end,
                )
                .map_err(|_| RetainedEngineAccessError::StaleCheckpoint)?;
            admitted
                .boundaries
                .rehome_revision_suffix(accepted, &bytes, plan)?;
            Ok(admitted.boundaries.live_root_count())
        })?
    }

    #[must_use]
    pub fn witness(&self) -> RetainedEngineGenerationWitness {
        RetainedEngineGenerationWitness(Arc::downgrade(&self.liveness))
    }

    /// Whether two generations reside in the same external session store.
    #[must_use]
    pub fn same_store(&self, other: &Self) -> bool {
        self.store.same_store(&other.store)
    }

    /// Parks any live `MainControl` into the quiescent command slot and clears
    /// any prior-suffix convergence cache so this generation is ready to serve
    /// as the accepted revision.
    #[doc(hidden)]
    pub fn park_control(&mut self) -> Result<(), RetainedEngineAccessError> {
        let physical = self
            .physical
            .as_mut()
            .ok_or(RetainedEngineAccessError::StaleAttachment)?;
        if let Some(mut control) = physical.control.take() {
            if physical.command.is_some() {
                physical.control = Some(control);
                return Err(RetainedEngineAccessError::LiveAttachment);
            }
            control.cancel_external_attempt_for_checkpoint_settlement(&physical.universe);
            physical.command = Some(control.into_parked_command());
        }
        physical.boundaries.clear_prior_suffix();
        Ok(())
    }

    pub fn preflight_boundary_lane(&mut self) -> Result<(), RetainedEngineAccessError> {
        let physical = self
            .physical
            .as_ref()
            .ok_or(RetainedEngineAccessError::StaleAttachment)?;
        if physical.control.is_some() {
            return Err(RetainedEngineAccessError::LiveAttachment);
        }
        Ok(())
    }

    pub fn boundary_lane_checkpoint_count(&mut self) -> Result<usize, RetainedEngineAccessError> {
        let physical = self
            .physical
            .as_ref()
            .ok_or(RetainedEngineAccessError::StaleAttachment)?;
        Ok(physical.boundaries.live_root_count())
    }

    pub fn retire(mut self) -> Result<RetainedEngineRetirement, UniverseError> {
        let mut physical = self
            .physical
            .take()
            .expect("a live generation retires once");
        self.store.release_slot();
        physical.command = None;
        physical.control = None;
        let state = physical.universe.retire_in_epoch(&self.store.epoch)?;
        Ok(RetainedEngineRetirement { state })
    }
}

impl Drop for RetainedEngineGeneration {
    fn drop(&mut self) {
        if self.physical.take().is_some() {
            self.store.release_slot();
        }
    }
}

#[derive(Clone)]
struct BoundaryEntry {
    record: u64,
    evidence: RetainedBoundaryEvidence,
    checkpoint: Option<EngineCheckpoint>,
}

struct BoundaryLane {
    owner: u64,
    next_record: u64,
    entries: Vec<BoundaryEntry>,
    prior_suffix: Vec<BoundaryEntry>,
    protected_record: Option<u64>,
}

impl Default for BoundaryLane {
    fn default() -> Self {
        Self {
            owner: NEXT_BOUNDARY_LANE_OWNER.fetch_add(1, Ordering::Relaxed),
            next_record: 0,
            entries: Vec::new(),
            prior_suffix: Vec::new(),
            protected_record: None,
        }
    }
}

impl BoundaryLane {
    fn live_root_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|entry| entry.checkpoint.is_some())
            .count()
    }

    fn clear_prior_suffix(&mut self) {
        self.prior_suffix.clear();
    }

    fn detached_checkpoint_at(
        &self,
        position: usize,
        boundary: crate::EngineBoundary,
        ordinal: u32,
    ) -> Option<&EngineCheckpoint> {
        self.prior_suffix.iter().find_map(|entry| {
            (entry.evidence.position == position
                && entry.evidence.boundary == boundary
                && entry.evidence.ordinal == ordinal)
                .then_some(entry.checkpoint.as_ref())
                .flatten()
        })
    }

    fn append(
        &mut self,
        checkpoint: EngineCheckpoint,
        evidence: RetainedBoundaryEvidence,
    ) -> RetainedCheckpointKey {
        self.append_entry(Some(checkpoint), evidence)
    }

    fn append_evidence(&mut self, evidence: RetainedBoundaryEvidence) {
        let _ = self.append_entry(None, evidence);
    }

    fn append_entry(
        &mut self,
        checkpoint: Option<EngineCheckpoint>,
        evidence: RetainedBoundaryEvidence,
    ) -> RetainedCheckpointKey {
        let protects_job_start = self.protected_record.is_none()
            && checkpoint
                .as_ref()
                .is_some_and(|checkpoint| checkpoint.boundary() == crate::EngineBoundary::JobStart);
        let record = self.next_record;
        self.next_record = self
            .next_record
            .checked_add(1)
            .expect("boundary record identity space exhausted");
        self.entries.push(BoundaryEntry {
            record,
            evidence,
            checkpoint,
        });
        if protects_job_start {
            self.protected_record = Some(record);
        }
        RetainedCheckpointKey {
            owner: self.owner,
            record,
        }
    }

    fn get(
        &self,
        key: &RetainedCheckpointKey,
    ) -> Result<&EngineCheckpoint, RetainedEngineAccessError> {
        if key.owner != self.owner {
            return Err(RetainedEngineAccessError::ForeignGeneration);
        }
        self.entries
            .iter()
            .find(|entry| entry.record == key.record)
            .and_then(|entry| entry.checkpoint.as_ref())
            .ok_or(RetainedEngineAccessError::StaleCheckpoint)
    }

    fn release_key(
        &mut self,
        key: RetainedCheckpointKey,
    ) -> Result<crate::EngineCheckpointRelease, RetainedEngineAccessError> {
        self.get(&key)?;
        if self.protected_record == Some(key.record) {
            return Err(RetainedEngineAccessError::ProtectedCheckpoint);
        }
        let index = self
            .entries
            .iter()
            .position(|entry| entry.record == key.record)
            .ok_or(RetainedEngineAccessError::StaleCheckpoint)?;
        let entry = self.entries.remove(index);
        let removed = entry
            .checkpoint
            .expect("validated boundary row owns its restart root");
        let oldest_retained = self.oldest_live_restart_floor();
        Ok(crate::EngineCheckpointRelease::new(
            removed,
            oldest_retained,
        ))
    }

    fn release_job_start(
        &mut self,
        key: RetainedCheckpointKey,
    ) -> Result<crate::EngineCheckpointRelease, RetainedEngineAccessError> {
        self.get(&key)?;
        if self.protected_record != Some(key.record) {
            return Err(RetainedEngineAccessError::ProtectedCheckpoint);
        }
        let removed = self
            .entries
            .iter_mut()
            .find(|entry| entry.record == key.record)
            .and_then(|entry| entry.checkpoint.take())
            .ok_or(RetainedEngineAccessError::StaleCheckpoint)?;
        self.protected_record = None;
        let oldest_retained = self.oldest_live_restart_floor();
        Ok(crate::EngineCheckpointRelease::new(
            removed,
            oldest_retained,
        ))
    }

    fn oldest_live_restart_floor(&self) -> Option<crate::checkpoint::CheckpointReleaseFloor> {
        let protected_job_start = self.protected_record;
        self.entries.iter().find_map(|entry| {
            let checkpoint = entry.checkpoint.as_ref()?;
            (checkpoint.boundary() != crate::EngineBoundary::JobStart
                || protected_job_start == Some(entry.record))
            .then(|| crate::checkpoint::CheckpointReleaseFloor::capture(checkpoint))
        })
    }

    fn fork_at(&self, key: &RetainedCheckpointKey) -> Result<Self, RetainedEngineAccessError> {
        if key.owner != self.owner {
            return Err(RetainedEngineAccessError::ForeignGeneration);
        }
        let selected = self
            .entries
            .iter()
            .position(|entry| entry.record == key.record && entry.checkpoint.is_some())
            .ok_or(RetainedEngineAccessError::StaleCheckpoint)?;
        let entries = self.entries[..=selected].to_vec();
        let prior_suffix = self.entries[selected + 1..].to_vec();
        let protected_record = self
            .protected_record
            .filter(|&record| entries.iter().any(|entry| entry.record == record));
        Ok(Self {
            owner: self.owner,
            next_record: self.next_record,
            entries,
            prior_suffix,
            protected_record,
        })
    }

    fn select(
        &self,
        selected: Option<(usize, crate::EngineBoundary, u32)>,
    ) -> Result<(RetainedCheckpointKey, RetainedBoundaryEvidence), RetainedEngineAccessError> {
        let mut first_restart = None;
        let mut earlier_restart = None;
        let mut last_restart = None;
        let mut exact_seen = false;
        let mut exact_selection = None;
        for entry in &self.entries {
            let Some((position, boundary, ordinal)) = selected else {
                if entry.checkpoint.is_some() {
                    first_restart.get_or_insert((entry.record, entry.evidence));
                }
                continue;
            };
            if entry.evidence.position == position
                && entry.evidence.boundary == boundary
                && entry.evidence.ordinal == ordinal
            {
                exact_seen = true;
                exact_selection = entry
                    .checkpoint
                    .as_ref()
                    .map(|_| (entry.record, entry.evidence))
                    .or(last_restart);
            }
            if entry.checkpoint.is_some() {
                first_restart.get_or_insert((entry.record, entry.evidence));
                if entry.evidence.position < position {
                    earlier_restart = Some((entry.record, entry.evidence));
                }
                last_restart = Some((entry.record, entry.evidence));
            }
        }
        let (record, evidence) = if selected.is_none() {
            first_restart
        } else if exact_seen {
            exact_selection
        } else {
            earlier_restart.or(first_restart)
        }
        .ok_or(RetainedEngineAccessError::StaleCheckpoint)?;
        Ok((
            RetainedCheckpointKey {
                owner: self.owner,
                record,
            },
            evidence,
        ))
    }

    fn latest_restart_at_or_before(
        &self,
        position: usize,
    ) -> Option<(RetainedCheckpointKey, RetainedBoundaryEvidence)> {
        let mut selected = None;
        for entry in &self.entries {
            if entry.checkpoint.is_some() && entry.evidence.position <= position {
                selected = Some((entry.record, entry.evidence));
            }
        }
        selected.map(|(record, evidence)| {
            (
                RetainedCheckpointKey {
                    owner: self.owner,
                    record,
                },
                evidence,
            )
        })
    }

    fn rehome_identical_revision(
        &mut self,
        revision: u64,
    ) -> Result<(), RetainedEngineAccessError> {
        for entry in &mut self.entries {
            entry.evidence.revision = revision;
        }
        Ok(())
    }

    fn validate_revision_rehome(
        &self,
        plan: RetainedEditorRevisionRehomePlan,
    ) -> Result<(), RetainedEngineAccessError> {
        let RetainedEditorRevisionRehomePlan {
            old_start,
            old_end,
            new_end,
            restart,
            convergence,
            ..
        } = plan;
        let mut restart_seen = false;
        let mut convergence_seen = false;
        for entry in &self.entries {
            let evidence = entry.evidence;
            let identity = (evidence.position, evidence.boundary, evidence.ordinal);
            restart_seen |= identity == restart;
            if identity == convergence {
                if !restart_seen {
                    return Err(RetainedEngineAccessError::StaleCheckpoint);
                }
                convergence_seen = true;
            }
            if convergence_seen
                && map_revision_offset(evidence.position, old_start, old_end, new_end).is_none()
            {
                return Err(RetainedEngineAccessError::StaleCheckpoint);
            }
        }
        if restart_seen && convergence_seen {
            Ok(())
        } else {
            Err(RetainedEngineAccessError::StaleCheckpoint)
        }
    }

    fn rehome_revision_suffix(
        &mut self,
        accepted_bytes: &[u8],
        new_bytes: &Arc<[u8]>,
        plan: RetainedEditorRevisionRehomePlan,
    ) -> Result<(), RetainedEngineAccessError> {
        let RetainedEditorRevisionRehomePlan {
            revision,
            old_start,
            old_end,
            new_end,
            restart,
            convergence,
            new_effect_prefix,
            new_artifact_prefix,
        } = plan;
        let accepted = std::mem::take(&mut self.entries);
        let mut retained = Vec::with_capacity(accepted.len());
        let mut after_restart = false;
        let mut adopting_suffix = false;
        let mut old_effect_prefix = 0;
        let mut old_artifact_prefix = 0;
        for mut entry in accepted {
            let identity = (
                entry.evidence.position,
                entry.evidence.boundary,
                entry.evidence.ordinal,
            );
            if identity == convergence {
                adopting_suffix = true;
                old_effect_prefix = entry.evidence.effect_prefix;
                old_artifact_prefix = entry.evidence.artifact_prefix;
            }
            if after_restart && !adopting_suffix {
                continue;
            }
            entry.evidence.revision = revision;
            if let Some(checkpoint) = entry.checkpoint.as_mut() {
                let _ = checkpoint
                    .rehome_command_editor_source(
                        accepted_bytes,
                        Arc::clone(new_bytes),
                        old_start,
                        old_end,
                        new_end,
                    )
                    .map_err(|_| RetainedEngineAccessError::StaleCheckpoint)?;
            }
            if adopting_suffix {
                entry.evidence.position =
                    map_revision_offset(entry.evidence.position, old_start, old_end, new_end)
                        .ok_or(RetainedEngineAccessError::StaleCheckpoint)?;
                entry.evidence.effect_prefix = new_effect_prefix.saturating_add(
                    entry
                        .evidence
                        .effect_prefix
                        .saturating_sub(old_effect_prefix),
                );
                entry.evidence.artifact_prefix = new_artifact_prefix.saturating_add(
                    entry
                        .evidence
                        .artifact_prefix
                        .saturating_sub(old_artifact_prefix),
                );
                if let Some(checkpoint) = entry.checkpoint.as_mut() {
                    checkpoint.rehome_output_coordinates(
                        entry.evidence.position,
                        entry.evidence.effect_prefix,
                        entry.evidence.artifact_prefix,
                    );
                }
            }
            retained.push(entry);
            after_restart |= identity == restart;
        }
        self.entries = retained;
        Ok(())
    }
}

fn map_revision_offset(
    old: usize,
    old_start: usize,
    old_end: usize,
    new_end: usize,
) -> Option<usize> {
    if old <= old_start {
        Some(old)
    } else if old >= old_end {
        new_end.checked_add(old.checked_sub(old_end)?)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tex_command::{CommandProfile, CommandState, RegisteredSourceKind, SourceRegistration};
    use tex_state::env::AssignmentScope;
    use tex_state::interner::InternerBudget;

    fn store() -> ReachabilityStore {
        ReachabilityStore::new(
            InternerBudget::new(65_536, 131_072, 16 * 1024 * 1024).expect("test budget"),
        )
    }

    fn capture(mut admitted: AdmittedEngineGeneration<'_>) -> RetainedCheckpointKey {
        let parked = admitted.command.take();
        let (checkpoint, control) = {
            let universe = admitted.universe();
            let mut control = parked.map_or_else(
                || crate::MainControl::tex82_initex(universe),
                |command| crate::MainControl::from_checkpoint_fork(command, crate::ModeNest::new()),
            );
            let checkpoint = control
                .capture_checkpoint(
                    crate::EngineBoundary::JobStart,
                    universe,
                    crate::ExecutionBudgetCounters::default(),
                )
                .expect("quiescent checkpoint");
            (checkpoint, control)
        };
        admitted
            .prepare_checkpoint_control(control)
            .expect("cold command owner parks");
        admitted.retain_checkpoint(checkpoint)
    }

    fn capture_count(
        mut admitted: AdmittedEngineGeneration<'_>,
        value: i32,
    ) -> RetainedCheckpointKey {
        admitted
            .universe()
            .assign_count(0, value, AssignmentScope::Global)
            .expect("baseline count");
        let (checkpoint, control) = {
            let universe = admitted.universe();
            let mut control = crate::MainControl::tex82_initex(universe);
            let checkpoint = control
                .capture_checkpoint(
                    crate::EngineBoundary::JobStart,
                    universe,
                    crate::ExecutionBudgetCounters {
                        committed_steps: 7,
                        cumulative_fuel: 11,
                    },
                )
                .expect("quiescent checkpoint");
            (checkpoint, control)
        };
        admitted
            .prepare_checkpoint_control(control)
            .expect("cold command owner parks");
        admitted.retain_checkpoint(checkpoint)
    }

    fn consume_fork(
        mut admitted: AdmittedEngineGeneration<'_>,
        replacement: i32,
        accept_modes: bool,
    ) -> (i32, RetainedCheckpointKey) {
        let mut control = admitted
            .take_checkpoint_control()
            .expect("fork owns typed main control");
        let before = admitted
            .universe()
            .command_context()
            .expect("command context")
            .count(0)
            .expect("count");
        admitted
            .universe()
            .assign_count(0, replacement, AssignmentScope::Global)
            .expect("candidate mutation");
        let checkpoint = control
            .capture_checkpoint(
                crate::EngineBoundary::JobStart,
                admitted.universe(),
                crate::ExecutionBudgetCounters::default(),
            )
            .expect("candidate checkpoint");
        admitted
            .prepare_checkpoint_control(control)
            .expect("candidate command owner parks");
        let _ = accept_modes;
        (before, admitted.retain_checkpoint(checkpoint))
    }

    fn read_count(admitted: AdmittedEngineGeneration<'_>) -> i32 {
        admitted
            .universe
            .command_context()
            .expect("command context")
            .count(0)
            .expect("count")
    }

    fn capture_resource_input(mut admitted: AdmittedEngineGeneration<'_>) -> RetainedCheckpointKey {
        admitted
            .universe()
            .assign_count(0, 3, AssignmentScope::Global)
            .expect("accepted baseline count");
        let mut control = crate::MainControl::tex82_initex(admitted.universe());
        control
            .register_root_source(SourceRegistration::new(
                RegisteredSourceKind::Generated,
                std::sync::Arc::<[u8]>::from(&b"\\count0=7 \\input child\\end"[..]),
            ))
            .expect("root source");
        let checkpoint = control
            .capture_checkpoint(
                crate::EngineBoundary::JobStart,
                admitted.universe(),
                crate::ExecutionBudgetCounters::default(),
            )
            .expect("resource checkpoint");
        admitted
            .prepare_checkpoint_control(control)
            .expect("resource command owner parks");
        admitted.retain_checkpoint(checkpoint)
    }

    fn begin_resource_attempt(mut admitted: AdmittedEngineGeneration<'_>) -> RetainedCheckpointKey {
        let mut control = admitted
            .take_checkpoint_control()
            .expect("fork owns typed main control");
        let checkpoint = control
            .capture_checkpoint(
                crate::EngineBoundary::JobStart,
                admitted.universe(),
                crate::ExecutionBudgetCounters::default(),
            )
            .expect("candidate replay checkpoint");
        let checkpoint = admitted.retain_checkpoint(checkpoint);
        let step = control
            .advance_episode(admitted.universe())
            .expect("resource need");
        assert_eq!(
            step,
            crate::StepResult::Suspended(crate::ResourceNeed::Input {
                name: "child.tex".to_owned(),
                original_name: "child".to_owned(),
            })
        );
        assert!(matches!(
            control.advance_episode(admitted.universe()),
            Err(crate::ExecError::ResourceReplayRequired)
        ));
        control.cancel_external_attempt_for_checkpoint_settlement(admitted.universe());
        admitted
            .prepare_checkpoint_control(control)
            .expect("invalidated control settles before replay");
        checkpoint
    }

    #[test]
    fn checkpoint_keys_are_owner_relative_across_live_generations() {
        let store = store();
        let mut first = RetainedEngineGeneration::new(&store, World::default()).expect("first");
        let key = first.with_admitted(capture).expect("capture");
        assert_eq!(
            first.with_admitted(|admitted| admitted
                .checkpoint(&key)
                .map(crate::EngineCheckpoint::boundary)),
            Ok(Ok(crate::EngineBoundary::JobStart))
        );

        let mut second = RetainedEngineGeneration::new(&store, World::default()).expect("second");
        assert!(first.same_store(&second));
        assert_eq!(
            second.with_admitted(|admitted| admitted
                .checkpoint(&key)
                .map(crate::EngineCheckpoint::boundary)),
            Ok(Err(RetainedEngineAccessError::ForeignGeneration))
        );
    }

    #[test]
    fn retained_checkpoint_fork_rejects_and_reuses_the_current_slot() {
        let store = store();
        let mut accepted =
            RetainedEngineGeneration::new(&store, World::default()).expect("accepted");
        let checkpoint = accepted
            .with_admitted(|admitted| capture_count(admitted, 41))
            .expect("checkpoint");
        let accepted_witness = accepted.witness();

        let occupied =
            RetainedEngineGeneration::new(&store, World::default()).expect("occupied current slot");
        assert!(matches!(
            accepted.fork_checkpoint(&checkpoint),
            Err(RetainedEngineForkError::SlotsExhausted)
        ));
        assert_eq!(accepted.with_admitted(read_count), Ok(41));
        drop(occupied);

        let (mut rejected, counters) = accepted
            .fork_checkpoint(&checkpoint)
            .expect("first candidate fork");
        assert_eq!(counters.committed_steps, 7);
        assert_eq!(counters.cumulative_fuel, 11);
        let (before, _rejected_checkpoint) = rejected
            .with_admitted(|admitted| consume_fork(admitted, 99, false))
            .expect("candidate admission");
        assert_eq!(before, 41);
        drop(rejected);
        assert_eq!(
            accepted
                .with_admitted(read_count)
                .expect("accepted admission"),
            41,
            "candidate rejection leaves the accepted state unchanged"
        );

        let (mut accepted_candidate, _) = accepted
            .fork_checkpoint(&checkpoint)
            .expect("reused current slot");
        let (before, replacement_checkpoint) = accepted_candidate
            .with_admitted(|admitted| consume_fork(admitted, 52, true))
            .expect("candidate admission");
        assert_eq!(before, 41);
        accepted_candidate
            .park_control()
            .expect("park accepted candidate");
        accepted.retire().expect("old prior retires");
        assert!(!accepted_witness.is_live());
        assert_eq!(
            accepted_candidate
                .with_admitted(read_count)
                .expect("replacement admission"),
            52,
            "the accepted replacement survives old-prior retirement"
        );

        let (mut prefix_restart, _) = accepted_candidate
            .fork_checkpoint(&checkpoint)
            .expect("unchanged prefix checkpoint survives acceptance");
        let (before, _checkpoint) = prefix_restart
            .with_admitted(|admitted| consume_fork(admitted, 61, false))
            .expect("prefix restart admission");
        assert_eq!(before, 41);
        drop(prefix_restart);
        assert_eq!(accepted_candidate.with_admitted(read_count), Ok(52));

        let (mut restarted, _) = accepted_candidate
            .fork_checkpoint(&replacement_checkpoint)
            .expect("later accepted restart");
        let (before, _checkpoint) = restarted
            .with_admitted(|admitted| consume_fork(admitted, 73, false))
            .expect("restart admission");
        assert_eq!(before, 52);
        drop(restarted);
        assert_eq!(accepted_candidate.with_admitted(read_count), Ok(52));
    }

    #[test]
    fn loaded_format_checkpoint_forks_the_first_document_without_retaining_the_image() {
        let image = crate::test_harness::with_tex82_universe(|universe| {
            universe
                .assign_count(0, 314, AssignmentScope::Global)
                .expect("format count");
            universe.capture_format_image().expect("format image")
        });
        let store = store();
        let mut accepted = RetainedEngineGeneration::from_format(&store, World::memory(), image)
            .expect("loaded format generation");
        let checkpoint = accepted
            .with_admitted(|mut admitted| {
                let mut control = crate::MainControl::with_profile(CommandProfile::TEX82);
                let checkpoint = control
                    .capture_checkpoint(
                        crate::EngineBoundary::JobStart,
                        admitted.universe(),
                        crate::ExecutionBudgetCounters::default(),
                    )
                    .expect("loaded format checkpoint");
                admitted
                    .prepare_checkpoint_control(control)
                    .expect("loaded command owner parks");
                admitted.retain_checkpoint(checkpoint)
            })
            .expect("format checkpoint admission");
        let (mut current, _) = accepted
            .fork_checkpoint(&checkpoint)
            .expect("first document fork");
        let (before, _checkpoint) = current
            .with_admitted(|admitted| consume_fork(admitted, 271, false))
            .expect("first document admission");
        assert_eq!(before, 314);
        drop(current);
        assert_eq!(accepted.with_admitted(read_count), Ok(314));
    }

    #[test]
    fn forked_candidate_replays_from_a_full_checkpoint_after_resource_need() {
        let store = store();
        let mut accepted =
            RetainedEngineGeneration::new(&store, World::memory()).expect("accepted generation");
        let checkpoint = accepted
            .with_admitted(capture_resource_input)
            .expect("resource checkpoint admission");
        let (mut current, _) = accepted
            .fork_checkpoint(&checkpoint)
            .expect("resource candidate fork");
        let replay_checkpoint = current
            .with_admitted(begin_resource_attempt)
            .expect("resource attempt admission");
        let replayed = current
            .with_admitted(|mut admitted| {
                let command = admitted
                    .command
                    .take()
                    .expect("settled candidate command is available for fresh replay control");
                let checkpoint = admitted
                    .boundaries
                    .get(&replay_checkpoint)
                    .expect("candidate replay checkpoint survives the attempt");
                let ledger = &mut *admitted.ledger;
                let universe = &mut *admitted.universe;
                let mut control =
                    crate::MainControl::from_checkpoint_fork(command, crate::ModeNest::new());
                control
                    .restore_checkpoint_after_replay(checkpoint, universe, ledger)
                    .expect("full aggregate checkpoint restores");
                control.reset_checkpoint_replay_runtime(checkpoint.boundary());
                control.capabilities_mut().register_input(
                    "child.tex",
                    SourceRegistration::new(
                        RegisteredSourceKind::Generated,
                        std::sync::Arc::<[u8]>::from(&b""[..]),
                    ),
                );
                let mut result = None;
                for _ in 0..8 {
                    let step = control.advance_episode(universe).expect("resource replay");
                    if step == crate::StepResult::Progress(crate::MainControlStep::End) {
                        result = Some(step);
                        break;
                    }
                }
                let result = result.expect("fulfilled resource input reaches terminal step");
                admitted
                    .prepare_checkpoint_control(control)
                    .expect("replayed control parks");
                result
            })
            .expect("full-checkpoint replay admission");
        assert_eq!(
            replayed,
            crate::StepResult::Progress(crate::MainControlStep::End)
        );

        current.park_control().expect("park accepted candidate");
        accepted.retire().expect("accept current generation");
        assert_eq!(
            current.with_admitted(read_count),
            Ok(7),
            "replay starts from the checkpoint and applies the complete root command",
        );
    }

    #[test]
    fn dropping_a_resource_attempt_returns_the_attempt_before_reforking() {
        let store = store();
        let mut accepted =
            RetainedEngineGeneration::new(&store, World::memory()).expect("accepted generation");
        let checkpoint = accepted
            .with_admitted(capture_resource_input)
            .expect("resource checkpoint admission");
        let (mut current, _) = accepted
            .fork_checkpoint(&checkpoint)
            .expect("first resource candidate fork");
        let _replay_checkpoint = current
            .with_admitted(begin_resource_attempt)
            .expect("first resource attempt admission");

        drop(current);
        assert_eq!(
            accepted.with_admitted(read_count),
            Ok(3),
            "discarding the invalidated candidate leaves the accepted generation unchanged",
        );

        let (mut retry, _) = accepted
            .fork_checkpoint(&checkpoint)
            .expect("rejection returned the command and state owners");
        let _replay_checkpoint = retry
            .with_admitted(begin_resource_attempt)
            .expect("retry resource attempt does not nest the discarded candidate");
        drop(retry);
    }

    #[test]
    fn releasing_a_restart_root_preserves_earlier_boundary_evidence() {
        let store = store();
        let mut generation =
            RetainedEngineGeneration::new(&store, World::default()).expect("generation");
        let survivor = generation.with_admitted(capture).expect("survivor");
        let stale = generation
            .with_admitted(capture)
            .expect("discarded checkpoint");

        generation
            .with_admitted(|mut admitted| {
                let (_universe, _ledger, mut checkpoints) = admitted.parts();
                checkpoints.release(stale).map(drop)
            })
            .expect("generation admission")
            .expect("release later restart root");
        assert_eq!(
            generation.with_admitted(|admitted| admitted
                .checkpoint(&survivor)
                .map(crate::EngineCheckpoint::boundary)),
            Ok(Ok(crate::EngineBoundary::JobStart))
        );
    }

    #[test]
    fn surviving_checkpoint_restarts_identically_after_newer_root_pruning() {
        let store = store();
        let mut generation =
            RetainedEngineGeneration::new(&store, World::default()).expect("generation");
        let (survivor, discarded, mut command, mut modes) = generation
            .with_admitted(|mut admitted| {
                let mut command = CommandState::default();
                let mut modes = crate::ModeNest::new();
                let first = {
                    let universe = admitted.universe();
                    universe
                        .assign_count(0, 10, AssignmentScope::Global)
                        .expect("baseline count");
                    crate::EngineCheckpoint::capture_checkpoint(
                        crate::checkpoint::CheckpointEligibility::job_start(),
                        &mut command,
                        &mut modes,
                        universe,
                        crate::ExecutionBudgetCounters::default(),
                    )
                    .expect("first checkpoint")
                };
                let first = admitted.retain_checkpoint(first);
                let second = {
                    let universe = admitted.universe();
                    universe
                        .assign_count(0, 20, AssignmentScope::Global)
                        .expect("later count");
                    crate::EngineCheckpoint::capture_checkpoint(
                        crate::checkpoint::CheckpointEligibility::named(
                            crate::EngineBoundary::OuterParagraphEnd,
                        ),
                        &mut command,
                        &mut modes,
                        universe,
                        crate::ExecutionBudgetCounters::default(),
                    )
                    .expect("second checkpoint")
                };
                let second = admitted.retain_checkpoint(second);
                (first, second, command, modes)
            })
            .expect("checkpoint pair");

        generation
            .with_admitted(|mut admitted| {
                let (_universe, _ledger, mut checkpoints) = admitted.parts();
                checkpoints.release(discarded).map(drop)
            })
            .expect("generation admission")
            .expect("release newer restart root");
        assert_eq!(
            generation.with_admitted(|admitted| {
                let checkpoint = admitted
                    .boundaries
                    .get(&survivor)
                    .expect("surviving checkpoint");
                checkpoint
                    .restore_state(&mut command, &mut modes, admitted.universe)
                    .expect("surviving checkpoint restores");
                admitted
                    .universe
                    .command_context()
                    .expect("command context")
                    .count(0)
                    .expect("restored count")
            }),
            Ok(10)
        );
    }

    #[test]
    fn boundary_lane_indexes_evidence_only_fallbacks_and_settles_forks() {
        crate::test_harness::with_nonstop_universe(|universe| {
            let mut command = CommandState::default();
            let mut modes = crate::ModeNest::new();
            let mut lane = BoundaryLane::default();
            let job = crate::EngineCheckpoint::capture_checkpoint(
                crate::checkpoint::CheckpointEligibility::job_start(),
                &mut command,
                &mut modes,
                universe,
                crate::ExecutionBudgetCounters::default(),
            )
            .expect("job-start checkpoint");
            let job = lane.append(
                job,
                RetainedBoundaryEvidence::new(1, 0, crate::EngineBoundary::JobStart, 0, 0, 0, None),
            );

            for ordinal in 1..=128 {
                lane.append_evidence(RetainedBoundaryEvidence::new(
                    1,
                    1,
                    crate::EngineBoundary::OuterParagraphEnd,
                    ordinal,
                    ordinal as usize,
                    ordinal as usize,
                    None,
                ));
            }
            assert_eq!(lane.entries.len(), 129);
            let (fallback, evidence) = lane
                .select(Some((1, crate::EngineBoundary::OuterParagraphEnd, 128)))
                .expect("completion evidence falls back to its restart");
            assert_eq!(fallback, job);
            assert_eq!(evidence.boundary(), crate::EngineBoundary::JobStart);

            let mut forked = lane.fork_at(&job).expect("fork at job");
            let replacement = crate::EngineCheckpoint::capture_checkpoint(
                crate::checkpoint::CheckpointEligibility::named(
                    crate::EngineBoundary::OuterParagraphEnd,
                ),
                &mut command,
                &mut modes,
                universe,
                crate::ExecutionBudgetCounters::default(),
            )
            .expect("replacement checkpoint");
            let replacement = forked.append(
                replacement,
                RetainedBoundaryEvidence::new(
                    2,
                    2,
                    crate::EngineBoundary::OuterParagraphEnd,
                    0,
                    0,
                    0,
                    None,
                ),
            );
            forked.clear_prior_suffix();
            assert!(forked.get(&job).is_ok());
            assert!(forked.get(&replacement).is_ok());
            assert_eq!(forked.entries.len(), 2);

            let mut rejected = forked.fork_at(&job).expect("second fork at job");
            rejected.append_evidence(RetainedBoundaryEvidence::new(
                3,
                3,
                crate::EngineBoundary::OuterParagraphEnd,
                0,
                0,
                0,
                None,
            ));
            drop(rejected);
            assert!(forked.get(&job).is_ok());
            assert!(forked.get(&replacement).is_ok());
            assert_eq!(forked.entries.len(), 2);
        });
    }
}
