//! Named-checkpoint publication and command-owner settlement.

use super::*;

impl CommandState {
    #[doc(hidden)]
    pub fn checkpoint_candidate_active(&self) -> bool {
        self.timeline.checkpoint_candidate_active()
    }

    /// Moves the returned command-root loan into one candidate and restores the
    /// accepted summary's exact logical prefix.
    #[doc(hidden)]
    pub fn fork_summary(
        mut command: Self,
        summary: &CommandSummary,
        source: &Universe,
        destination: &Universe,
    ) -> Result<Self, CommandRestoreError> {
        let source_generation = source
            .generation_owner()
            .map_err(|_| CommandRestoreError::ForeignGeneration)?;
        let destination_generation = destination
            .generation_owner()
            .map_err(|_| CommandRestoreError::ForeignGeneration)?;
        if !summary
            .generation()
            .addresses(&source_generation, command.timeline.owner)
            || !source_generation.same_generation(&destination_generation)
        {
            return Err(CommandRestoreError::ForeignGeneration);
        }
        let restore = command.resolve_restore(summary.generation(), summary.cursor())?;
        command
            .profile()
            .validate_fingerprint(
                CommandProfileBoundary::Summary,
                CommandProfileFingerprint::from_u64(summary.profile_fingerprint()),
            )
            .map_err(CommandRestoreError::Profile)?;
        command.begin_prepared_candidate(restore);
        Ok(command)
    }

    /// Reports whether the live command machine can publish one named
    /// boundary without retaining a scanner, delivery, or attempt owner.
    #[must_use]
    pub fn named_boundary_is_quiescent(&self) -> bool {
        self.validate_summary_quiescence().is_ok()
    }

    /// Reports whether the terminal format boundary can discard the remaining
    /// command-only state without abandoning an active scanner or attempt.
    #[must_use]
    pub fn format_dump_is_quiescent(&self) -> bool {
        self.validate_format_dump_quiescence().is_ok()
    }

    /// Drops the command-only remainder of one successfully captured terminal
    /// format boundary.
    pub fn close_format_dump_boundary(&mut self) {
        assert!(
            self.format_dump_is_quiescent(),
            "terminal format closure requires quiescent command state"
        );
        self.roots = crate::state::CommandStateRoots::default();
        self.timeline = CommandTimeline::default();
        self.scratch = crate::execution_scratch::ExecutionScratch::default();
        self.synchronize_delivery_mode_roots();
    }

    fn validate_summary_quiescence(&self) -> Result<(), CommandSummaryError> {
        self.validate_format_dump_quiescence()?;
        if self.transient.active_expansion_depth != 0
            || self.input.levels.active_macro_bodies() != 0
            || !self.replay_completions.is_empty()
        {
            return Err(CommandSummaryError::ExpansionActive);
        }
        Ok(())
    }

    fn validate_format_dump_quiescence(&self) -> Result<(), CommandSummaryError> {
        match self.scanner.status() {
            ScannerStatus::Normal => {}
            ScannerStatus::Skipping { .. } => return Err(CommandSummaryError::ConditionalSkip),
            ScannerStatus::Defining { .. } => return Err(CommandSummaryError::DefinitionScan),
            ScannerStatus::Matching { .. } => return Err(CommandSummaryError::MacroMatch),
            ScannerStatus::Aligning { .. } => return Err(CommandSummaryError::AlignmentScan),
            ScannerStatus::Absorbing { .. } => return Err(CommandSummaryError::AbsorbingScan),
        }
        if self.scanner.warning().is_some() {
            return Err(CommandSummaryError::ScannerWarningContext);
        }
        if !self.semantic_diagnostics.is_empty() {
            return Err(CommandSummaryError::PendingSemanticDiagnostic);
        }
        if self.pending_input_open.is_some() {
            return Err(CommandSummaryError::ResourceSuspension);
        }
        if self.alignment.active_alignment.is_some() || self.alignment.active_cell.is_some() {
            return Err(CommandSummaryError::AlignmentTemplateActive);
        }
        if !self.alignment.suspended.is_empty() || !self.alignment.align_stack.is_empty() {
            return Err(CommandSummaryError::SuspendedAlignment);
        }
        if !self.transient.builders.is_empty() {
            return Err(CommandSummaryError::LiveTokenBuilder);
        }
        if !self.transient.rollback_roots.is_empty() {
            return Err(CommandSummaryError::LiveRollbackRoot);
        }
        if !self.scratch.is_quiescent() {
            return Err(CommandSummaryError::AttemptSuspended);
        }
        Ok(())
    }

