//! Direct per-revision engine slot and two-slot session reachability store.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
#[cfg(test)]
use std::sync::Weak;

use tex_exec::{
    CheckpointRestoreError, CheckpointRetention, EngineCheckpoint, EngineCheckpointRelease,
    MainControl, OutputLedger,
};
use tex_state::interner::InternerBudget;
use tex_state::{
    DetachedFormatImage, EngineCapacityProfile, FormatError, SessionEpochError,
    SessionInternerEpoch, Universe, UniverseError, World,
};

use crate::history::{BoundaryKey, BoundaryRecord, RevisionEditMap};
use crate::{RevisionId, SessionError};

const RETAINED_GENERATION_SLOTS: usize = 2;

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

#[cfg(test)]
#[derive(Clone, Debug)]
pub(crate) struct GenerationWitness(Weak<()>);

#[cfg(test)]
impl GenerationWitness {
    pub(crate) fn is_live(&self) -> bool {
        self.0.strong_count() != 0
    }
}

#[derive(Clone)]
pub(crate) struct RetainedEntry {
    pub(crate) record: BoundaryRecord,
    pub(crate) checkpoint: Option<EngineCheckpoint>,
    pub(crate) retention: Option<CheckpointRetention>,
}

/// One live revision engine slot (either the accepted prior revision or the
/// single active candidate revision) sharing its session's interner epoch.
pub(crate) struct EngineSlot {
    store: ReachabilityStore,
    universe: Option<Universe>,
    ledger: OutputLedger,
    parked_command: Option<tex_command::CommandState>,
    control: Option<MainControl>,
    pub(crate) entries: Vec<RetainedEntry>,
    pub(crate) prior_suffix: Vec<RetainedEntry>,
    pub(crate) job_start_anchor: Option<EngineCheckpoint>,
    #[cfg(test)]
    liveness: Arc<()>,
}

pub(crate) struct ForkedBoundary {
    pub(crate) slot: EngineSlot,
    pub(crate) record: BoundaryRecord,
    pub(crate) retention: CheckpointRetention,
}

impl EngineSlot {
    pub(crate) fn new_owned(
        store: ReachabilityStore,
        world: World,
    ) -> Result<Self, SessionEpochError> {
        store.check_slot_available()?;
        let universe = Universe::new_in_epoch(&store.epoch, world)?;
        store.increment_slot();
        Ok(Self::from_parts(store, universe, OutputLedger::new(), None))
    }

    pub(crate) fn from_format_owned(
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
        Ok(Self::from_parts(store, universe, OutputLedger::new(), None))
    }

    fn from_parts(
        store: ReachabilityStore,
        universe: Universe,
        ledger: OutputLedger,
        control: Option<MainControl>,
    ) -> Self {
        Self {
            store,
            universe: Some(universe),
            ledger,
            parked_command: None,
            control,
            entries: Vec::new(),
            prior_suffix: Vec::new(),
            job_start_anchor: None,
            #[cfg(test)]
            liveness: Arc::new(()),
        }
    }

    pub(crate) fn with_session_epoch<R>(
        &mut self,
        operation: impl FnOnce(
            &mut Universe,
            &mut OutputLedger,
            &mut Option<MainControl>,
            &mut Vec<RetainedEntry>,
            &mut Vec<RetainedEntry>,
            &mut Option<EngineCheckpoint>,
        ) -> R,
    ) -> R {
        let epoch = self.store.epoch.clone();
        let universe = self
            .universe
            .as_mut()
            .expect("live engine slot owns its universe");
        let ledger = &mut self.ledger;
        let control = &mut self.control;
        let entries = &mut self.entries;
        let prior_suffix = &mut self.prior_suffix;
        let job_start_anchor = &mut self.job_start_anchor;
        universe.with_session_epoch(&epoch, |universe| {
            operation(
                universe,
                ledger,
                control,
                entries,
                prior_suffix,
                job_start_anchor,
            )
        })
    }

    pub(crate) fn fork_latest_boundary_at_or_before(
        &mut self,
        position: usize,
    ) -> Result<Option<ForkedBoundary>, SessionError> {
        let Some(selected) = self
            .entries
            .iter()
            .rposition(|entry| entry.checkpoint.is_some() && entry.record.key.position <= position)
        else {
            return Ok(None);
        };
        self.store
            .check_slot_available()
            .map_err(SessionError::Epoch)?;
        let source_universe = self
            .universe
            .as_mut()
            .expect("live accepted slot owns its universe");
        let checkpoint = self.entries[selected]
            .checkpoint
            .as_ref()
            .expect("selected entry owns a checkpoint");
        let retention = checkpoint.retention();
        let record = self.entries[selected].record.clone();
        let (universe, control, ledger) = checkpoint
            .fork_state(source_universe, self.parked_command.as_ref(), &self.ledger)
            .map_err(SessionError::CheckpointRestore)?;
        let mut slot = Self::from_parts(self.store.clone(), universe, ledger, Some(control));
        slot.entries = self.entries[..=selected].to_vec();
        slot.prior_suffix = self.entries[selected + 1..].to_vec();
        self.store.increment_slot();
        Ok(Some(ForkedBoundary {
            slot,
            record,
            retention,
        }))
    }

