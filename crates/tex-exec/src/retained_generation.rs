//! Retained executor generations, session reachability store, and checkpoint keys.

use std::cell::RefCell;
use std::collections::VecDeque;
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
    boundaries: Option<BoundaryLane>,
    command: Option<tex_command::CommandState>,
    control: Option<crate::MainControl>,
    ledger: Option<crate::OutputLedger>,
}

impl PhysicalEngineGeneration {
    fn new(universe: Universe) -> Self {
        Self {
            universe,
            boundaries: Some(BoundaryLane::default()),
            command: None,
            control: None,
            ledger: Some(crate::OutputLedger::new()),
        }
    }
}

#[derive(Default)]
struct ReachabilitySlot {
    serial: u64,
    generation: Option<PhysicalEngineGeneration>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct ReachabilityGenerationKey {
    slot: usize,
    serial: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CandidateTransactionOrigin {
    Forked,
    Independent,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CandidateTransactionPhase {
    CandidateLive,
    DestinationAcceptCommitted,
    DestinationRejectReturned,
}

#[derive(Clone, Copy)]
struct CandidateTransactionSlots {
    source: ReachabilityGenerationKey,
    candidate: ReachabilityGenerationKey,
    origin: CandidateTransactionOrigin,
    phase: CandidateTransactionPhase,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ReachabilityStoreError {
    GenerationSlotsExhausted,
    GenerationIdentityExhausted,
    StaleGeneration,
    CandidateTransactionActive,
    CandidateTransactionMismatch,
}

struct ReachabilityStorage {
    next_serial: u64,
    slots: [ReachabilitySlot; RETAINED_GENERATION_SLOTS],
    candidate_transaction: Option<CandidateTransactionSlots>,
}

/// Coarse owner of the two-slot prior/current reachability domain and shared
/// session interning epoch.
#[derive(Clone)]
pub struct ReachabilityStore {
    epoch: SessionInternerEpoch,
    storage: Rc<RefCell<ReachabilityStorage>>,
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
            storage: Rc::new(RefCell::new(ReachabilityStorage {
                next_serial: 1,
                slots: std::array::from_fn(|_| ReachabilitySlot::default()),
                candidate_transaction: None,
            })),
        }
    }

    #[must_use]
    pub fn new_for_profile(profile: EngineCapacityProfile) -> Self {
        Self {
            epoch: SessionInternerEpoch::new_for_profile(profile),
            storage: Rc::new(RefCell::new(ReachabilityStorage {
                next_serial: 1,
                slots: std::array::from_fn(|_| ReachabilitySlot::default()),
                candidate_transaction: None,
            })),
        }
    }

    /// Whether two coarse owners name the same physical reachability domain.
    #[must_use]
    pub fn same_store(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.storage, &other.storage)
    }

    /// Number of occupied prior/current slots.
    #[must_use]
    pub fn live_generation_count(&self) -> usize {
        self.storage
            .borrow()
            .slots
            .iter()
            .filter(|slot| slot.generation.is_some())
            .count()
    }

    fn generation_has_candidate_transaction(&self, key: ReachabilityGenerationKey) -> bool {
        self.storage
            .borrow()
            .candidate_transaction
            .is_some_and(|transaction| transaction.source == key)
    }

    fn generation_is_candidate(&self, key: ReachabilityGenerationKey) -> bool {
        self.storage
            .borrow()
            .candidate_transaction
            .is_some_and(|transaction| transaction.candidate == key)
    }

    fn generation_is_independent_candidate(&self, key: ReachabilityGenerationKey) -> bool {
        self.storage
            .borrow()
            .candidate_transaction
            .is_some_and(|transaction| {
                transaction.candidate == key
                    && transaction.origin == CandidateTransactionOrigin::Independent
            })
    }

    fn preflight_generation_insert(&self) -> Result<(), ReachabilityStoreError> {
        let storage = self.storage.borrow();
        if storage.slots.iter().all(|slot| slot.generation.is_some()) {
            return Err(ReachabilityStoreError::GenerationSlotsExhausted);
        }
        if storage.next_serial == u64::MAX {
            return Err(ReachabilityStoreError::GenerationIdentityExhausted);
        }
        Ok(())
    }

    fn insert_generation(
        &self,
        generation: PhysicalEngineGeneration,
    ) -> Result<ReachabilityGenerationKey, ReachabilityStoreError> {
        let mut storage = self.storage.borrow_mut();
        let slot = storage
            .slots
            .iter()
            .position(|slot| slot.generation.is_none())
            .ok_or(ReachabilityStoreError::GenerationSlotsExhausted)?;
        let serial = storage.next_serial;
        storage.next_serial = serial
            .checked_add(1)
            .ok_or(ReachabilityStoreError::GenerationIdentityExhausted)?;
        storage.slots[slot] = ReachabilitySlot {
            serial,
            generation: Some(generation),
        };
        Ok(ReachabilityGenerationKey { slot, serial })
    }

    fn insert_candidate_generation(
        &self,
        source: ReachabilityGenerationKey,
        origin: CandidateTransactionOrigin,
        generation: PhysicalEngineGeneration,
    ) -> Result<ReachabilityGenerationKey, ReachabilityStoreError> {
        let candidate = self.insert_generation(generation)?;
        let mut storage = self.storage.borrow_mut();
        assert!(storage.candidate_transaction.is_none());
        storage.candidate_transaction = Some(CandidateTransactionSlots {
            source,
            candidate,
            origin,
            phase: CandidateTransactionPhase::CandidateLive,
        });
        Ok(candidate)
    }

    fn with_generation_mut<R>(
        &self,
        key: ReachabilityGenerationKey,
        operation: impl FnOnce(&mut PhysicalEngineGeneration) -> R,
    ) -> Result<R, ReachabilityStoreError> {
        let mut storage = self.storage.borrow_mut();
        if storage
            .candidate_transaction
            .is_some_and(|transaction| transaction.source == key)
        {
            return Err(ReachabilityStoreError::CandidateTransactionActive);
        }
        let slot = storage
            .slots
            .get_mut(key.slot)
            .filter(|slot| slot.serial == key.serial)
            .ok_or(ReachabilityStoreError::StaleGeneration)?;
        let generation = slot
            .generation
            .as_mut()
            .ok_or(ReachabilityStoreError::StaleGeneration)?;
        Ok(operation(generation))
    }

    fn take_generation(
        &self,
        key: ReachabilityGenerationKey,
    ) -> Result<PhysicalEngineGeneration, ReachabilityStoreError> {
        let mut storage = self.storage.borrow_mut();
        if storage
            .candidate_transaction
            .is_some_and(|transaction| transaction.source == key || transaction.candidate == key)
        {
            return Err(ReachabilityStoreError::CandidateTransactionActive);
        }
        let slot = storage
            .slots
            .get_mut(key.slot)
            .filter(|slot| slot.serial == key.serial)
            .ok_or(ReachabilityStoreError::StaleGeneration)?;
        slot.generation
            .take()
            .ok_or(ReachabilityStoreError::StaleGeneration)
    }

    fn prepare_candidate_accept(
        &self,
        source_key: ReachabilityGenerationKey,
        candidate_key: ReachabilityGenerationKey,
    ) -> Result<(), ReachabilityStoreError> {
        let mut storage = self.storage.borrow_mut();
        let mut transaction = storage
            .candidate_transaction
            .filter(|transaction| {
                transaction.source == source_key && transaction.candidate == candidate_key
            })
            .ok_or(ReachabilityStoreError::CandidateTransactionMismatch)?;
        if transaction.phase != CandidateTransactionPhase::CandidateLive {
            return Err(ReachabilityStoreError::CandidateTransactionMismatch);
        }
        if transaction.origin == CandidateTransactionOrigin::Forked {
            let [source, candidate] = two_slots_mut(
                &mut storage.slots,
                transaction.source.slot,
                transaction.candidate.slot,
            );
            let source = source
                .generation
                .as_mut()
                .ok_or(ReachabilityStoreError::StaleGeneration)?;
            let candidate = candidate
                .generation
                .as_mut()
                .ok_or(ReachabilityStoreError::StaleGeneration)?;
            settle_candidate_accept(source, candidate);
        }
        transaction.phase = CandidateTransactionPhase::DestinationAcceptCommitted;
        storage.candidate_transaction = Some(transaction);
        Ok(())
    }

    fn finish_candidate_accept(
        &self,
        source_key: ReachabilityGenerationKey,
        candidate_key: ReachabilityGenerationKey,
    ) -> Result<(), ReachabilityStoreError> {
        let mut storage = self.storage.borrow_mut();
        let transaction = storage
            .candidate_transaction
            .filter(|transaction| {
                transaction.source == source_key && transaction.candidate == candidate_key
            })
            .ok_or(ReachabilityStoreError::CandidateTransactionMismatch)?;
        if transaction.phase != CandidateTransactionPhase::DestinationAcceptCommitted {
            return Err(ReachabilityStoreError::CandidateTransactionMismatch);
        }
        storage.candidate_transaction = None;
        Ok(())
    }

    fn prepare_candidate_reject(
        &self,
        candidate_key: ReachabilityGenerationKey,
    ) -> Result<(), ReachabilityStoreError> {
        let mut storage = self.storage.borrow_mut();
        let mut transaction = storage
            .candidate_transaction
            .filter(|transaction| transaction.candidate == candidate_key)
            .ok_or(ReachabilityStoreError::CandidateTransactionMismatch)?;
        if transaction.phase != CandidateTransactionPhase::CandidateLive {
            return Err(ReachabilityStoreError::CandidateTransactionMismatch);
        }
        if transaction.origin == CandidateTransactionOrigin::Forked {
            let [source, candidate] = two_slots_mut(
                &mut storage.slots,
                transaction.source.slot,
                transaction.candidate.slot,
            );
            let source = source
                .generation
                .as_mut()
                .ok_or(ReachabilityStoreError::StaleGeneration)?;
            let candidate = candidate
                .generation
                .as_mut()
                .ok_or(ReachabilityStoreError::StaleGeneration)?;
            settle_candidate_reject(source, candidate);
        }
        transaction.phase = CandidateTransactionPhase::DestinationRejectReturned;
        storage.candidate_transaction = Some(transaction);
        Ok(())
    }

    fn finish_candidate_reject(
        &self,
        candidate_key: ReachabilityGenerationKey,
    ) -> Result<(), ReachabilityStoreError> {
        let mut storage = self.storage.borrow_mut();
        let transaction = storage
            .candidate_transaction
            .filter(|transaction| transaction.candidate == candidate_key)
            .ok_or(ReachabilityStoreError::CandidateTransactionMismatch)?;
        if transaction.phase != CandidateTransactionPhase::DestinationRejectReturned {
            return Err(ReachabilityStoreError::CandidateTransactionMismatch);
        }
        storage.candidate_transaction = None;
        Ok(())
    }

    fn drop_generation(&self, key: ReachabilityGenerationKey) {
        let transaction = self.storage.borrow().candidate_transaction;
        if let Some(transaction) = transaction {
            if transaction.phase == CandidateTransactionPhase::CandidateLive {
                let _ = self.prepare_candidate_reject(transaction.candidate);
            }
            let _ = self.finish_candidate_reject(transaction.candidate);
        }
        let _ = self.take_generation(key);
    }
}

fn two_slots_mut<T>(slots: &mut [T; 2], first: usize, second: usize) -> [&mut T; 2] {
    assert_ne!(first, second);
    if first < second {
        let (left, right) = slots.split_at_mut(second);
        [&mut left[first], &mut right[0]]
    } else {
        let (left, right) = slots.split_at_mut(first);
        [&mut right[0], &mut left[second]]
    }
}

fn settle_candidate_accept(
    source: &mut PhysicalEngineGeneration,
    candidate: &mut PhysicalEngineGeneration,
) {
    let deferred_releases = candidate
        .boundaries
        .as_mut()
        .expect("candidate owns its boundary lane")
        .take_deferred_releases();
    if let Some(mut command) = candidate.command.take() {
        command.accept_checkpoint_candidate();
        for release in deferred_releases {
            release.apply_to_command(&mut command, &mut candidate.universe);
        }
        candidate.command = Some(command);
    } else {
        let mut control = candidate
            .control
            .take()
            .expect("candidate owns live control or parked command")
            .into_accepted_checkpoint_candidate();
        for release in deferred_releases {
            release.apply(&mut control, &mut candidate.universe);
        }
        candidate.control = Some(control);
    }
    candidate
        .boundaries
        .as_mut()
        .expect("candidate owns its boundary lane")
        .accept();
    candidate
        .ledger
        .as_mut()
        .expect("candidate owns its output ledger")
        .accept_checkpoint_candidate();
    source.universe.release_superseded_core();
}

fn settle_candidate_reject(
    source: &mut PhysicalEngineGeneration,
    candidate: &mut PhysicalEngineGeneration,
) {
    let deferred_releases = candidate
        .boundaries
        .as_mut()
        .expect("candidate owns its boundary lane")
        .take_deferred_releases();
    drop(deferred_releases);
    let command = if let Some(mut command) = candidate.command.take() {
        command.reject_checkpoint_candidate();
        command
    } else {
        candidate
            .control
            .take()
            .expect("candidate owns live control or parked command")
            .into_rejected_checkpoint_command_with_state(&candidate.universe)
    };
    candidate
        .boundaries
        .as_mut()
        .expect("candidate owns its boundary lane")
        .reject();
    candidate
        .ledger
        .as_mut()
        .expect("candidate owns its output ledger")
        .reject_checkpoint_candidate();
    source.boundaries = candidate.boundaries.take();
    source.command = Some(command);
    source.ledger = candidate.ledger.take();
    source
        .universe
        .reject_checkpoint_candidate(&mut candidate.universe);
}

fn map_store_construction_error(error: ReachabilityStoreError) -> SessionEpochError {
    match error {
        ReachabilityStoreError::GenerationSlotsExhausted => {
            SessionEpochError::GenerationSlotsExhausted
        }
        ReachabilityStoreError::GenerationIdentityExhausted
        | ReachabilityStoreError::StaleGeneration
        | ReachabilityStoreError::CandidateTransactionActive
        | ReachabilityStoreError::CandidateTransactionMismatch => SessionEpochError::Retired,
    }
}

/// Admitted mutable borrow of one retained executor generation.
pub struct AdmittedEngineGeneration<'a> {
    universe: &'a mut Universe,
    boundaries: &'a mut Option<BoundaryLane>,
    command: &'a mut Option<tex_command::CommandState>,
    control: &'a mut Option<crate::MainControl>,
    ledger: &'a mut Option<crate::OutputLedger>,
}