    fn resolve_restore(
        &self,
        owner: &CommandGenerationOwner,
        cursor: CommandSnapshotCursor,
    ) -> Result<PreparedCommandRestore, CommandRestoreError> {
        let serial = cursor.timeline_serial();
        if !owner.addresses_cursor(cursor)
            || owner.timeline_owner != self.timeline.owner
            || !self.timeline.is_live(serial)
        {
            return Err(CommandRestoreError::InvalidCursor);
        }
        Ok(PreparedCommandRestore {
            timeline_owner: self.timeline.owner,
            serial,
            roots: Rc::clone(&owner.roots),
        })
    }

    fn begin_prepared_candidate(&mut self, restore: PreparedCommandRestore) {
        debug_assert_eq!(restore.timeline_owner, self.timeline.owner);
        self.timeline
            .begin_checkpoint_candidate(restore.serial, &restore.roots, &mut self.roots);
        self.synchronize_delivery_mode_roots();
    }

    /// Consumes the sole physical command owner and opens its prevalidated
    /// candidate transaction at `restore`.
    #[doc(hidden)]
    pub fn begin_checkpoint_candidate(mut self, restore: PreparedCommandRestore) -> Self {
        self.begin_prepared_candidate(restore);
        self
    }

    #[doc(hidden)]
    pub fn reject_checkpoint_candidate(&mut self) {
        self.timeline.reject_checkpoint_candidate(&mut self.roots);
        self.synchronize_delivery_mode_roots();
    }

    #[doc(hidden)]
    pub fn accept_checkpoint_candidate(&mut self) {
        self.timeline.accept_checkpoint_candidate();
    }

    /// Captures one exact in-session command position.
    pub fn snapshot(
        &mut self,
        universe: &Universe,
    ) -> Result<CommandStateSnapshot, CommandSummaryError> {
        let generation = universe
            .generation_owner()
            .map_err(|_| CommandSummaryError::GenerationUnavailable)?;
        let cursor = self.timeline.retain()?;
        let roots = Rc::new(self.roots.clone());
        Ok(CommandStateSnapshot::new(
            CommandGenerationOwner::new(
                generation,
                self.timeline.owner,
                cursor.timeline_serial(),
                roots,
            ),
            cursor,
        ))
    }

    /// Captures a move-only rollback point inside one live operation.
    pub fn transient_snapshot(
        &mut self,
        universe: &Universe,
    ) -> Result<TransientCommandSnapshot, CommandSummaryError> {
        let generation = universe
            .generation_owner()
            .map_err(|_| CommandSummaryError::GenerationUnavailable)?;
        let scratch = self.scratch.begin_transient();
        Ok(TransientCommandSnapshot {
            generation,
            timeline_owner: self.timeline.owner,
            serial: self.timeline.next_serial,
            roots: Box::new(self.roots.clone()),
            scratch,
        })
    }

    /// Publishes a named-boundary summary.
    pub fn publish_summary(
        &mut self,
        universe: &Universe,
    ) -> Result<CommandSummary, CommandSummaryError> {
        self.validate_summary_quiescence()?;
        let generation = universe
            .generation_owner()
            .map_err(|_| CommandSummaryError::GenerationUnavailable)?;
        let cursor = self.timeline.retain()?;
        let root_source_anchor = self.input.levels.iter().find_map(|level| {
            let crate::input::InputLevel::Source(source) = level else {
                return None;
            };
            Some(source.slot.cursor.next_physical_offset)
        });
        let retained_owner_bytes = self
            .roots
            .retained_bytes()
            .saturating_add(self.timeline.retained_bytes());
        let roots = Rc::new(self.roots.clone());
        Ok(CommandSummary::new(
            CommandGenerationOwner::new(
                generation,
                self.timeline.owner,
                cursor.timeline_serial(),
                roots,
            ),
            cursor,
            self.checkpoint_profile_fingerprint().get(),
            root_source_anchor,
            self.reachable_state_identity_root(),
            retained_owner_bytes,
        ))
    }

