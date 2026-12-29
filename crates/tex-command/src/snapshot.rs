//! Bounded in-session command snapshots and named command summaries.
//!
//! Snapshots and summaries retain a reference-counted [`CommandStateRoots`]
//! clone alongside a generation/timeline capability and chronological serial
//! so stale or cross-generation cursors are rejected in O(1).

use core::fmt;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use tex_state::{GenerationOwner, Universe};

use crate::processor::ScannerStatus;
use crate::profile::{CommandProfileBoundary, CommandProfileFingerprint, CommandProfileMismatch};
use crate::state::{CommandState, CommandStateRoots};

mod boundary;

static NEXT_COMMAND_TIMELINE_OWNER: AtomicU64 = AtomicU64::new(1);

fn bounded_command_identity(roots: &CommandStateRoots) -> u64 {
    use std::hash::{Hash as _, Hasher as _};

    let mut hash = 0xcbf2_9ce4_8422_2325_u64 ^ 0x636f_6d6d_616e_6431;
    let mut feed = |value: u64| {
        for byte in value.to_le_bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    let mut semantics = std::collections::hash_map::DefaultHasher::new();
    roots.engine_semantics.hash(&mut semantics);
    feed(semantics.finish());
    feed(roots.input.levels.len() as u64);
    feed(roots.input.retained_file_line_number as u64);
    feed(u64::from(roots.input.terminal_context_line.is_some()));
    feed(roots.input.pending_sources.len() as u64);
    feed(u64::from(roots.input.force_eof));
    feed(roots.conditions.tracked_stack_projection());
    feed(roots.alignment.align_state as u64);
    feed(roots.alignment.align_stack.len() as u64);
    feed(roots.alignment.suspended.len() as u64);
    feed(u64::from(roots.alignment.active_alignment.is_some()));
    feed(u64::from(roots.alignment.active_cell.is_some()));
    feed(u64::from(roots.alignment.completed_preamble.is_some()));
    feed(roots.replay_completions.len() as u64);
    feed(roots.semantic_diagnostics.len() as u64);
    feed(roots.group_payloads.len() as u64);
    feed(roots.aftergroup_payloads.len() as u64);
    feed(u64::from(roots.afterassignment.is_some()));
    feed(u64::from(roots.name_in_progress));
    feed(u64::from(roots.pending_input_open.is_some()));
    feed(roots.named_token_list_pushes.len() as u64);
    hash
}

/// Lineage tracker for one admitted command generation.
pub(crate) struct CommandTimeline {
    owner: u64,
    next_serial: u32,
    active_serials: Vec<u32>,
    fork: Option<CommandTimelineFork>,
    frames_released: u64,
}

struct CommandTimelineFork {
    prefix_serial: u32,
    saved_roots: CommandStateRoots,
    detached_serials: Vec<u32>,
    candidate_serials: Vec<u32>,
}

impl Default for CommandTimeline {
    fn default() -> Self {
        Self {
            owner: NEXT_COMMAND_TIMELINE_OWNER.fetch_add(1, Ordering::Relaxed),
            next_serial: 0,
            active_serials: Vec::new(),
            fork: None,
            frames_released: 0,
        }
    }
}

impl fmt::Debug for CommandTimeline {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("CommandTimeline(..)")
    }
}

impl CommandTimeline {
    pub(crate) const fn owner_id(&self) -> u64 {
        self.owner
    }

    pub(crate) fn checkpoint_candidate_active(&self) -> bool {
        self.fork.is_some()
    }

    fn retain(&mut self) -> Result<CommandSnapshotCursor, CommandSummaryError> {
        let serial = self
            .next_serial
            .checked_add(1)
            .ok_or(CommandSummaryError::TimelineCapacity)?;
        self.next_serial = serial;
        if let Some(fork) = &mut self.fork {
            fork.candidate_serials.push(serial);
        } else {
            self.active_serials.push(serial);
        }
        Ok(CommandSnapshotCursor::new(serial))
    }

    fn is_live(&self, serial: u32) -> bool {
        if serial == 0 {
            return false;
        }
        if self.active_serials.contains(&serial) {
            return true;
        }
        self.fork
            .as_ref()
            .is_some_and(|fork| fork.candidate_serials.contains(&serial))
    }