/// Temporarily detached `MainControl` guard for one admitted candidate episode.
#[doc(hidden)]
pub struct AttachedCheckpointControl<'a> {
    universe: &'a mut Universe,
    boundaries: &'a mut Option<BoundaryLane>,
    command: &'a mut Option<tex_command::CommandState>,
    control_slot: &'a mut Option<crate::MainControl>,
    ledger: &'a mut Option<crate::OutputLedger>,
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
        let checkpoint = self
            .boundaries
            .as_ref()
            .ok_or(RetainedEngineAccessError::StaleAttachment)?
            .get(key)?;
        if checkpoint.output_ledger_checkpoint().is_none() {
            return Err(RetainedEngineAccessError::StaleCheckpoint);
        }
        let ledger = self
            .ledger
            .as_mut()
            .ok_or(RetainedEngineAccessError::StaleAttachment)?;
        let control = self
            .control
            .as_mut()
            .ok_or(RetainedEngineAccessError::StaleAttachment)?;
        if control
            .restore_checkpoint_after_replay(checkpoint, self.universe, ledger)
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
            self.ledger
                .as_mut()
                .expect("the admitted generation owns its output ledger"),
            RetainedCheckpointStore {
                boundaries: self
                    .boundaries
                    .as_mut()
                    .expect("the admitted generation owns its boundary lane"),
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
            self.ledger
                .as_mut()
                .expect("the admitted generation owns its output ledger"),
            RetainedCheckpointStore {
                boundaries: self
                    .boundaries
                    .as_mut()
                    .expect("the admitted generation owns its boundary lane"),
            },
            self.control
                .as_mut()
                .expect("the attached episode owns main control"),
        )
    }

    pub fn park(mut self) {
        self.restore();
    }

    /// Consumes a rooted live episode into the production aggregate
    /// settlement shape.
    pub fn prepare_live_settlement(
        mut self,
    ) -> Result<crate::PreparedCheckpointControl, RetainedEngineAccessError> {
        if self.command.is_some() {
            return Err(RetainedEngineAccessError::LiveAttachment);
        }
        self.control
            .as_mut()
            .expect("the attached episode owns main control")
            .cancel_external_attempt_for_checkpoint_settlement(self.universe);
        let control = self
            .control
            .take()
            .expect("the attached episode owns main control");
        let (command, prepared) = control.into_checkpoint_candidate_parts();
        *self.command = Some(command);
        Ok(prepared)
    }

    /// Consumes an independently materialized JobStart episode into its
    /// command-only parked shape.
    pub fn park_independent_settlement(mut self) -> Result<(), RetainedEngineAccessError> {
        if self.command.is_some() {
            return Err(RetainedEngineAccessError::LiveAttachment);
        }
        let control = self
            .control
            .take()
            .expect("the attached episode owns main control");
        *self.command = Some(control.into_independent_parked_command());
        Ok(())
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
            self.ledger
                .as_mut()
                .expect("the admitted generation owns its output ledger"),
            RetainedCheckpointStore {
                boundaries: self
                    .boundaries
                    .as_mut()
                    .expect("the admitted generation owns its boundary lane"),
            },
        )
    }

    pub fn retain_checkpoint(&mut self, checkpoint: EngineCheckpoint) -> RetainedCheckpointKey {
        let mut checkpoint = checkpoint;
        if !checkpoint.has_output_ledger() {
            let output = self
                .ledger
                .as_mut()
                .expect("the admitted generation owns its output ledger")
                .checkpoint();
            checkpoint.set_output_ledger(output);
        }
        let evidence = RetainedBoundaryEvidence::from_checkpoint(0, 0, &checkpoint);
        self.boundaries
            .as_mut()
            .expect("the admitted generation owns its boundary lane")
            .append(checkpoint, evidence)
    }

    pub fn checkpoint(
        &self,
        key: &RetainedCheckpointKey,
    ) -> Result<&EngineCheckpoint, RetainedEngineAccessError> {
        self.boundaries
            .as_ref()
            .ok_or(RetainedEngineAccessError::StaleAttachment)?
            .get(key)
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
            command: self.command,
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
            command: self.command,
            control_slot: self.control,
            ledger: self.ledger,
            control: None,
        })
    }

    /// Parks the sole quiescent command owner while returning the mode
    /// settlement receipt to the caller.
    pub fn prepare_checkpoint_control(
        &mut self,
        control: crate::MainControl,
    ) -> Result<crate::PreparedCheckpointControl, RetainedEngineAccessError> {
        if self.command.is_some() {
            return Err(RetainedEngineAccessError::LiveAttachment);
        }
        let (command, prepared) = control.into_checkpoint_candidate_parts();
        *self.command = Some(command);
        Ok(prepared)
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

    #[doc(hidden)]
    #[must_use]
    pub fn storage(&self) -> BoundaryLaneStorage {
        self.boundaries.storage()
    }
}