    /// Enables bounded command-root publication before incremental execution.
    #[doc(hidden)]
    pub fn enable_reachable_state_identity(&mut self) -> bool {
        if self.roots.reachable_state_identity_enabled {
            return true;
        }
        if !self.roots.replay_completions.is_empty() {
            return false;
        }
        self.roots.reachable_state_identity_enabled = true;
        true
    }

    fn reachable_state_identity_root(&self) -> Option<u64> {
        self.roots
            .reachable_state_identity_enabled
            .then(|| bounded_command_identity(&self.roots))
    }

    /// Validates every command owner, profile, and cursor without mutating
    /// the destination.
    pub fn prepare_summary_restore(
        &self,
        summary: &CommandSummary,
        universe: &Universe,
    ) -> Result<PreparedCommandRestore, CommandRestoreError> {
        self.profile()
            .validate_fingerprint(
                CommandProfileBoundary::Summary,
                CommandProfileFingerprint::from_u64(summary.profile_fingerprint()),
            )
            .map_err(CommandRestoreError::Profile)?;
        let generation = universe
            .generation_owner()
            .map_err(|_| CommandRestoreError::ForeignGeneration)?;
        if !summary
            .generation()
            .addresses(&generation, self.timeline.owner)
        {
            return Err(CommandRestoreError::ForeignGeneration);
        }
        self.resolve_restore(summary.generation(), summary.cursor())
    }

    /// Validates a retained summary against the current candidate fork.
    pub fn prepare_summary_restore_after_replay(
        &self,
        summary: &CommandSummary,
        universe: &Universe,
    ) -> Result<PreparedCommandReplayRestore, CommandRestoreError> {
        let restore = self.prepare_summary_restore(summary, universe)?;
        if !self.timeline.can_restore_current(restore.serial) {
            return Err(CommandRestoreError::InvalidCursor);
        }
        Ok(PreparedCommandReplayRestore { restore })
    }

    /// Applies one current-candidate replay restore after aggregate preflight.
    pub fn apply_prepared_replay_restore(
        &mut self,
        prepared: PreparedCommandReplayRestore,
    ) -> Result<(), CommandRestoreError> {
        let restore = prepared.restore;
        if restore.timeline_owner != self.timeline.owner {
            return Err(CommandRestoreError::ForeignGeneration);
        }
        if !self
            .timeline
            .restore_current_roots(restore.serial, &restore.roots, &mut self.roots)
        {
            return Err(CommandRestoreError::InvalidCursor);
        }
        self.synchronize_delivery_mode_roots();
        Ok(())
    }

    /// Revalidates the destination, then installs one prepared command root.
    pub fn apply_prepared_restore(
        &mut self,
        restore: PreparedCommandRestore,
    ) -> Result<(), CommandRestoreError> {
        if restore.timeline_owner != self.timeline.owner {
            return Err(CommandRestoreError::ForeignGeneration);
        }
        if !self
            .timeline
            .restore_roots(restore.serial, &restore.roots, &mut self.roots)
        {
            return Err(CommandRestoreError::InvalidCursor);
        }
        self.synchronize_delivery_mode_roots();
        Ok(())
    }

    /// Validates and restores one named-boundary summary atomically.
    pub fn restore_summary(
        &mut self,
        summary: &CommandSummary,
        universe: &Universe,
    ) -> Result<(), CommandRestoreError> {
        let restore = self.prepare_summary_restore(summary, universe)?;
        self.apply_prepared_restore(restore)
    }