    fn can_restore_current(&self, serial: u32) -> bool {
        self.fork.as_ref().is_some_and(|fork| {
            serial == fork.prefix_serial || fork.candidate_serials.contains(&serial)
        })
    }

    fn restore_roots(
        &mut self,
        serial: u32,
        snapshot_roots: &CommandStateRoots,
        roots: &mut CommandStateRoots,
    ) -> bool {
        if self.fork.is_some() {
            return false;
        }
        let Some(pos) = self.active_serials.iter().position(|&s| s == serial) else {
            return false;
        };
        self.active_serials.truncate(pos + 1);
        let restores = roots.input.levels.restores.saturating_add(1);
        *roots = snapshot_roots.clone();
        roots.input.levels.restores = restores;
        true
    }

    fn restore_current_roots(
        &mut self,
        serial: u32,
        snapshot_roots: &CommandStateRoots,
        roots: &mut CommandStateRoots,
    ) -> bool {
        let Some(fork) = &mut self.fork else {
            return false;
        };
        if serial == fork.prefix_serial {
            fork.candidate_serials.clear();
        } else if let Some(pos) = fork.candidate_serials.iter().position(|&s| s == serial) {
            fork.candidate_serials.truncate(pos + 1);
        } else {
            return false;
        }
        let restores = roots.input.levels.restores.saturating_add(1);
        *roots = snapshot_roots.clone();
        roots.input.levels.restores = restores;
        true
    }

    fn truncate_after_transient(&mut self, serial: u32) {
        if let Some(fork) = &mut self.fork {
            fork.candidate_serials.retain(|&s| s <= serial);
        } else {
            self.active_serials.retain(|&s| s <= serial);
        }
    }

    fn begin_checkpoint_candidate(
        &mut self,
        serial: u32,
        snapshot_roots: &CommandStateRoots,
        roots: &mut CommandStateRoots,
    ) {
        assert!(
            self.fork.is_none(),
            "command timeline already owns a candidate fork"
        );
        let pos = self
            .active_serials
            .iter()
            .position(|&s| s == serial)
            .expect("prevalidated command mark begins the sole fork");
        let detached_serials = self.active_serials.split_off(pos + 1);
        let restores = roots.input.levels.restores.saturating_add(1);
        let saved_roots = std::mem::replace(roots, snapshot_roots.clone());
        roots.input.levels.restores = restores;
        self.fork = Some(CommandTimelineFork {
            prefix_serial: serial,
            saved_roots,
            detached_serials,
            candidate_serials: Vec::new(),
        });
    }

    fn reject_checkpoint_candidate(&mut self, roots: &mut CommandStateRoots) {
        let fork = self
            .fork
            .take()
            .expect("command rejection requires a candidate fork");
        let restores = roots.input.levels.restores.saturating_add(1);
        *roots = fork.saved_roots;
        roots.input.levels.restores = restores;
        self.active_serials.extend(fork.detached_serials);
    }

    fn accept_checkpoint_candidate(&mut self) {
        let fork = self
            .fork
            .take()
            .expect("command acceptance requires a candidate fork");
        self.active_serials.extend(fork.candidate_serials);
    }

    fn release_frame(&mut self, serial: u32) -> bool {
        if self.fork.is_some() {
            return false;
        }
        let Some(pos) = self.active_serials.iter().position(|&s| s == serial) else {
            return false;
        };
        self.active_serials.remove(pos);
        self.frames_released = self.frames_released.saturating_add(1);
        true
    }

    pub(crate) fn rehome_fork_saved_roots(
        &mut self,
        accepted: &[u8],
        bytes: std::sync::Arc<[u8]>,
        old_start: usize,
        old_end: usize,
        new_end: usize,
    ) -> Result<bool, crate::SourceRegistrationError> {
        let Some(fork) = &mut self.fork else {
            return Ok(false);
        };
        fork.saved_roots
            .input
            .levels
            .rehome_generated_source(accepted, bytes, old_start, old_end, new_end)
    }