    pub(crate) fn park_control(&mut self) {
        if let Some(mut control) = self.control.take() {
            let universe = self
                .universe
                .as_ref()
                .expect("live engine slot owns its universe");
            control.cancel_external_attempt_for_checkpoint_settlement(universe);
            self.parked_command = Some(control.into_parked_command());
        }
        self.prior_suffix.clear();
    }

    pub(crate) fn live_checkpoint_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|entry| entry.checkpoint.is_some())
            .count()
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn rehome_editor_revision(
        &mut self,
        accepted_bytes: &[u8],
        new_bytes: Arc<[u8]>,
        edit_map: RevisionEditMap,
        restart: BoundaryKey,
        old_convergence: BoundaryKey,
        new_convergence: &BoundaryRecord,
        new_revision: RevisionId,
    ) -> Result<usize, SessionError> {
        let command = self
            .parked_command
            .as_mut()
            .ok_or(SessionError::CheckpointRestore(
                CheckpointRestoreError::AttemptSuspended,
            ))?;
        let mut restart_seen = false;
        let mut convergence_seen = false;
        for entry in &self.entries {
            let key = entry.record.key;
            restart_seen |= key == restart;
            if key == old_convergence {
                if !restart_seen {
                    return Err(SessionError::CheckpointRestore(
                        CheckpointRestoreError::AttemptSuspended,
                    ));
                }
                convergence_seen = true;
            }
            if convergence_seen && edit_map.map_position(key.position).is_none() {
                return Err(SessionError::CheckpointRestore(
                    CheckpointRestoreError::AttemptSuspended,
                ));
            }
        }
        if !restart_seen || !convergence_seen {
            return Err(SessionError::CheckpointRestore(
                CheckpointRestoreError::AttemptSuspended,
            ));
        }
        command.rehome_generated_editor_source(
            accepted_bytes,
            Arc::clone(&new_bytes),
            edit_map.old_start,
            edit_map.old_end,
            edit_map.new_end,
        )?;
        let prior = std::mem::take(&mut self.entries);
        let mut retained = Vec::with_capacity(prior.len());
        let mut after_restart = false;
        let mut adopting_suffix = false;
        let mut old_effect_prefix = 0;
        let mut old_artifact_prefix = 0;
        for mut entry in prior {
            let key = entry.record.key;
            if key == old_convergence {
                adopting_suffix = true;
                old_effect_prefix = entry.record.effect_prefix;
                old_artifact_prefix = entry.record.artifact_prefix;
            }
            if after_restart && !adopting_suffix {
                continue;
            }
            entry.record.revision = new_revision;
            if let Some(checkpoint) = entry.checkpoint.as_mut() {
                checkpoint.rehome_command_editor_source(
                    accepted_bytes,
                    Arc::clone(&new_bytes),
                    edit_map.old_start,
                    edit_map.old_end,
                    edit_map.new_end,
                )?;
            }
            if adopting_suffix {
                entry.record.key.position = edit_map
                    .map_position(entry.record.key.position)
                    .expect("validated above");
                entry.record.effect_prefix = new_convergence.effect_prefix.saturating_add(
                    entry
                        .record
                        .effect_prefix
                        .saturating_sub(old_effect_prefix),
                );
                entry.record.artifact_prefix = new_convergence.artifact_prefix.saturating_add(
                    entry
                        .record
                        .artifact_prefix
                        .saturating_sub(old_artifact_prefix),
                );
                if let Some(checkpoint) = entry.checkpoint.as_mut() {
                    checkpoint.rehome_output_coordinates(
                        entry.record.key.position,
                        entry.record.effect_prefix,
                        entry.record.artifact_prefix,
                    );
                }
            }
            retained.push(entry);
            after_restart |= key == restart;
        }
        self.entries = retained;
        Ok(self.live_checkpoint_count())
    }

    pub(crate) fn retire(mut self) -> Result<(), UniverseError> {
        let mut universe = self
            .universe
            .take()
            .expect("a live engine slot retires once");
        self.store.release_slot();
        self.parked_command = None;
        self.control = None;
        self.entries.clear();
        self.prior_suffix.clear();
        self.job_start_anchor = None;
        let _ = universe.retire_in_epoch(&self.store.epoch)?;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn witness(&self) -> GenerationWitness {
        GenerationWitness(Arc::downgrade(&self.liveness))
    }

    #[cfg(test)]
    pub(crate) fn same_store(&self, other: &Self) -> bool {
        self.store.same_store(&other.store)
    }
}

impl Drop for EngineSlot {
    fn drop(&mut self) {
        if self.universe.take().is_some() {
            self.store.release_slot();
        }
    }
}

pub(crate) fn oldest_live_checkpoint<'a>(
    entries: &'a [RetainedEntry],
    job_start_anchor: Option<&'a EngineCheckpoint>,
) -> Option<&'a EngineCheckpoint> {
    entries
        .iter()
        .find_map(|entry| entry.checkpoint.as_ref())
        .or(job_start_anchor)
}

pub(crate) fn make_checkpoint_release(
    removed: EngineCheckpoint,
    entries: &[RetainedEntry],
    job_start_anchor: Option<&EngineCheckpoint>,
) -> EngineCheckpointRelease {
    EngineCheckpointRelease::new(removed, oldest_live_checkpoint(entries, job_start_anchor))
}