/// Fixed detached evidence stored in the same move-only cell as its optional
/// restart root.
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
#[derive(Debug)]
pub struct RetainedCheckpointKey {
    owner: u64,
    slot: u32,
    generation: u32,
    record: u64,
}

impl PartialEq for RetainedCheckpointKey {
    fn eq(&self, other: &Self) -> bool {
        self.owner == other.owner && self.slot == other.slot && self.generation == other.generation
    }
}

impl Eq for RetainedCheckpointKey {}

/// Mutation-free retained executor admission failure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RetainedEngineAccessError {
    CandidateTransactionActive,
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

/// Scalar evidence that optional named roots were released without touching
/// immutable rows in their shared generation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CheckpointPruningReceipt {
    released: usize,
    retained: usize,
    slots: usize,
}

/// Authoritative live/capacity gauges for the reusable retained-boundary row
/// pool.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct BoundaryLaneStorage {
    pub live_rows: usize,
    pub row_capacity: usize,
    pub live_restart_roots: usize,
    pub rows_released: u64,
    pub rows_reused: u64,
}

impl CheckpointPruningReceipt {
    #[must_use]
    pub const fn released(self) -> usize {
        self.released
    }

    #[must_use]
    pub const fn retained(self) -> usize {
        self.retained
    }

    /// Physical checkpoint slots retained for exact O(1) reuse.
    #[must_use]
    pub const fn slots(self) -> usize {
        self.slots
    }
}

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