    fn live_frame_count(&self) -> usize {
        self.active_serials.len()
            + self
                .fork
                .as_ref()
                .map_or(0, |fork| fork.candidate_serials.len())
    }

    fn frame_capacity(&self) -> usize {
        self.active_serials.capacity()
    }

    fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>().saturating_add(
            self.active_serials
                .capacity()
                .saturating_mul(std::mem::size_of::<u32>()),
        )
    }
}

/// Command-owner evidence produced when aggregate checkpoint history releases
/// one summary.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[doc(hidden)]
pub struct CommandCheckpointReleaseReceipt {
    timeline_frames_live: usize,
    timeline_frame_capacity: usize,
    timeline_frames_released: u64,
    command_journal_chunks_released: usize,
    logical_stack_chunks_released: usize,
}

impl CommandCheckpointReleaseReceipt {
    #[must_use]
    pub const fn timeline_frames_live(self) -> usize {
        self.timeline_frames_live
    }

    #[must_use]
    pub const fn timeline_frame_capacity(self) -> usize {
        self.timeline_frame_capacity
    }

    #[must_use]
    pub const fn timeline_frames_released(self) -> u64 {
        self.timeline_frames_released
    }

    #[must_use]
    pub const fn command_journal_chunks_released(self) -> usize {
        self.command_journal_chunks_released
    }

    #[must_use]
    pub const fn logical_stack_chunks_released(self) -> usize {
        self.logical_stack_chunks_released
    }
}

/// Coarse generation plus reference-counted command roots retained by one
/// command snapshot or summary.
pub struct CommandGenerationOwner {
    generation: GenerationOwner,
    timeline_owner: u64,
    serial: u32,
    roots: Rc<CommandStateRoots>,
}

impl Clone for CommandGenerationOwner {
    fn clone(&self) -> Self {
        Self {
            generation: self.generation.clone(),
            timeline_owner: self.timeline_owner,
            serial: self.serial,
            roots: Rc::clone(&self.roots),
        }
    }
}

impl fmt::Debug for CommandGenerationOwner {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("CommandGenerationOwner(..)")
    }
}

impl CommandGenerationOwner {
    fn new(
        generation: GenerationOwner,
        timeline_owner: u64,
        serial: u32,
        roots: Rc<CommandStateRoots>,
    ) -> Self {
        Self {
            generation,
            timeline_owner,
            serial,
            roots,
        }
    }

    pub(crate) fn addresses(&self, generation: &GenerationOwner, timeline_owner: u64) -> bool {
        self.generation.same_generation(generation) && self.timeline_owner == timeline_owner
    }

    fn checkpoint_owner_id(&self) -> tex_state::CheckpointOwnerId {
        self.generation.checkpoint_owner_id()
    }

    fn addresses_cursor(&self, cursor: CommandSnapshotCursor) -> bool {
        let serial = cursor.timeline_serial();
        serial != 0 && self.serial == serial
    }
}

/// Chronological serial paired with one retained command snapshot or summary.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct CommandSnapshotCursor {
    timeline_serial: u32,
}

impl CommandSnapshotCursor {
    #[must_use]
    pub const fn new(timeline_serial: u32) -> Self {
        Self { timeline_serial }
    }

    #[must_use]
    pub const fn command_journal(self) -> u32 {
        self.timeline_serial
    }

    const fn timeline_serial(self) -> u32 {
        self.timeline_serial
    }
}

/// Exact in-session command snapshot for one admitted generation.
pub struct CommandStateSnapshot<Owner = CommandGenerationOwner> {
    generation: Owner,
    cursor: CommandSnapshotCursor,
}

impl<Owner: Clone> Clone for CommandStateSnapshot<Owner> {
    fn clone(&self) -> Self {
        Self {
            generation: self.generation.clone(),
            cursor: self.cursor,
        }
    }
}

impl<Owner: fmt::Debug> fmt::Debug for CommandStateSnapshot<Owner> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CommandStateSnapshot")
            .field("generation", &self.generation)
            .field("cursor", &self.cursor)
            .finish()
    }
}