    /// Validates one aggregate checkpoint-history release against this command
    /// owner and removes the released serial from the active lineage.
    #[doc(hidden)]
    pub fn release_checkpoint_summary(
        &mut self,
        released: &CommandSummary,
        oldest_retained: Option<&CommandSummary>,
    ) -> Result<CommandCheckpointReleaseReceipt, CommandRestoreError> {
        if released.generation().timeline_owner != self.timeline.owner
            || oldest_retained
                .is_some_and(|oldest| oldest.generation().timeline_owner != self.timeline.owner)
        {
            return Err(CommandRestoreError::ForeignGeneration);
        }
        let _ = self.resolve_restore(released.generation(), released.cursor())?;
        if let Some(oldest) = oldest_retained {
            let _ = self.resolve_restore(oldest.generation(), oldest.cursor())?;
        }
        if !self
            .timeline
            .release_frame(released.cursor().timeline_serial())
        {
            return Err(CommandRestoreError::InvalidCursor);
        }
        Ok(CommandCheckpointReleaseReceipt {
            timeline_frames_live: self.timeline.live_frame_count(),
            timeline_frame_capacity: self.timeline.frame_capacity(),
            timeline_frames_released: self.timeline.frames_released,
            command_journal_chunks_released: 0,
            logical_stack_chunks_released: 0,
        })
    }

    /// Validates an exact operation snapshot without changing live command
    /// roots or attempt storage.
    pub fn prepare_snapshot_restore(
        &self,
        snapshot: &CommandStateSnapshot,
        universe: &Universe,
    ) -> Result<PreparedCommandRestore, CommandRestoreError> {
        let generation = universe
            .generation_owner()
            .map_err(|_| CommandRestoreError::ForeignGeneration)?;
        if !snapshot.addresses(&generation, self.timeline.owner) {
            return Err(CommandRestoreError::ForeignGeneration);
        }
        let restore = self.resolve_restore(snapshot.generation(), snapshot.cursor())?;
        self.profile()
            .validate_fingerprint(CommandProfileBoundary::Snapshot, self.profile.fingerprint())
            .map_err(CommandRestoreError::Profile)?;
        Ok(restore)
    }

    /// Restores one exact operation snapshot after complete validation.
    pub fn rollback(
        &mut self,
        snapshot: &CommandStateSnapshot,
        universe: &Universe,
    ) -> Result<(), CommandRestoreError> {
        let restore = self.prepare_snapshot_restore(snapshot, universe)?;
        self.apply_prepared_restore(restore)
    }

    /// Consumes and restores one synchronous nested-episode rollback point.
    pub fn rollback_transient(
        &mut self,
        snapshot: TransientCommandSnapshot,
        universe: &Universe,
    ) -> Result<(), CommandRestoreError> {
        let generation = universe
            .generation_owner()
            .map_err(|_| CommandRestoreError::ForeignGeneration)?;
        if !snapshot.addresses(&generation, self.timeline.owner) {
            return Err(CommandRestoreError::ForeignGeneration);
        }
        self.profile()
            .validate_fingerprint(CommandProfileBoundary::Snapshot, self.profile.fingerprint())
            .map_err(CommandRestoreError::Profile)?;
        let restores = self.roots.input.levels.restores.saturating_add(1);
        self.roots = *snapshot.roots;
        self.roots.input.levels.restores = restores;
        self.timeline.truncate_after_transient(snapshot.serial);
        self.synchronize_delivery_mode_roots();
        self.scratch
            .rollback_transient(snapshot.scratch)
            .map_err(|_| CommandRestoreError::InvalidCursor)
    }

    /// Consumes one synchronous nested-episode rollback point after its
    /// mutations have committed.
    pub fn commit_transient(
        &mut self,
        snapshot: TransientCommandSnapshot,
        universe: &Universe,
    ) -> Result<(), CommandRestoreError> {
        let generation = universe
            .generation_owner()
            .map_err(|_| CommandRestoreError::ForeignGeneration)?;
        if !snapshot.addresses(&generation, self.timeline.owner) {
            return Err(CommandRestoreError::InvalidCursor);
        }
        self.scratch
            .commit_transient(snapshot.scratch)
            .map_err(|_| CommandRestoreError::InvalidCursor)
    }
}