/// Move-only handle to one retained revision generation stored in its
/// session's [`ReachabilityStore`].
pub struct RetainedEngineGeneration {
    store: ReachabilityStore,
    key: Option<ReachabilityGenerationKey>,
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
        let universe = Universe::new_in_epoch(&store.epoch, world)?;
        let key = store
            .insert_generation(PhysicalEngineGeneration::new(universe))
            .map_err(map_store_construction_error)?;
        Ok(Self {
            store,
            key: Some(key),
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
        let universe = Universe::from_format_in_epoch(
            &store.epoch,
            world,
            image,
            wants_page_node_semantic_identity,
        )?;
        let key = store
            .insert_generation(PhysicalEngineGeneration::new(universe))
            .map_err(|error| {
                FormatError::InvalidState(format!(
                    "reachability store rejected generation: {error:?}"
                ))
            })?;
        Ok(Self {
            store,
            key: Some(key),
            liveness: Arc::new(()),
        })
    }

    /// Materializes the session's frozen JobStart image into the sole current
    /// slot without rewinding or borrowing any owner from this accepted
    /// generation.
    #[doc(hidden)]
    pub fn materialize_job_start_candidate(
        &mut self,
        world: World,
        image: DetachedFormatImage,
        wants_page_node_semantic_identity: bool,
    ) -> Result<Self, FormatError> {
        self.store.preflight_generation_insert().map_err(|error| {
            FormatError::InvalidState(format!(
                "reachability store rejected JobStart candidate: {error:?}"
            ))
        })?;
        let universe = Universe::from_format_in_epoch(
            &self.store.epoch,
            world,
            image,
            wants_page_node_semantic_identity,
        )?;
        let source = self.key.expect("an accepted generation has a store slot");
        let key = self
            .store
            .insert_candidate_generation(
                source,
                CandidateTransactionOrigin::Independent,
                PhysicalEngineGeneration::new(universe),
            )
            .map_err(|error| {
                FormatError::InvalidState(format!(
                    "reachability store rejected JobStart candidate: {error:?}"
                ))
            })?;
        Ok(Self {
            store: self.store.clone(),
            key: Some(key),
            liveness: Arc::new(()),
        })
    }

    #[doc(hidden)]
    #[must_use]
    pub fn is_independent_job_start_candidate(&self) -> bool {
        self.key
            .is_some_and(|key| self.store.generation_is_independent_candidate(key))
    }

    pub fn with_admitted<R>(
        &mut self,
        operation: impl FnOnce(AdmittedEngineGeneration<'_>) -> R,
    ) -> Result<R, RetainedEngineAccessError> {
        let key = self.key.expect("a live generation has a store slot");
        if self.store.generation_has_candidate_transaction(key) {
            return Err(RetainedEngineAccessError::CandidateTransactionActive);
        }
        let epoch = self.store.epoch.clone();
        self.store
            .with_generation_mut(key, |physical| {
                let PhysicalEngineGeneration {
                    universe,
                    boundaries,
                    command,
                    control,
                    ledger,
                    ..
                } = physical;
                universe.with_session_epoch(&epoch, |universe| {
                    operation(AdmittedEngineGeneration {
                        universe,
                        boundaries,
                        command,
                        control,
                        ledger,
                    })
                })
            })
            .map_err(|_| RetainedEngineAccessError::CandidateTransactionActive)
    }

    /// Creates the sole current slot from one accepted named checkpoint.
    pub fn fork_checkpoint(
        &mut self,
        checkpoint: &RetainedCheckpointKey,
    ) -> Result<(Self, crate::ExecutionBudgetCounters), RetainedEngineForkError> {
        let source_key = self.key.expect("a live generation has a store slot");
        if self.store.generation_has_candidate_transaction(source_key) {
            return Err(RetainedEngineForkError::Access(
                RetainedEngineAccessError::CandidateTransactionActive,
            ));
        }
        self.store
            .preflight_generation_insert()
            .map_err(|error| match error {
                ReachabilityStoreError::GenerationSlotsExhausted => {
                    RetainedEngineForkError::SlotsExhausted
                }
                ReachabilityStoreError::GenerationIdentityExhausted => {
                    RetainedEngineForkError::IdentityExhausted
                }
                ReachabilityStoreError::StaleGeneration
                | ReachabilityStoreError::CandidateTransactionActive
                | ReachabilityStoreError::CandidateTransactionMismatch => {
                    unreachable!("generation insertion preflight reports only capacity")
                }
            })?;
        let (candidate, budget_counters) = self
            .store
            .with_generation_mut(source_key, |source| {
                if source.control.is_some() {
                    return Err(RetainedEngineForkError::Access(
                        RetainedEngineAccessError::LiveAttachment,
                    ));
                }
                let boundaries =
                    source
                        .boundaries
                        .as_ref()
                        .ok_or(RetainedEngineForkError::Access(
                            RetainedEngineAccessError::StaleAttachment,
                        ))?;
                if !boundaries.can_begin(checkpoint) {
                    return Err(RetainedEngineForkError::Access(
                        RetainedEngineAccessError::StaleCheckpoint,
                    ));
                }
                let retained = boundaries
                    .get(checkpoint)
                    .map_err(RetainedEngineForkError::Access)?;
                let budget_counters = retained.budget_counters();
                let mut ledger = source
                    .ledger
                    .take()
                    .expect("the accepted generation owns its output ledger");
                let (universe, control) = match retained.fork_state(
                    &mut source.universe,
                    &mut source.command,
                    &mut ledger,
                ) {
                    Ok(restored) => restored,
                    Err(error) => {
                        source.ledger = Some(ledger);
                        return Err(RetainedEngineForkError::Restore(error));
                    }
                };
                let mut boundaries = source
                    .boundaries
                    .take()
                    .expect("validated accepted generation owns its boundary lane");
                boundaries.begin(checkpoint);
                Ok((
                    PhysicalEngineGeneration {
                        universe,
                        boundaries: Some(boundaries),
                        command: None,
                        control: Some(control),
                        ledger: Some(ledger),
                    },
                    budget_counters,
                ))
            })
            .expect("a live retained generation keeps its store slot")?;
        let candidate_key = self
            .store
            .insert_candidate_generation(source_key, CandidateTransactionOrigin::Forked, candidate)
            .map_err(|error| match error {
                ReachabilityStoreError::GenerationSlotsExhausted => {
                    RetainedEngineForkError::SlotsExhausted
                }
                ReachabilityStoreError::GenerationIdentityExhausted => {
                    RetainedEngineForkError::IdentityExhausted
                }
                ReachabilityStoreError::StaleGeneration
                | ReachabilityStoreError::CandidateTransactionActive
                | ReachabilityStoreError::CandidateTransactionMismatch => {
                    unreachable!("preflighted candidate insertion cannot fail")
                }
            })?;
        Ok((
            Self {
                store: self.store.clone(),
                key: Some(candidate_key),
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
                let boundaries = admitted
                    .boundaries
                    .as_ref()
                    .ok_or(RetainedEngineAccessError::StaleAttachment)?;
                let (key, evidence) = boundaries.select(selected)?;
                let retention = boundaries.get(&key)?.retention();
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
                let boundaries = admitted
                    .boundaries
                    .as_ref()
                    .ok_or(RetainedEngineAccessError::StaleAttachment)?;
                let Some((key, evidence)) = boundaries.latest_restart_at_or_before(position)?
                else {
                    return Ok(None);
                };
                let retention = boundaries.get(&key)?.retention();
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
        self.with_admitted(|admitted| {
            admitted
                .boundaries
                .as_mut()
                .ok_or(RetainedEngineAccessError::StaleAttachment)?
                .rehome_identical_revision(revision)
        })?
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
            let boundaries = admitted
                .boundaries
                .as_mut()
                .ok_or(RetainedEngineAccessError::StaleAttachment)?;
            boundaries.validate_revision_rehome(plan)?;
            let _ = command
                .rehome_generated_editor_source(
                    accepted,
                    Arc::clone(&bytes),
                    plan.old_start,
                    plan.old_end,
                    plan.new_end,
                )
                .map_err(|_| RetainedEngineAccessError::StaleCheckpoint)?;
            let _ = boundaries.rehome_revision_suffix(accepted, &bytes, plan)?;
            Ok(boundaries.live_roots)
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

    #[doc(hidden)]
    pub fn prepare_candidate_accept(&mut self, candidate: &mut Self) {
        let source_key = self.key.expect("an accepted generation has a store slot");
        let candidate_key = candidate
            .key
            .expect("a current generation has a store slot");
        assert!(self.store.same_store(&candidate.store));
        self.store
            .prepare_candidate_accept(source_key, candidate_key)
            .expect("the source and current slots own one candidate transaction");
    }

    #[doc(hidden)]
    pub fn finish_candidate_accept(&mut self, candidate: &mut Self) {
        let source_key = self.key.expect("an accepted generation has a store slot");
        let candidate_key = candidate
            .key
            .expect("a current generation has a store slot");
        self.store
            .finish_candidate_accept(source_key, candidate_key)
            .expect("destination acceptance waits for source settlement");
    }

    #[doc(hidden)]
    pub fn prepare_candidate_reject(&mut self) {
        let key = self.key.expect("a live candidate has a store slot");
        if self.store.generation_is_candidate(key) {
            self.store
                .prepare_candidate_reject(key)
                .expect("the current slot owns one candidate transaction");
        }
    }

    #[doc(hidden)]
    pub fn finish_candidate_reject(mut self) {
        let key = self.key.take().expect("a live candidate rejects once");
        if self.store.generation_is_candidate(key) {
            self.store
                .finish_candidate_reject(key)
                .expect("destination rejection waits for source settlement");
        }
        let _ = self
            .store
            .take_generation(key)
            .expect("the rejected current generation keeps its store slot");
    }

    /// Mutation-free terminal preflight.
    pub fn preflight_terminal(
        &mut self,
        retained: &[RetainedCheckpointKey],
    ) -> Result<(), RetainedEngineAccessError> {
        self.with_admitted(|admitted| {
            if admitted.control.is_some() {
                return Err(RetainedEngineAccessError::LiveAttachment);
            }
            let boundaries = admitted
                .boundaries
                .as_ref()
                .ok_or(RetainedEngineAccessError::StaleAttachment)?;
            for key in retained {
                boundaries.get(key)?;
            }
            Ok(())
        })?
    }

    /// Drops optional checkpoint roots only after validating the complete
    /// retained key set.
    pub fn prune_checkpoints(
        &mut self,
        retained: &[RetainedCheckpointKey],
    ) -> Result<CheckpointPruningReceipt, RetainedEngineAccessError> {
        self.with_admitted(|admitted| {
            admitted
                .boundaries
                .as_mut()
                .ok_or(RetainedEngineAccessError::StaleAttachment)?
                .prune(retained)
        })?
    }

    pub fn preflight_boundary_lane(&mut self) -> Result<(), RetainedEngineAccessError> {
        self.with_admitted(|admitted| {
            if admitted.control.is_some() {
                return Err(RetainedEngineAccessError::LiveAttachment);
            }
            admitted
                .boundaries
                .as_ref()
                .ok_or(RetainedEngineAccessError::StaleAttachment)?
                .validate_all()
        })?
    }

    pub fn boundary_lane_checkpoint_count(&mut self) -> Result<usize, RetainedEngineAccessError> {
        self.with_admitted(|admitted| {
            admitted
                .boundaries
                .as_ref()
                .map_or(0, |boundaries| boundaries.live_roots)
        })
    }

    pub fn retire(mut self) -> Result<RetainedEngineRetirement, UniverseError> {
        let key = self.key.take().expect("a live generation retires once");
        let mut physical = self
            .store
            .take_generation(key)
            .expect("a live retained generation keeps its store slot");
        physical.boundaries = None;
        physical.command = None;
        physical.control = None;
        physical.ledger = None;
        let state = physical.universe.retire_in_epoch(&self.store.epoch)?;
        Ok(RetainedEngineRetirement { state })
    }
}

impl Drop for RetainedEngineGeneration {
    fn drop(&mut self) {
        let Some(key) = self.key.take() else {
            return;
        };
        self.store.drop_generation(key);
    }
}

struct BoundaryCell {
    evidence: RetainedBoundaryEvidence,
    checkpoint: Option<EngineCheckpoint>,
}

const BOUNDARY_ROWS_PER_PAGE: usize = 16;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct BoundarySlotKey {
    slot: u32,
    generation: u32,
    record: u64,
}

struct BoundarySlot {
    generation: u32,
    cell: Option<BoundaryCell>,
    free_next: Option<u32>,
}

impl BoundarySlot {
    const fn vacant(free_next: Option<u32>) -> Self {
        Self {
            generation: 1,
            cell: None,
            free_next,
        }
    }
}

struct BoundaryPage {
    slots: Box<[BoundarySlot]>,
}

enum BoundaryOwnership {
    Accepted(VecDeque<BoundarySlotKey>),
    Forked {
        prefix: VecDeque<BoundarySlotKey>,
        detached_prior: VecDeque<BoundarySlotKey>,
        current: VecDeque<BoundarySlotKey>,
    },
}

struct BoundaryLane {
    owner: u64,
    next_record: u64,
    pages: Vec<BoundaryPage>,
    free_head: Option<u32>,
    ownership: BoundaryOwnership,
    deferred_releases: Vec<crate::EngineCheckpointRelease>,
    protected_record: Option<u64>,
    live_roots: usize,
    rows_released: u64,
    rows_reused: u64,
}

impl Default for BoundaryLane {
    fn default() -> Self {
        Self {
            owner: NEXT_BOUNDARY_LANE_OWNER.fetch_add(1, Ordering::Relaxed),
            next_record: 0,
            pages: Vec::new(),
            free_head: None,
            ownership: BoundaryOwnership::Accepted(VecDeque::new()),
            deferred_releases: Vec::new(),
            protected_record: None,
            live_roots: 0,
            rows_released: 0,
            rows_reused: 0,
        }
    }
}

impl BoundaryLane {
    fn detached_checkpoint_at(
        &self,
        position: usize,
        boundary: crate::EngineBoundary,
        ordinal: u32,
    ) -> Option<&EngineCheckpoint> {
        let BoundaryOwnership::Forked { detached_prior, .. } = &self.ownership else {
            return None;
        };
        detached_prior.iter().find_map(|key| {
            let row = self.slot_by_index(key.slot);
            let cell = row
                .cell
                .as_ref()
                .filter(|_| row.generation == key.generation)?;
            (cell.evidence.position == position
                && cell.evidence.boundary == boundary
                && cell.evidence.ordinal == ordinal)
                .then_some(cell.checkpoint.as_ref())
                .flatten()
        })
    }

    fn storage(&self) -> BoundaryLaneStorage {
        BoundaryLaneStorage {
            live_rows: self.visible_len(),
            row_capacity: self.pages.len().saturating_mul(BOUNDARY_ROWS_PER_PAGE),
            live_restart_roots: self.live_roots,
            rows_released: self.rows_released,
            rows_reused: self.rows_reused,
        }
    }

    fn append(
        &mut self,
        checkpoint: EngineCheckpoint,
        evidence: RetainedBoundaryEvidence,
    ) -> RetainedCheckpointKey {
        self.append_cell(Some(checkpoint), evidence)
    }

    fn append_evidence(&mut self, evidence: RetainedBoundaryEvidence) {
        let _ = self.append_cell(None, evidence);
    }

    fn append_cell(
        &mut self,
        checkpoint: Option<EngineCheckpoint>,
        evidence: RetainedBoundaryEvidence,
    ) -> RetainedCheckpointKey {
        let has_restart = checkpoint.is_some();
        let protects_job_start = self.protected_record.is_none()
            && checkpoint
                .as_ref()
                .is_some_and(|checkpoint| checkpoint.boundary() == crate::EngineBoundary::JobStart);
        let record = self.next_record;
        self.next_record = self
            .next_record
            .checked_add(1)
            .expect("boundary record identity space exhausted");
        let key = self.allocate(BoundaryCell {
            evidence,
            checkpoint,
        });
        match &mut self.ownership {
            BoundaryOwnership::Accepted(accepted) => accepted.push_back(key),
            BoundaryOwnership::Forked { current, .. } => current.push_back(key),
        }
        if has_restart {
            self.live_roots = self.live_roots.saturating_add(1);
        }
        if protects_job_start {
            self.protected_record = Some(record);
        }
        RetainedCheckpointKey {
            owner: self.owner,
            slot: key.slot,
            generation: key.generation,
            record,
        }
    }

    fn add_page(&mut self) {
        let start = self.pages.len().saturating_mul(BOUNDARY_ROWS_PER_PAGE);
        let mut free = self.free_head;
        let slots = (0..BOUNDARY_ROWS_PER_PAGE)
            .map(|offset| {
                let slot = u32::try_from(start.saturating_add(offset))
                    .expect("boundary row pool fits u32");
                let row = BoundarySlot::vacant(free);
                free = Some(slot);
                row
            })
            .collect::<Vec<_>>()
            .into_boxed_slice();
        self.pages.push(BoundaryPage { slots });
        self.free_head = free;
    }

    fn allocate(&mut self, cell: BoundaryCell) -> BoundarySlotKey {
        if self.free_head.is_none() {
            self.add_page();
        }
        let slot = self.free_head.expect("boundary page supplied a free row");
        let reused = self.slot_by_index(slot).generation != 1;
        let free_next = self.slot_by_index(slot).free_next;
        self.free_head = free_next;
        let generation = {
            let row = self.slot_by_index_mut(slot);
            row.free_next = None;
            row.cell = Some(cell);
            row.generation
        };
        if reused {
            self.rows_reused = self.rows_reused.saturating_add(1);
        }
        BoundarySlotKey {
            slot,
            generation,
            record: self.next_record.saturating_sub(1),
        }
    }

    fn slot_by_index(&self, slot: u32) -> &BoundarySlot {
        let slot = slot as usize;
        &self.pages[slot / BOUNDARY_ROWS_PER_PAGE].slots[slot % BOUNDARY_ROWS_PER_PAGE]
    }

    fn slot_by_index_mut(&mut self, slot: u32) -> &mut BoundarySlot {
        let slot = slot as usize;
        &mut self.pages[slot / BOUNDARY_ROWS_PER_PAGE].slots[slot % BOUNDARY_ROWS_PER_PAGE]
    }

    fn raw_key(
        &self,
        key: &RetainedCheckpointKey,
    ) -> Result<BoundarySlotKey, RetainedEngineAccessError> {
        if key.owner != self.owner {
            return Err(RetainedEngineAccessError::ForeignGeneration);
        }
        Ok(BoundarySlotKey {
            slot: key.slot,
            generation: key.generation,
            record: key.record,
        })
    }

    fn cell(
        &self,
        key: &RetainedCheckpointKey,
    ) -> Result<&BoundaryCell, RetainedEngineAccessError> {
        let raw = self.raw_key(key)?;
        let row = self
            .pages
            .get(raw.slot as usize / BOUNDARY_ROWS_PER_PAGE)
            .and_then(|page| page.slots.get(raw.slot as usize % BOUNDARY_ROWS_PER_PAGE))
            .filter(|row| row.generation == raw.generation)
            .ok_or(RetainedEngineAccessError::StaleCheckpoint)?;
        row.cell
            .as_ref()
            .filter(|_| self.visible_contains(raw))
            .ok_or(RetainedEngineAccessError::StaleCheckpoint)
    }

    fn get(
        &self,
        key: &RetainedCheckpointKey,
    ) -> Result<&EngineCheckpoint, RetainedEngineAccessError> {
        self.cell(key)?
            .checkpoint
            .as_ref()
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
        let raw = self.raw_key(&key)?;
        if !self.remove_visible(raw) {
            return Err(RetainedEngineAccessError::StaleCheckpoint);
        }
        let cell = self.release_slot(raw)?;
        let removed = cell
            .checkpoint
            .expect("validated boundary row owns its restart root");
        self.live_roots = self.live_roots.saturating_sub(1);
        let oldest_retained = self.oldest_live_restart_floor()?;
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
        let raw = self.raw_key(&key)?;
        let removed = self
            .slot_by_index_mut(raw.slot)
            .cell
            .as_mut()
            .and_then(|cell| cell.checkpoint.take())
            .ok_or(RetainedEngineAccessError::StaleCheckpoint)?;
        self.protected_record = None;
        self.live_roots = self.live_roots.saturating_sub(1);
        let oldest_retained = self.oldest_live_restart_floor()?;
        Ok(crate::EngineCheckpointRelease::new(
            removed,
            oldest_retained,
        ))
    }

    fn oldest_live_restart_floor(
        &self,
    ) -> Result<Option<crate::checkpoint::CheckpointReleaseFloor>, RetainedEngineAccessError> {
        let protected_job_start = self.protected_record;
        let mut oldest = None;
        self.visit_visible(|raw, cell| {
            if oldest.is_none()
                && let Some(checkpoint) = cell.checkpoint.as_ref()
                && (checkpoint.boundary() != crate::EngineBoundary::JobStart
                    || protected_job_start == Some(raw.record))
            {
                oldest = Some(crate::checkpoint::CheckpointReleaseFloor::capture(
                    checkpoint,
                ));
            }
        })?;
        Ok(oldest)
    }

    fn can_begin(&self, key: &RetainedCheckpointKey) -> bool {
        matches!(self.ownership, BoundaryOwnership::Accepted(_)) && self.get(key).is_ok()
    }

    fn select(
        &self,
        selected: Option<(usize, crate::EngineBoundary, u32)>,
    ) -> Result<(RetainedCheckpointKey, RetainedBoundaryEvidence), RetainedEngineAccessError> {
        let target = selected;
        let mut first_restart = None;
        let mut earlier_restart = None;
        let mut last_restart = None;
        let mut exact_seen = false;
        let mut exact_selection = None;
        self.visit_visible(|raw, cell| {
            let Some((position, boundary, ordinal)) = target else {
                if cell.checkpoint.is_some() {
                    first_restart.get_or_insert((raw, cell.evidence));
                }
                return;
            };
            if cell.evidence.position == position
                && cell.evidence.boundary == boundary
                && cell.evidence.ordinal == ordinal
            {
                exact_seen = true;
                exact_selection = cell
                    .checkpoint
                    .as_ref()
                    .map(|_| (raw, cell.evidence))
                    .or(last_restart);
            }
            if cell.checkpoint.is_some() {
                first_restart.get_or_insert((raw, cell.evidence));
                if cell.evidence.position < position {
                    earlier_restart = Some((raw, cell.evidence));
                }
                last_restart = Some((raw, cell.evidence));
            }
        })?;
        let (raw, evidence) = if target.is_none() {
            first_restart
        } else if exact_seen {
            exact_selection
        } else {
            earlier_restart.or(first_restart)
        }
        .ok_or(RetainedEngineAccessError::StaleCheckpoint)?;
        Ok((self.public_key(raw), evidence))
    }

    fn latest_restart_at_or_before(
        &self,
        position: usize,
    ) -> Result<Option<(RetainedCheckpointKey, RetainedBoundaryEvidence)>, RetainedEngineAccessError>
    {
        let mut selected = None;
        self.visit_visible(|raw, cell| {
            if cell.checkpoint.is_some() && cell.evidence.position <= position {
                selected = Some((raw, cell.evidence));
            }
        })?;
        Ok(selected.map(|(raw, evidence)| (self.public_key(raw), evidence)))
    }

    fn rehome_identical_revision(
        &mut self,
        revision: u64,
    ) -> Result<(), RetainedEngineAccessError> {
        let keys = match &self.ownership {
            BoundaryOwnership::Accepted(keys) => keys.iter().copied().collect::<Vec<_>>(),
            BoundaryOwnership::Forked { .. } => {
                return Err(RetainedEngineAccessError::LiveAttachment);
            }
        };
        for key in keys {
            let row = self.slot_by_index_mut(key.slot);
            if row.generation != key.generation {
                return Err(RetainedEngineAccessError::StaleCheckpoint);
            }
            row.cell
                .as_mut()
                .ok_or(RetainedEngineAccessError::StaleCheckpoint)?
                .evidence
                .revision = revision;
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
        let BoundaryOwnership::Accepted(keys) = &self.ownership else {
            return Err(RetainedEngineAccessError::LiveAttachment);
        };
        let mut restart_seen = false;
        let mut convergence_seen = false;
        for key in keys {
            let row = self.slot_by_index(key.slot);
            if row.generation != key.generation {
                return Err(RetainedEngineAccessError::StaleCheckpoint);
            }
            let evidence = row
                .cell
                .as_ref()
                .ok_or(RetainedEngineAccessError::StaleCheckpoint)?
                .evidence;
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
    ) -> Result<bool, RetainedEngineAccessError> {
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
        let BoundaryOwnership::Accepted(keys) = &mut self.ownership else {
            return Err(RetainedEngineAccessError::LiveAttachment);
        };
        let mut accepted = std::mem::take(keys);
        let mut retained = VecDeque::with_capacity(accepted.len());
        let mut after_restart = false;
        let mut adopting_suffix = false;
        let mut old_effect_prefix = 0;
        let mut old_artifact_prefix = 0;
        let mut rebound_any = false;
        while let Some(key) = accepted.pop_front() {
            let evidence = self
                .slot_by_index(key.slot)
                .cell
                .as_ref()
                .ok_or(RetainedEngineAccessError::StaleCheckpoint)?
                .evidence;
            let identity = (evidence.position, evidence.boundary, evidence.ordinal);
            if identity == convergence {
                adopting_suffix = true;
                old_effect_prefix = evidence.effect_prefix;
                old_artifact_prefix = evidence.artifact_prefix;
            }
            if after_restart && !adopting_suffix {
                let cell = self.release_slot(key)?;
                self.live_roots = self
                    .live_roots
                    .saturating_sub(usize::from(cell.checkpoint.is_some()));
                continue;
            }
            {
                let row = self.slot_by_index_mut(key.slot);
                if row.generation != key.generation {
                    return Err(RetainedEngineAccessError::StaleCheckpoint);
                }
                let cell = row
                    .cell
                    .as_mut()
                    .ok_or(RetainedEngineAccessError::StaleCheckpoint)?;
                cell.evidence.revision = revision;
                if let Some(checkpoint) = cell.checkpoint.as_mut() {
                    rebound_any |= checkpoint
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
                    cell.evidence.position =
                        map_revision_offset(cell.evidence.position, old_start, old_end, new_end)
                            .ok_or(RetainedEngineAccessError::StaleCheckpoint)?;
                    cell.evidence.effect_prefix = new_effect_prefix.saturating_add(
                        cell.evidence
                            .effect_prefix
                            .saturating_sub(old_effect_prefix),
                    );
                    cell.evidence.artifact_prefix = new_artifact_prefix.saturating_add(
                        cell.evidence
                            .artifact_prefix
                            .saturating_sub(old_artifact_prefix),
                    );
                    if let Some(checkpoint) = cell.checkpoint.as_mut() {
                        checkpoint.rehome_output_coordinates(
                            cell.evidence.position,
                            cell.evidence.effect_prefix,
                            cell.evidence.artifact_prefix,
                        );
                    }
                }
            }
            retained.push_back(key);
            after_restart |= identity == restart;
        }
        self.ownership = BoundaryOwnership::Accepted(retained);
        self.live_roots = self.visible_live_roots();
        Ok(rebound_any)
    }

    fn validate_all(&self) -> Result<(), RetainedEngineAccessError> {
        self.visit_visible(|_, _| {})?;
        Ok(())
    }

    fn begin(&mut self, key: &RetainedCheckpointKey) {
        let raw = self.raw_key(key).expect("prevalidated boundary key owner");
        let BoundaryOwnership::Accepted(mut accepted) = std::mem::replace(
            &mut self.ownership,
            BoundaryOwnership::Accepted(VecDeque::new()),
        ) else {
            panic!("boundary lane already owns a candidate fork")
        };
        let selected = accepted
            .iter()
            .position(|candidate| *candidate == raw)
            .expect("prevalidated boundary key remains in accepted order");
        let detached_prior = accepted.split_off(selected.saturating_add(1));
        self.ownership = BoundaryOwnership::Forked {
            prefix: accepted,
            detached_prior,
            current: VecDeque::new(),
        };
        self.live_roots = self.visible_live_roots();
    }

    fn reject(&mut self) {
        debug_assert!(self.deferred_releases.is_empty());
        let BoundaryOwnership::Forked {
            mut prefix,
            mut detached_prior,
            current,
        } = std::mem::replace(
            &mut self.ownership,
            BoundaryOwnership::Accepted(VecDeque::new()),
        )
        else {
            panic!("boundary rejection requires a candidate fork")
        };
        self.release_slots(current);
        prefix.append(&mut detached_prior);
        self.ownership = BoundaryOwnership::Accepted(prefix);
        self.live_roots = self.visible_live_roots();
    }

    fn accept(&mut self) {
        debug_assert!(self.deferred_releases.is_empty());
        let BoundaryOwnership::Forked {
            mut prefix,
            detached_prior,
            mut current,
        } = std::mem::replace(
            &mut self.ownership,
            BoundaryOwnership::Accepted(VecDeque::new()),
        )
        else {
            panic!("boundary acceptance requires a candidate fork")
        };
        self.release_slots(detached_prior);
        prefix.append(&mut current);
        self.ownership = BoundaryOwnership::Accepted(prefix);
        self.live_roots = self.visible_live_roots();
    }

    fn prune(
        &mut self,
        retained: &[RetainedCheckpointKey],
    ) -> Result<CheckpointPruningReceipt, RetainedEngineAccessError> {
        for key in retained {
            self.get(key)?;
        }
        Ok(CheckpointPruningReceipt {
            released: 0,
            retained: self.live_roots,
            slots: self.visible_len(),
        })
    }

    fn public_key(&self, raw: BoundarySlotKey) -> RetainedCheckpointKey {
        RetainedCheckpointKey {
            owner: self.owner,
            slot: raw.slot,
            generation: raw.generation,
            record: raw.record,
        }
    }

    fn visible_contains(&self, key: BoundarySlotKey) -> bool {
        match &self.ownership {
            BoundaryOwnership::Accepted(accepted) => accepted.contains(&key),
            BoundaryOwnership::Forked {
                prefix, current, ..
            } => prefix.contains(&key) || current.contains(&key),
        }
    }

    fn remove_visible(&mut self, key: BoundarySlotKey) -> bool {
        let remove = |lane: &mut VecDeque<BoundarySlotKey>| {
            lane.iter()
                .position(|candidate| *candidate == key)
                .and_then(|position| lane.remove(position))
                .is_some()
        };
        match &mut self.ownership {
            BoundaryOwnership::Accepted(accepted) => remove(accepted),
            BoundaryOwnership::Forked {
                prefix, current, ..
            } => remove(prefix) || remove(current),
        }
    }

    fn release_slot(
        &mut self,
        key: BoundarySlotKey,
    ) -> Result<BoundaryCell, RetainedEngineAccessError> {
        let free_head = self.free_head;
        let row = self.slot_by_index_mut(key.slot);
        if row.generation != key.generation {
            return Err(RetainedEngineAccessError::StaleCheckpoint);
        }
        let cell = row
            .cell
            .take()
            .ok_or(RetainedEngineAccessError::StaleCheckpoint)?;
        row.generation = row.generation.wrapping_add(1).max(1);
        row.free_next = free_head;
        self.free_head = Some(key.slot);
        self.rows_released = self.rows_released.saturating_add(1);
        Ok(cell)
    }

    fn release_slots(&mut self, mut keys: VecDeque<BoundarySlotKey>) {
        while let Some(key) = keys.pop_front() {
            drop(
                self.release_slot(key)
                    .expect("owned boundary suffix contains live rows"),
            );
        }
    }

    fn visit_visible(
        &self,
        mut visit: impl FnMut(BoundarySlotKey, &BoundaryCell),
    ) -> Result<(), RetainedEngineAccessError> {
        let mut visit_lane = |lane: &VecDeque<BoundarySlotKey>| {
            for key in lane {
                let row = self.slot_by_index(key.slot);
                let cell = row
                    .cell
                    .as_ref()
                    .filter(|_| row.generation == key.generation)
                    .ok_or(RetainedEngineAccessError::StaleCheckpoint)?;
                visit(*key, cell);
            }
            Ok(())
        };
        match &self.ownership {
            BoundaryOwnership::Accepted(accepted) => visit_lane(accepted),
            BoundaryOwnership::Forked {
                prefix, current, ..
            } => {
                visit_lane(prefix)?;
                visit_lane(current)
            }
        }
    }

    fn visit_visible_cells(
        &self,
        mut visit: impl FnMut(&BoundaryCell),
    ) -> Result<(), RetainedEngineAccessError> {
        self.visit_visible(|_, cell| visit(cell))
    }

    fn visible_len(&self) -> usize {
        match &self.ownership {
            BoundaryOwnership::Accepted(accepted) => accepted.len(),
            BoundaryOwnership::Forked {
                prefix, current, ..
            } => prefix.len().saturating_add(current.len()),
        }
    }

    fn visible_live_roots(&self) -> usize {
        let mut roots = 0_usize;
        self.visit_visible_cells(|cell| {
            roots = roots.saturating_add(usize::from(cell.checkpoint.is_some()));
        })
        .expect("boundary ownership contains only live rows");
        roots
    }

    fn take_deferred_releases(&mut self) -> Vec<crate::EngineCheckpointRelease> {
        std::mem::take(&mut self.deferred_releases)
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
            .expect("cold command owner parks")
            .accept();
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
            .expect("cold command owner parks")
            .accept();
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
            .expect("restored count");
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
        let prepared = admitted
            .prepare_checkpoint_control(control)
            .expect("candidate command owner parks");
        if accept_modes {
            prepared.accept();
        } else {
            prepared.reject();
        }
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
            .expect("resource command owner parks")
            .accept();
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
            .expect("invalidated control settles before replay")
            .accept();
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
        assert_eq!(
            accepted.with_admitted(read_count),
            Err(RetainedEngineAccessError::CandidateTransactionActive)
        );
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
        accepted.prepare_candidate_accept(&mut accepted_candidate);
        accepted.finish_candidate_accept(&mut accepted_candidate);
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
                    .expect("loaded command owner parks")
                    .accept();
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
                    .as_ref()
                    .expect("candidate owns replay checkpoint lane")
                    .get(&replay_checkpoint)
                    .expect("candidate replay checkpoint survives the attempt");
                let ledger = admitted
                    .ledger
                    .as_mut()
                    .expect("candidate owns output ledger");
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
                    .expect("replayed control parks")
                    .accept();
                result
            })
            .expect("full-checkpoint replay admission");
        assert_eq!(
            replayed,
            crate::StepResult::Progress(crate::MainControlStep::End)
        );

        accepted.prepare_candidate_accept(&mut current);
        accepted.finish_candidate_accept(&mut current);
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
                    .as_ref()
                    .expect("generation owns its boundary lane")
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
    fn boundary_lane_reuses_rows_and_indexes_evidence_only_fallbacks() {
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
            let job_slot = (job.owner, job.slot, job.generation);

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
            assert_eq!(lane.visible_len(), 129);
            let (fallback, evidence) = lane
                .select(Some((1, crate::EngineBoundary::OuterParagraphEnd, 128)))
                .expect("completion evidence falls back to its restart");
            assert_eq!(fallback, job);
            assert_eq!(evidence.boundary(), crate::EngineBoundary::JobStart);

            lane.begin(&job);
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
            let replacement = lane.append(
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
            lane.accept();
            assert_eq!((job.owner, job.slot, job.generation), job_slot);
            assert!(lane.get(&job).is_ok());
            assert!(lane.get(&replacement).is_ok());
            assert_eq!(lane.visible_len(), 2);

            lane.begin(&job);
            lane.append_evidence(RetainedBoundaryEvidence::new(
                3,
                3,
                crate::EngineBoundary::OuterParagraphEnd,
                0,
                0,
                0,
                None,
            ));
            lane.reject();
            assert!(lane.get(&job).is_ok());
            assert!(lane.get(&replacement).is_ok());
            assert_eq!(lane.visible_len(), 2);
            assert_eq!(lane.rows_released, 129);
            assert!(lane.pages.len() <= 9, "fixed row pages plateau and recycle");
        });
    }

    #[test]
    fn boundary_release_plateaus_over_thousands_of_named_boundaries() {
        crate::test_harness::with_nonstop_universe(|universe| {
            let mut control = crate::MainControl::tex82_initex(universe);
            let mut lane = BoundaryLane::default();
            let job = control
                .capture_job_start_checkpoint(universe, crate::ExecutionBudgetCounters::default())
                .expect("job-start checkpoint");
            let _job = lane.append(
                job,
                RetainedBoundaryEvidence::new(1, 0, crate::EngineBoundary::JobStart, 0, 0, 0, None),
            );
            let mut previous = None;
            let mut stale = None;
            for ordinal in 0..4_096_u32 {
                let checkpoint = control
                    .capture_checkpoint(
                        crate::EngineBoundary::OuterParagraphEnd,
                        universe,
                        crate::ExecutionBudgetCounters::default(),
                    )
                    .expect("quiescent paragraph checkpoint");
                let current = lane.append(
                    checkpoint,
                    RetainedBoundaryEvidence::new(
                        1,
                        ordinal as usize + 1,
                        crate::EngineBoundary::OuterParagraphEnd,
                        ordinal,
                        0,
                        0,
                        None,
                    ),
                );
                if let Some(previous) = previous.replace(current) {
                    stale = Some(RetainedCheckpointKey {
                        owner: previous.owner,
                        slot: previous.slot,
                        generation: previous.generation,
                        record: previous.record,
                    });
                    lane.release_key(previous)
                        .expect("oldest ordinary boundary releases")
                        .apply(&mut control, universe);
                }
            }

            let storage = lane.storage();
            assert_eq!(storage.live_rows, 2);
            assert_eq!(storage.live_restart_roots, 2);
            assert_eq!(storage.row_capacity, BOUNDARY_ROWS_PER_PAGE);
            assert!(storage.rows_released >= 4_095);
            assert!(storage.rows_reused >= 4_094);
            assert!(matches!(
                lane.get(stale.as_ref().expect("at least one released key")),
                Err(RetainedEngineAccessError::StaleCheckpoint)
            ));
        });
    }
}