impl<Owner> CommandStateSnapshot<Owner> {
    #[must_use]
    pub(crate) const fn new(generation: Owner, cursor: CommandSnapshotCursor) -> Self {
        Self { generation, cursor }
    }

    #[must_use]
    pub const fn cursor(&self) -> CommandSnapshotCursor {
        self.cursor
    }

    #[must_use]
    pub(crate) const fn generation(&self) -> &Owner {
        &self.generation
    }
}

impl CommandStateSnapshot {
    #[must_use]
    pub(crate) fn addresses(&self, generation: &GenerationOwner, timeline_owner: u64) -> bool {
        self.generation.addresses(generation, timeline_owner)
    }
}

/// Move-only rollback point for a synchronous nested command episode.
pub struct TransientCommandSnapshot {
    generation: GenerationOwner,
    timeline_owner: u64,
    serial: u32,
    roots: Box<CommandStateRoots>,
    scratch: crate::execution_scratch::ExecutionScratchTransientMark,
}

impl fmt::Debug for TransientCommandSnapshot {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TransientCommandSnapshot")
            .field("timeline_owner", &self.timeline_owner)
            .field("serial", &self.serial)
            .finish()
    }
}

impl TransientCommandSnapshot {
    fn addresses(&self, generation: &GenerationOwner, timeline_owner: u64) -> bool {
        self.generation.same_generation(generation) && self.timeline_owner == timeline_owner
    }
}

/// Restartable command state retained at a named in-session boundary.
pub struct CommandSummary<Owner = CommandGenerationOwner> {
    generation: Owner,
    cursor: CommandSnapshotCursor,
    profile_fingerprint: u64,
    root_source_anchor: Option<u64>,
    reachable_state_identity_root: Option<u64>,
    retained_owner_bytes: usize,
}

impl<Owner: Clone> Clone for CommandSummary<Owner> {
    fn clone(&self) -> Self {
        Self {
            generation: self.generation.clone(),
            cursor: self.cursor,
            profile_fingerprint: self.profile_fingerprint,
            root_source_anchor: self.root_source_anchor,
            reachable_state_identity_root: self.reachable_state_identity_root,
            retained_owner_bytes: self.retained_owner_bytes,
        }
    }
}

impl<Owner: fmt::Debug> fmt::Debug for CommandSummary<Owner> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CommandSummary")
            .field("generation", &self.generation)
            .field("cursor", &self.cursor)
            .field("profile_fingerprint", &self.profile_fingerprint)
            .field("root_source_anchor", &self.root_source_anchor)
            .finish()
    }
}

impl<Owner> CommandSummary<Owner> {
    #[must_use]
    pub(crate) const fn new(
        generation: Owner,
        cursor: CommandSnapshotCursor,
        profile_fingerprint: u64,
        root_source_anchor: Option<u64>,
        reachable_state_identity_root: Option<u64>,
        retained_owner_bytes: usize,
    ) -> Self {
        Self {
            generation,
            cursor,
            profile_fingerprint,
            root_source_anchor,
            reachable_state_identity_root,
            retained_owner_bytes,
        }
    }

    #[must_use]
    pub const fn cursor(&self) -> CommandSnapshotCursor {
        self.cursor
    }

    #[must_use]
    pub const fn profile_fingerprint(&self) -> u64 {
        self.profile_fingerprint
    }

    #[must_use]
    pub const fn root_source_anchor(&self) -> Option<u64> {
        self.root_source_anchor
    }

    #[must_use]
    pub const fn reachable_state_identity_root(&self) -> Option<u64> {
        self.reachable_state_identity_root
    }

    #[must_use]
    pub const fn retained_owner_bytes(&self) -> usize {
        self.retained_owner_bytes
    }

    #[must_use]
    pub(crate) const fn generation(&self) -> &Owner {
        &self.generation
    }

    #[cfg(test)]
    #[must_use]
    pub(crate) fn into_parts(
        self,
    ) -> (
        Owner,
        CommandSnapshotCursor,
        u64,
        Option<u64>,
        Option<u64>,
        usize,
    ) {
        (
            self.generation,
            self.cursor,
            self.profile_fingerprint,
            self.root_source_anchor,
            self.reachable_state_identity_root,
            self.retained_owner_bytes,
        )
    }
}

impl CommandSummary {
    /// Returns the coarse generation id used only to deduplicate accounting.
    #[must_use]
    pub fn checkpoint_owner_id(&self) -> tex_state::CheckpointOwnerId {
        self.generation.checkpoint_owner_id()
    }

    /// Rehomes a retained editor-root backing and shifts source offsets inside
    /// this detached command summary after suffix adoption.
    pub fn rehome_generated_source(
        &mut self,
        accepted: &[u8],
        bytes: std::sync::Arc<[u8]>,
        old_start: usize,
        old_end: usize,
        new_end: usize,
    ) -> Result<bool, crate::SourceRegistrationError> {
        let roots = Rc::make_mut(&mut self.generation.roots);
        let rebound = roots
            .input
            .levels
            .rehome_generated_source(accepted, bytes, old_start, old_end, new_end)?;
        if rebound {
            self.root_source_anchor = roots.input.levels.iter().find_map(|level| {
                let crate::input::InputLevel::Source(source) = level else {
                    return None;
                };
                Some(source.slot.cursor.next_physical_offset)
            });
        }
        Ok(rebound)
    }
}

/// The first nonquiescent command-state class preventing summary publication.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum CommandSummaryError {
    ConditionalSkip,
    MacroMatch,
    DefinitionScan,
    AlignmentScan,
    AbsorbingScan,
    ExpansionActive,
    AlignmentTemplateActive,
    SuspendedAlignment,
    LiveTokenBuilder,
    LiveRollbackRoot,
    ScannerWarningContext,
    PendingSemanticDiagnostic,
    ResourceSuspension,
    AttemptSuspended,
    TimelineCapacity,
    GenerationUnavailable,
    CheckpointIneligible,
}

impl fmt::Display for CommandSummaryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::ConditionalSkip => "conditional skipping is active",
            Self::MacroMatch => "macro argument matching is active",
            Self::DefinitionScan => "definition scanning is active",
            Self::AlignmentScan => "alignment scanning is active",
            Self::AbsorbingScan => "balanced token absorption is active",
            Self::ExpansionActive => "command expansion is active",
            Self::AlignmentTemplateActive => "alignment template delivery is active",
            Self::SuspendedAlignment => "an alignment delivery context is suspended",
            Self::LiveTokenBuilder => "a semantic token builder is live",
            Self::LiveRollbackRoot => "a temporary rollback root is live",
            Self::ScannerWarningContext => "scanner warning context remains installed",
            Self::PendingSemanticDiagnostic => {
                "a command semantic diagnostic is awaiting executor delivery"
            }
            Self::ResourceSuspension => "a command resource request is pending",
            Self::AttemptSuspended => "the command attempt is owned by a suspension",
            Self::TimelineCapacity => "the command checkpoint timeline is full",
            Self::GenerationUnavailable => "the command generation is unavailable",
            Self::CheckpointIneligible => {
                "the state checkpoint boundary is inside a TeX group or transaction"
            }
        })
    }
}

impl std::error::Error for CommandSummaryError {}

/// Validation failure for one in-session command-root restore.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CommandRestoreError {
    Profile(CommandProfileMismatch),
    ForeignGeneration,
    InvalidCursor,
}

impl fmt::Display for CommandRestoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Profile(error) => error.fmt(formatter),
            Self::ForeignGeneration => {
                formatter.write_str("the command checkpoint belongs to another generation")
            }
            Self::InvalidCursor => formatter.write_str("the command checkpoint cursor is invalid"),
        }
    }
}

impl std::error::Error for CommandRestoreError {}

/// Fully validated command-root switch. Applying it cannot fail.
pub struct PreparedCommandRestore {
    timeline_owner: u64,
    serial: u32,
    roots: Rc<CommandStateRoots>,
}

/// Fully validated command-root switch within the current checkpoint fork.
pub struct PreparedCommandReplayRestore {
    restore: PreparedCommandRestore,
}

#[cfg(test)]
#[path = "snapshot/tests.rs"]
mod tests;
