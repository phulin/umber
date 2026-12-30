//! Direct-operation settlement evidence and publication ownership.

use super::*;

/// Failure classification distinguishing scan/preparation failures from
/// resource-resolution failures and semantic application failures.
pub(super) enum TypedOperationError {
    Scan(ExecError),
    Resource(ExecError),
    Application(ExecError),
}

impl TypedOperationError {
    pub(super) fn into_exec_error(self) -> ExecError {
        match self {
            Self::Scan(error) | Self::Resource(error) | Self::Application(error) => error,
        }
    }
}

/// Where one command-processor episode publishes its committed records.
///
/// An episode with no observer carries `None`. The slot is still a parameter
/// of [`command_processor`] so that no episode can be constructed without
/// stating which commit buffer it belongs to.
pub(super) type ObservationSlot = Option<ObservationBuffer>;

#[derive(Clone, Copy)]
pub(super) struct OperationOutputStart {
    pub(super) outer_paragraph_was_active: bool,
    pub(super) source_role: Option<tex_command::SourceRole>,
    pub(super) artifact_count: usize,
    pub(super) effect_count: usize,
    pub(super) prepared_page_count: usize,
}

pub(super) struct DirectFailureContext {
    pub(super) operations: usize,
    pub(super) initial_artifacts: usize,
    pub(super) initial_boundaries: usize,
    pub(super) initial_effect_pos: tex_state::EffectPos,
}

/// Fixed-size rollback coordinates for one direct command operation.
///
/// Mode roots are restored first; only then may the attempt and page-arena
/// suffixes be truncated.
#[derive(Debug)]
pub(super) struct DirectOperationMark {
    pub(super) state: tex_state::StateOperation,
    pub(super) mode: crate::mode::ModeJournalCursor,
    pub(super) scratch_macro_depth: usize,
    pub(super) active_box_len: usize,
}

impl MainControl {
    /// Promotes one operation-local recoverable report at its commit seam.
    ///
    /// The candidate is moved out of the detached collector before any state
    /// or mode journal is committed. A later operation can therefore never
    /// replace it, while a rollback simply drops the collector that still
    /// owns an unpromoted candidate.
    pub(super) fn promote_first_recoverable(
        &mut self,
        stores: &mut Universe,
        diagnostic_effects: &mut DiagnosticEffects,
    ) {
        let Some(candidate) = diagnostic_effects.take_first_recoverable() else {
            return;
        };
        if self.first_recoverable_diagnostic.is_some() {
            return;
        }

        let context = &mut *stores;
        self.promote_recoverable_in_context(context, candidate);
    }

    /// Completes promotion while the caller owns the admitted command context.
    fn promote_recoverable_in_context(
        &mut self,
        context: &mut tex_state::Universe,
        candidate: tex_state::diagnostic::RecoverableDiagnostic,
    ) {
        let (
            origin,
            observed_token,
            command,
            command_operand,
            frozen_context,
            mode,
            scanner_status,
        ) = match candidate.site {
            Some(site) => (
                site.origin,
                site.observed_token.map(observed_token_from_site),
                site.command,
                site.command_operand,
                site.context.map(|context| crate::FrozenDiagnosticContext {
                    cause_kind: candidate.kind,
                    input_frame_count: context.input_frame_count,
                    input_frame_tail: context.input_frame_tail,
                    group_depth: context.group_depth,
                    group_tail: context
                        .group_tail
                        .into_iter()
                        .map(|group| crate::FrozenDiagnosticGroup {
                            kind: group.kind,
                            entered_line: group.entered_line,
                        })
                        .collect(),
                }),
                diagnostic_mode(site.mode),
                site.scanner_status,
            ),
            None => (None, None, None, None, None, Mode::Vertical, "normal"),
        };
        let frozen_origin =
            origin.and_then(|origin| crate::error::freeze_diagnostic_origin(context, origin));
        let arguments = candidate
            .arguments
            .into_iter()
            .map(|argument| match argument {
                tex_state::diagnostic::RecoverableDiagnosticArgument::Name(value) => {
                    tex_command::DiagnosticArgument::Name(value)
                }
                tex_state::diagnostic::RecoverableDiagnosticArgument::Token(value) => {
                    tex_command::DiagnosticArgument::Token(observed_token_from_site(value))
                }
            })
            .collect();
        self.first_recoverable_diagnostic = Some(Box::new(crate::FirstRecoverableDiagnostic {
            kind: candidate.kind,
            message: candidate.message,
            arguments,
            command,
            command_operand,
            observed_token,
            origin: frozen_origin,
            context: frozen_context,
            mode,
            scanner_status,
            interaction: candidate.interaction,
        }));
    }

    /// Moves an uncommitted candidate into the run's sole suspension owner.
    /// The operation's detached effects remain the source of truth until this
    /// handoff, so rollback paths never publish it accidentally.
    pub(super) fn retain_first_recoverable_for_retry(
        &mut self,
        diagnostic_effects: &mut DiagnosticEffects,
    ) {
        if let Some(candidate) = diagnostic_effects.take_first_recoverable() {
            assert!(
                self.pending_first_recoverable_diagnostic
                    .replace(candidate)
                    .is_none(),
                "one suspended operation owns at most one first recoverable diagnostic"
            );
        }
    }

    pub(super) fn restore_first_recoverable_after_retry(
        &mut self,
        diagnostic_effects: &mut DiagnosticEffects,
    ) {
        if let Some(candidate) = self.pending_first_recoverable_diagnostic.take() {
            diagnostic_effects.restore_first_recoverable(candidate);
        }
    }

    pub(super) fn capture_first_causal_context(
        &mut self,
        stores: &mut Universe,
        diagnostics: &[PendingDiagnostic],
    ) {
        if self.first_causal_context.is_none()
            && let Some(cause_kind) = diagnostics.iter().find_map(PendingDiagnostic::causal_kind)
        {
            let context = &*stores;
            self.first_causal_context = Some(crate::FrozenDiagnosticContext::capture(
                &context,
                self.command.diagnostic_input_context(8),
                cause_kind,
            ));
        }
    }

    pub(super) fn capture_first_reported_command_error_context(&mut self, stores: &mut Universe) {
        if self.first_causal_context.is_none() && stores.world().error_channel().error_count() > 0 {
            let context = &*stores;
            self.first_causal_context = Some(crate::FrozenDiagnosticContext::capture(
                &context,
                self.command.diagnostic_input_context(8),
                "command-error",
            ));
        }
    }

    pub(super) fn operation_evidence_limit_error(&self) -> Option<ExecError> {
        self.operation_observations
            .as_ref()
            .and_then(ObservationBuffer::limit_error)
            .or_else(|| self.page_output_observations.limit_error())
    }

    /// Closes every live receipt category and performs the append-bound check
    /// that must precede any operation commit.
    pub(super) fn admit_observed_receipt(
        &mut self,
        stores: &Universe,
        termination: OperationTermination,
    ) -> Option<ExecError> {
        let (Some(start), Some(pending)) = (
            self.operation_receipt_start,
            self.operation_observations.as_mut(),
        ) else {
            return self.operation_evidence_limit_error();
        };
        let live_effects = stores.world().effect_records();
        let effect_base = stores
            .world()
            .effect_pos()
            .raw()
            .saturating_sub(live_effects.len().try_into().unwrap_or(u64::MAX));
        let effect_start = start
            .effect
            .saturating_sub(effect_base)
            .try_into()
            .unwrap_or(usize::MAX)
            .min(live_effects.len());
        for effect in &live_effects[effect_start..] {
            pending.record_world_effect(effect.clone());
        }
        for artifact in &stores.world().committed_artifacts()[start.artifact..] {
            pending.record_artifact(artifact.hash());
        }
        pending.receipt.set_termination(termination);
        self.operation_evidence_limit_error()
    }
}

fn observed_token_from_site(
    token: tex_state::diagnostic::DiagnosticToken,
) -> tex_command::ObservedToken {
    match token {
        tex_state::diagnostic::DiagnosticToken::Character { character, catcode } => {
            tex_command::ObservedToken::Character { character, catcode }
        }
        tex_state::diagnostic::DiagnosticToken::ControlSequence(value) => {
            tex_command::ObservedToken::ControlSequence(value)
        }
        tex_state::diagnostic::DiagnosticToken::MacroMatch => {
            tex_command::ObservedToken::MacroMatch
        }
        tex_state::diagnostic::DiagnosticToken::MacroEndMatch => {
            tex_command::ObservedToken::MacroEndMatch
        }
        tex_state::diagnostic::DiagnosticToken::Parameter(value) => {
            tex_command::ObservedToken::Parameter(value)
        }
        tex_state::diagnostic::DiagnosticToken::FrozenEndTemplate => {
            tex_command::ObservedToken::FrozenEndTemplate
        }
        tex_state::diagnostic::DiagnosticToken::FrozenEndV => {
            tex_command::ObservedToken::FrozenEndV
        }
        tex_state::diagnostic::DiagnosticToken::FrozenPrimitive(value) => {
            tex_command::ObservedToken::FrozenPrimitive(value)
        }
        tex_state::diagnostic::DiagnosticToken::FrozenOther => {
            tex_command::ObservedToken::FrozenOther
        }
    }
}

fn diagnostic_mode(mode: Option<&'static str>) -> Mode {
    match mode {
        Some("vertical mode") => Mode::Vertical,
        Some("internal vertical mode") => Mode::InternalVertical,
        Some("horizontal mode") => Mode::Horizontal,
        Some("restricted horizontal mode") => Mode::RestrictedHorizontal,
        Some("math mode") => Mode::Math,
        Some("display math mode") => Mode::DisplayMath,
        None => Mode::Vertical,
        Some(_) => Mode::Vertical,
    }
}

impl MainControl {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn episode_commit_boundary(
        &self,
        stores: &Universe,
        applied: &Result<ReplayStep, ExecError>,
        operations: usize,
        max_operations: usize,
        _initial_boundaries: usize,
        initial_effect_pos: tex_state::EffectPos,
        initial_artifacts: usize,
        initial_format_dump: bool,
        initial_diagnostic: bool,
        initial_error_count: i32,
    ) -> Option<crate::EpisodeCommitBoundary> {
        if applied.is_err() {
            return None;
        }
        if self.dumped_format.is_some() != initial_format_dump {
            return Some(crate::EpisodeCommitBoundary::Semantic(
                crate::SemanticEpisodeBarrier::Format,
            ));
        }
        if self.fatal.is_some() {
            return Some(crate::EpisodeCommitBoundary::Semantic(
                crate::SemanticEpisodeBarrier::Diagnostic,
            ));
        }
        if self.first_causal_context.is_some() != initial_diagnostic
            || stores.world().error_channel().error_count() != initial_error_count
        {
            return Some(crate::EpisodeCommitBoundary::Semantic(
                crate::SemanticEpisodeBarrier::Diagnostic,
            ));
        }
        if matches!(applied, Ok(ReplayStep::End | ReplayStep::EndOfInput)) {
            return Some(crate::EpisodeCommitBoundary::Terminal);
        }
        if stores.world().committed_artifacts().len() != initial_artifacts {
            return Some(crate::EpisodeCommitBoundary::Semantic(
                crate::SemanticEpisodeBarrier::Output,
            ));
        }
        if self.paragraph_checkpoint_cut {
            return Some(crate::EpisodeCommitBoundary::NamedCheckpoint(
                crate::EngineBoundary::OuterParagraphEnd,
            ));
        }
        if stores.world().effect_pos() != initial_effect_pos {
            return Some(crate::EpisodeCommitBoundary::Semantic(
                crate::SemanticEpisodeBarrier::Effect,
            ));
        }
        if self.operation_observations.is_some() {
            return Some(crate::EpisodeCommitBoundary::Semantic(
                crate::SemanticEpisodeBarrier::Observer,
            ));
        }
        (operations >= max_operations).then_some(crate::EpisodeCommitBoundary::SliceLimit)
    }
}

impl MainControl {
    pub(super) fn record_direct_episode_commit(
        &mut self,
        stores: &mut Universe,
        operations: usize,
        boundary: crate::EpisodeCommitBoundary,
        initial_artifacts: usize,
        _initial_boundaries: usize,
        initial_effect_pos: tex_state::EffectPos,
    ) {
        self.episode_telemetry
            .record_commit(crate::EpisodeCommit::new(
                operations
                    .try_into()
                    .expect("bounded episode operation count fits u16"),
                boundary,
            ));
        if stores.world().committed_artifacts().len() != initial_artifacts
            && boundary
                != crate::EpisodeCommitBoundary::Semantic(crate::SemanticEpisodeBarrier::Output)
        {
            self.episode_telemetry
                .record_semantic_barrier(crate::SemanticEpisodeBarrier::Output);
        }
        if stores.world().effect_pos() != initial_effect_pos
            && boundary
                != crate::EpisodeCommitBoundary::Semantic(crate::SemanticEpisodeBarrier::Effect)
        {
            self.episode_telemetry
                .record_semantic_barrier(crate::SemanticEpisodeBarrier::Effect);
        }
        self.advance_telemetry.commits += 1;
    }

    pub(super) fn begin_direct_operation(&mut self, stores: &mut Universe) -> DirectOperationMark {
        DirectOperationMark {
            state: stores.begin_state_operation(),
            mode: self.modes.begin_journal(),
            scratch_macro_depth: self.command.scratch_macro_depth(),
            active_box_len: self.boxes.active_boxes.len(),
        }
    }

    /// Settles an ordinary admitted operation and opens the next one in
    /// place. Each journal keeps its current frame when the settled operation
    /// left nothing to discard, so a run of commands that only read input or
    /// assign scalars does not re-capture every coordinate per command.
    pub(super) fn roll_admitted_direct_operation(
        &mut self,
        stores: &mut Universe,
        mark: &mut DirectOperationMark,
    ) {
        stores.roll_state_operation(&mut mark.state);
        self.modes
            .roll_journal(&mut mark.mode)
            .expect("direct operation owns the top mode journal frame");
        mark.scratch_macro_depth = self.command.scratch_macro_depth();
        mark.active_box_len = self.boxes.active_boxes.len();
    }

    pub(super) fn commit_direct_operation(
        &mut self,
        stores: &mut Universe,
        mark: DirectOperationMark,
        diagnostic_effects: &mut DiagnosticEffects,
    ) {
        self.promote_first_recoverable(stores, diagnostic_effects);
        let DirectOperationMark { state, mode, .. } = mark;
        stores.commit_state_operation(state);
        self.modes
            .commit_journal(mode)
            .expect("direct operation owns the top mode journal frame");
    }

    pub(super) fn discard_direct_operation(
        &mut self,
        stores: &mut Universe,
        mark: DirectOperationMark,
    ) {
        self.pending_mutations.clear();
        stores
            .restore_state(mark.state)
            .expect("direct operation state cursor belongs to the live generation");
        self.modes
            .rollback_journal(mark.mode)
            .expect("direct operation owns the top mode journal frame");
        // ReplayBoxes is deliberately outside Universe and ModeNest. Any box
        // construction opened inside the rejected operation belongs to the
        // same retryable suffix as those transactional roots, so discard its
        // move-only owner before replay. BoxEndGroup retains pre-existing
        // owners until its own fallible completion has succeeded, hence a
        // rollback never needs to recreate an entry below this cursor.
        self.boxes.active_boxes.truncate(mark.active_box_len);
        self.command.rollback_scratch_to(mark.scratch_macro_depth);
    }

    /// Closes the observed receipt before committing a direct operation that
    /// will return an error. The caller has already settled any terminal
    /// diagnostic effects; this seam records the operation's committed status
    /// without classifying the typed error for an outer observer.
    pub(super) fn commit_direct_operation_after_error(
        &mut self,
        stores: &mut Universe,
        operation_mark: DirectOperationMark,
        diagnostic_effects: &mut DiagnosticEffects,
        termination: OperationTermination,
    ) -> Option<ExecError> {
        let evidence_error = self.admit_observed_receipt(stores, termination);
        self.error_operation_committed = true;
        self.commit_direct_operation(stores, operation_mark, diagnostic_effects);
        evidence_error
    }

    pub(super) fn finish_direct_failure(
        &mut self,
        stores: &mut Universe,
        operation_mark: DirectOperationMark,
        error: ExecError,
        context: DirectFailureContext,
        mut diagnostic_effects: DiagnosticEffects,
    ) -> Result<StepResult, ExecError> {
        let DirectFailureContext {
            operations,
            initial_artifacts,
            initial_boundaries,
            initial_effect_pos,
        } = context;
        let error = {
            error.freeze_diagnostic_origin(stores, self.command.diagnostic_input_context(8))
        };
        // pdftex.web §32b's `pdf_error` calls TeX82 §93 `succumb`; §53's
        // shipout traversal can report that fatal after BoxEndGroup has
        // already popped the enclosing operation's pre-existing group. The
        // same state cursor is also not a retry point for an invalid output
        // artifact. Settle these output failures by commit after the nested
        // shipout has rolled back its own speculative suffix.
        if error.requires_terminal_settlement() {
            if error.is_pdftex_output_fatal() {
                Self::publish_pdf_fatal_error(stores, &error)?;
                self.observe_committed([CommandObservation::Effect(engine_termination_effect())]);
            }
            let evidence_error = self.commit_direct_operation_after_error(
                stores,
                operation_mark,
                &mut diagnostic_effects,
                OperationTermination::Failed,
            );
            self.record_direct_episode_commit(
                stores,
                operations,
                crate::EpisodeCommitBoundary::Semantic(crate::SemanticEpisodeBarrier::Diagnostic),
                initial_artifacts,
                initial_boundaries,
                initial_effect_pos,
            );
            return evidence_error.map_or(Err(error), Err);
        }
        let Some(fatal) = error.as_fatal() else {
            self.discard_direct_operation(stores, operation_mark);
            return Err(error);
        };
        self.promote_first_recoverable(stores, &mut diagnostic_effects);
        let context = self
            .command
            .output_open_context(&stores);
        crate::diagnostics::report_irrecoverable_error(stores, fatal, context);
        self.captured_fatal_origin = match &error {
            ExecError::Captured { site, frozen, .. } if fatal != FatalError::TooManyErrors => {
                Some((
                    *site,
                    frozen
                        .as_deref()
                        .and_then(|evidence| evidence.origin.clone()),
                    self.first_causal_context.clone().or_else(|| {
                        frozen
                            .as_deref()
                            .and_then(|evidence| evidence.context.clone())
                    }),
                ))
            }
            _ => None,
        };
        let mut records = Vec::with_capacity(3);
        if let Some(location) = self.command.last_diagnostic_location() {
            records.push(CommandObservation::DiagnosticLifecycle(
                tex_command::DiagnosticLifecycleRecord::Report {
                    class: tex_command::DiagnosticClass::Fatal,
                    severity: "fatal",
                    diagnostic: fatal.diagnostic(),
                    arguments: fatal.record().arguments,
                    location,
                },
            ));
        }
        records.push(CommandObservation::Diagnostic(fatal.record()));
        records.push(CommandObservation::Effect(engine_termination_effect()));
        self.observe_committed(records);
        stores
            .world_mut()
            .publish_diagnostic_effects_preserving(&mut diagnostic_effects);
        let evidence_error = self.commit_direct_operation_after_error(
            stores,
            operation_mark,
            &mut diagnostic_effects,
            OperationTermination::Fatal(fatal),
        );
        self.record_direct_episode_commit(
            stores,
            operations,
            crate::EpisodeCommitBoundary::Semantic(crate::SemanticEpisodeBarrier::Diagnostic),
            initial_artifacts,
            initial_boundaries,
            initial_effect_pos,
        );
        let terminal = self.succumb(fatal);
        evidence_error.map_or(Ok(StepResult::Progress(terminal)), Err)
    }
}

/// Borrowed execution context threaded through direct command handlers.
pub(super) struct StepEnv<'a, 'p> {
    pub(super) stores: &'a mut Universe,
    pub(super) diagnostic_effects: &'a mut DiagnosticEffects,
    pub(super) resource_provider: &'a mut Option<&'p mut dyn ResourceProvider>,
    pub(super) cursor: Option<tex_command::CommandDeliveryCursor>,
}

/// Direct execution outcome for one main-control step before settlement.
pub(super) struct StepOutcome {
    pub(super) step: ReplayStep,
    pub(super) main_loop_active: Option<bool>,
    pub(super) fires_afterassignment: bool,
    pub(super) emit_termination_effect: bool,
    pub(super) extra_observations: Vec<CommandObservation>,
}

impl StepOutcome {
    pub(super) const fn done() -> Self {
        Self {
            step: ReplayStep::Continue,
            main_loop_active: Some(false),
            fires_afterassignment: false,
            emit_termination_effect: false,
            extra_observations: Vec::new(),
        }
    }

    pub(super) const fn assignment() -> Self {
        Self {
            step: ReplayStep::Continue,
            main_loop_active: Some(false),
            fires_afterassignment: true,
            emit_termination_effect: false,
            extra_observations: Vec::new(),
        }
    }

    pub(super) const fn step(step: ReplayStep) -> Self {
        Self {
            step,
            main_loop_active: Some(false),
            fires_afterassignment: false,
            emit_termination_effect: false,
            extra_observations: Vec::new(),
        }
    }

    #[allow(dead_code)] // used by direct alignment template entry in Wave 24e
    pub(super) const fn preserve_parking() -> Self {
        Self {
            step: ReplayStep::Continue,
            main_loop_active: None,
            fires_afterassignment: false,
            emit_termination_effect: false,
            extra_observations: Vec::new(),
        }
    }
}

/// Unified post-apply settlement parameters shared by all main-control
/// execution paths.
pub(super) struct StepSettlement {
    pub(super) main_loop_active: Option<bool>,
    pub(super) pending_page_output: PendingPageOutputFacts,
    pub(super) fires_afterassignment: bool,
    pub(super) emit_termination_effect: bool,
    pub(super) extra_observations: Vec<CommandObservation>,
}

impl MainControl {
    /// Captures a transient command snapshot around a nested-operation body
    /// (`\accent` assignments or `\mathchoice` branches), rolling back on a
    /// resource suspension and committing otherwise.
    pub(super) fn with_transient_command_snapshot<R>(
        &mut self,
        stores: &mut Universe,
        f: impl FnOnce(&mut Self, &mut Universe) -> Result<R, ExecError>,
    ) -> Result<R, ExecError> {
        let snapshot = self
            .command
            .transient_snapshot(stores)
            .map_err(|_| ExecError::MissingToken {
                context: "nested operation rollback snapshot",
            })?;
        let result = f(self, stores);
        let settled = if result.as_ref().is_err_and(execution_error_is_resource) {
            self.command.rollback_transient(snapshot, stores)
        } else {
            self.command.commit_transient(snapshot, stores)
        };
        settled.map_err(|_| ExecError::MissingToken {
            context: "nested operation command settlement",
        })?;
        result
    }

    /// Runs a single synchronous command-processor scan closure, updating the
    /// delivery cursor, draining and reporting semantic diagnostics, and
    /// tagging failures as scan errors.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn run_command_scan<R>(
        &mut self,
        stores: &mut Universe,
        diagnostic_effects: &mut DiagnosticEffects,
        resource_provider: &mut Option<&mut dyn ResourceProvider>,
        cursor: &mut Option<tex_command::CommandDeliveryCursor>,
        resume_command: Option<&tex_command::CurrentCommand>,
        origin: Option<OriginId>,
        f: impl FnOnce(&mut CommandProcessor<'_>) -> Result<R, ExecError>,
    ) -> Result<R, TypedOperationError> {
        self.ensure_primitive_handles(stores);
        let mut diagnostics = Vec::new();
        let outcome = {
            let mut host_facts = ExecutorHostFacts {
                modes: &self.modes,
                pdf_ignore_depth: self.pdf_ignore_depth,
                telemetry: &mut self.episode_telemetry,
            };
            let mut processor = open_processor_with_provider(
                &mut self.command,
                self.fuel.fuel_mut(),
                &mut self.capabilities,
                &mut host_facts,
                resource_provider.as_deref_mut(),
                &mut self.declined_resource_attempt,
                &mut self.operation_observations,
                diagnostic_effects,
                stores,
            );
            processor.set_output_routine_active(self.boxes.output_routine_active);
            if let Some(delivery_cursor) = *cursor {
                processor.resume_delivery_cursor(delivery_cursor);
            }
            if let Some(command) = resume_command {
                processor.resume_current_command(command);
            }
            let result = f(&mut processor).map_err(|error| match origin {
                Some(origin) => error.capture_command_origin(origin),
                None => error,
            });
            *cursor = Some(processor.delivery_cursor());
            diagnostics.extend(
                processor
                    .take_semantic_diagnostics()
                    .into_iter()
                    .map(PendingDiagnostic::Command),
            );
            result
        };
        self.capture_first_reported_command_error_context(stores);
        self.capture_first_causal_context(stores, &diagnostics);
        if let Err(error) = outcome {
            return Err(TypedOperationError::Scan(error));
        }
        report_pending_diagnostics(stores, diagnostic_effects, diagnostics)
            .map_err(TypedOperationError::Scan)?;
        Ok(outcome.expect("checked Ok above"))
    }

    /// Variant of [`Self::run_command_scan`] that resumes `command` and moves
    /// it into the scan closure (for commands that may call `back_input`).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn run_command_scan_consuming<R>(
        &mut self,
        stores: &mut Universe,
        diagnostic_effects: &mut DiagnosticEffects,
        resource_provider: &mut Option<&mut dyn ResourceProvider>,
        cursor: &mut Option<tex_command::CommandDeliveryCursor>,
        command: tex_command::CurrentCommand,
        origin: Option<OriginId>,
        f: impl FnOnce(&mut CommandProcessor<'_>, tex_command::CurrentCommand) -> Result<R, ExecError>,
    ) -> Result<R, TypedOperationError> {
        self.ensure_primitive_handles(stores);
        let mut diagnostics = Vec::new();
        let outcome = {
            let mut host_facts = ExecutorHostFacts {
                modes: &self.modes,
                pdf_ignore_depth: self.pdf_ignore_depth,
                telemetry: &mut self.episode_telemetry,
            };
            let mut processor = open_processor_with_provider(
                &mut self.command,
                self.fuel.fuel_mut(),
                &mut self.capabilities,
                &mut host_facts,
                resource_provider.as_deref_mut(),
                &mut self.declined_resource_attempt,
                &mut self.operation_observations,
                diagnostic_effects,
                stores,
            );
            processor.set_output_routine_active(self.boxes.output_routine_active);
            if let Some(delivery_cursor) = *cursor {
                processor.resume_delivery_cursor(delivery_cursor);
            }
            processor.resume_current_command(&command);
            let result = f(&mut processor, command).map_err(|error| match origin {
                Some(origin) => error.capture_command_origin(origin),
                None => error,
            });
            *cursor = Some(processor.delivery_cursor());
            diagnostics.extend(
                processor
                    .take_semantic_diagnostics()
                    .into_iter()
                    .map(PendingDiagnostic::Command),
            );
            result
        };
        self.capture_first_reported_command_error_context(stores);
        self.capture_first_causal_context(stores, &diagnostics);
        if let Err(error) = outcome {
            return Err(TypedOperationError::Scan(error));
        }
        report_pending_diagnostics(stores, diagnostic_effects, diagnostics)
            .map_err(TypedOperationError::Scan)?;
        Ok(outcome.expect("checked Ok above"))
    }

    /// Concise [`Self::run_command_scan`] wrapper mapping [`CommandError`] to
    /// [`ExecError`] automatically via [`StepEnv`].
    pub(super) fn scan_cmd<R>(
        &mut self,
        env: &mut StepEnv<'_, '_>,
        command: Option<&tex_command::CurrentCommand>,
        origin: OriginId,
        f: impl FnOnce(&mut CommandProcessor<'_>) -> Result<R, CommandError>,
    ) -> Result<R, TypedOperationError> {
        self.run_command_scan(
            env.stores,
            env.diagnostic_effects,
            env.resource_provider,
            &mut env.cursor,
            command,
            Some(origin),
            |processor| f(processor).map_err(command_error),
        )
    }

    /// Concise [`Self::run_command_scan`] wrapper accepting [`ExecError`] via
    /// [`StepEnv`].
    pub(super) fn scan_exec<R>(
        &mut self,
        env: &mut StepEnv<'_, '_>,
        command: Option<&tex_command::CurrentCommand>,
        origin: OriginId,
        f: impl FnOnce(&mut CommandProcessor<'_>) -> Result<R, ExecError>,
    ) -> Result<R, TypedOperationError> {
        self.run_command_scan(
            env.stores,
            env.diagnostic_effects,
            env.resource_provider,
            &mut env.cursor,
            command,
            Some(origin),
            f,
        )
    }

    /// Concise [`Self::run_command_scan_consuming`] wrapper via [`StepEnv`].
    pub(super) fn scan_consuming<R>(
        &mut self,
        env: &mut StepEnv<'_, '_>,
        command: tex_command::CurrentCommand,
        origin: OriginId,
        f: impl FnOnce(&mut CommandProcessor<'_>, tex_command::CurrentCommand) -> Result<R, ExecError>,
    ) -> Result<R, TypedOperationError> {
        self.run_command_scan_consuming(
            env.stores,
            env.diagnostic_effects,
            env.resource_provider,
            &mut env.cursor,
            command,
            Some(origin),
            f,
        )
    }

    /// TeX82 §§1064–1066 `off_save` input recovery + diagnostic report.
    pub(super) fn execute_off_save(
        &mut self,
        command: tex_command::CurrentCommand,
        innermost_group: Option<GroupKind>,
        origin: OriginId,
        env: &mut StepEnv<'_, '_>,
    ) -> Result<StepOutcome, TypedOperationError> {
        enum OffSaveAction {
            Drop(Token),
            Insert(OffSaveCloser),
        }
        let action = self.scan_consuming(env, command, origin, |processor, command| {
            let Some(kind) = innermost_group else {
                let token = command.spelling().semantic_token();
                processor.report_off_save_bottom_drop(&command);
                return Ok(OffSaveAction::Drop(token));
            };
            match kind {
                GroupKind::SemiSimple => {
                    let endgroup = processor
                        .frozen_primitive_token("endgroup")
                        .map_err(command_error)?;
                    processor
                        .recover_off_save(command, &[endgroup])
                        .map_err(command_error)?;
                    Ok(OffSaveAction::Insert(OffSaveCloser::EndGroup))
                }
                GroupKind::MathShift => {
                    let dollar = Token::Char {
                        ch: '$',
                        cat: Catcode::MathShift,
                    };
                    processor
                        .recover_off_save(command, &[dollar])
                        .map_err(command_error)?;
                    Ok(OffSaveAction::Insert(OffSaveCloser::MathShift))
                }
                GroupKind::MathLeft => {
                    let right = processor
                        .frozen_primitive_token("right")
                        .map_err(command_error)?;
                    let dot = Token::Char {
                        ch: '.',
                        cat: Catcode::Other,
                    };
                    processor
                        .recover_off_save(command, &[right, dot])
                        .map_err(command_error)?;
                    Ok(OffSaveAction::Insert(OffSaveCloser::NullRight))
                }
                _ => {
                    let right_brace = Token::Char {
                        ch: '}',
                        cat: Catcode::EndGroup,
                    };
                    processor
                        .recover_off_save(command, &[right_brace])
                        .map_err(command_error)?;
                    Ok(OffSaveAction::Insert(OffSaveCloser::RightBrace))
                }
            }
        })?;
        match action {
            OffSaveAction::Insert(closer) => {
                env.stores
                    .world_mut()
                    .publish_diagnostic_effects_preserving(env.diagnostic_effects);
                let context = self.command.output_open_context(env.stores);
                let mut report = env.stores.print_err("Missing ");
                closer.print(&mut report);
                report
                    .print(" inserted")
                    .help(&OFF_SAVE_HELP)
                    .context(context);
                report
                    .error()
                    .defer_recovery(env.diagnostic_effects)
                    .map_err(|e| TypedOperationError::Application(e.into()))?;
            }
            OffSaveAction::Drop(token) => {
                let name = tex_command::command_token_text(env.stores, token);
                let context = self.command.output_open_context(env.stores);
                crate::error_report::report_error(
                    env.stores,
                    env.diagnostic_effects,
                    &format!("Extra {name}"),
                    &["Things are pretty mixed up, but I think the worst is over."],
                    context,
                )
                .map_err(TypedOperationError::Application)?;
            }
        }
        Ok(StepOutcome::done())
    }

    /// TeX82 §1047 `insert_dollar_sign` recovery + diagnostic report.
    pub(super) fn execute_missing_math_shift(
        &mut self,
        command: tex_command::CurrentCommand,
        origin: OriginId,
        env: &mut StepEnv<'_, '_>,
    ) -> Result<StepOutcome, TypedOperationError> {
        self.scan_consuming(env, command, origin, |processor, command| {
            processor
                .recover_missing_math_shift(command)
                .map_err(command_error)
        })?;
        self.report_missing_math_shift_now(env.stores, env.diagnostic_effects)?;
        Ok(StepOutcome::done())
    }

    pub(super) fn report_missing_math_shift_now(
        &self,
        stores: &mut Universe,
        diagnostic_effects: &mut DiagnosticEffects,
    ) -> Result<(), TypedOperationError> {
        let context = self.command.output_open_context(stores);
        crate::error_report::report_error(
            stores,
            diagnostic_effects,
            "Missing $ inserted",
            &[
                "I've inserted a begin-math/end-math symbol since I think",
                "you left one out. Proceed, with fingers crossed.",
            ],
            context,
        )
        .map_err(TypedOperationError::Application)
    }

    pub(super) fn report_missing_alignment_cr_now(
        &self,
        stores: &mut Universe,
        diagnostic_effects: &mut DiagnosticEffects,
    ) -> Result<(), TypedOperationError> {
        let context = self.command.output_open_context(stores);
        crate::error_report::report_error(
            stores,
            diagnostic_effects,
            "Missing \\cr inserted",
            &["I'm guessing that you meant to end an alignment here."],
            context,
        )
        .map_err(TypedOperationError::Application)
    }

    pub(super) fn report_illegal_case_now(
        &self,
        token: Token,
        env: &mut StepEnv<'_, '_>,
    ) -> Result<StepOutcome, TypedOperationError> {
        let context = self.command.output_open_context(env.stores);
        crate::diagnostics::report_illegal_case_with_context(
            env.stores,
            env.diagnostic_effects,
            token,
            self.modes.current_mode(),
            Some(context),
        )
        .map_err(TypedOperationError::Application)?;
        Ok(StepOutcome::done())
    }

    /// Settles one direct [`StepOutcome`] through the unified post-apply seam.
    pub(super) fn finish_step_outcome(
        &mut self,
        outcome: StepOutcome,
        output_start: OperationOutputStart,
        stores: &mut Universe,
        diagnostic_effects: &mut DiagnosticEffects,
    ) -> Result<ReplayStep, TypedOperationError> {
        self.publish_named_token_list_pushes(stores, diagnostic_effects);
        let pending_page_output = PendingPageOutputFacts::capture(stores);
        let step = self
            .finish_applied_step(
                Ok(outcome.step),
                output_start,
                StepSettlement {
                    main_loop_active: outcome.main_loop_active,
                    pending_page_output,
                    fires_afterassignment: outcome.fires_afterassignment,
                    emit_termination_effect: outcome.emit_termination_effect,
                    extra_observations: outcome.extra_observations,
                },
                stores,
                diagnostic_effects,
            )
            .map_err(TypedOperationError::Application)?;
        self.apply_error_stop_transition(stores, diagnostic_effects)
            .map_err(TypedOperationError::Application)?;
        Ok(step)
    }

    /// Unified post-apply settlement tail for all main-control steps.
    pub(super) fn finish_applied_step(
        &mut self,
        result: Result<ReplayStep, ExecError>,
        output_start: OperationOutputStart,
        settlement: StepSettlement,
        stores: &mut Universe,
        diagnostic_effects: &mut DiagnosticEffects,
    ) -> Result<ReplayStep, ExecError> {
        let StepSettlement {
            main_loop_active,
            pending_page_output,
            fires_afterassignment,
            emit_termination_effect,
            mut extra_observations,
        } = settlement;
        let applied = match result {
            Ok(applied) => applied,
            Err(error) => {
                self.pending_mutations.clear();
                self.page_output_observations.clear();
                return Err(error);
            }
        };
        if let Some(main_loop_active) = main_loop_active {
            self.main_loop_active = main_loop_active;
        }
        self.fire_pending_page_output(stores, diagnostic_effects, pending_page_output)?;
        publish_named_token_list_pushes(
            &mut self.command,
            stores,
            diagnostic_effects,
            &mut self.operation_observations,
        );
        if self.operation_observations.is_some() {
            let mut records = std::mem::take(&mut extra_observations);
            records.extend(
                self.pending_mutations
                    .drain(..)
                    .map(CommandObservation::Mutation),
            );
            let effects = committed_stream_effect_observations(
                output_start.effect_count,
                output_start.prepared_page_count,
                stores,
                &self.prepared_dvi_pages,
            );
            records.extend(effects.into_iter().map(CommandObservation::Effect));
            if emit_termination_effect {
                records.push(CommandObservation::Effect(engine_termination_effect()));
            }
            for shipout in committed_shipout_observations(output_start.artifact_count, stores) {
                records.push(CommandObservation::Effect(shipout));
            }
            self.page_output_observations.append_to(&mut records);
            self.observe_committed(records);
        } else {
            self.pending_mutations.clear();
        }
        if fires_afterassignment {
            let mut host_facts = ExecutorHostFacts {
                modes: &self.modes,
                pdf_ignore_depth: self.pdf_ignore_depth,
                telemetry: &mut self.episode_telemetry,
            };
            schedule_afterassignment(
                &mut self.command,
                self.fuel.fuel_mut(),
                &mut self.capabilities,
                &mut host_facts,
                &mut self.operation_observations,
                diagnostic_effects,
                stores,
            )?;
        }
        self.page_output_observations.clear();
        self.finish_paragraph_boundary(
            output_start.outer_paragraph_was_active,
            output_start.source_role,
            stores,
        );
        self.record_save_stack_usage(stores);
        Ok(applied)
    }

    /// Publishes the ordinary cold paragraph boundary after `end_graf`.
    pub(super) fn finish_paragraph_boundary(
        &mut self,
        outer_paragraph_was_active: bool,
        source_role: Option<tex_command::SourceRole>,
        stores: &mut Universe,
    ) {
        if !outer_paragraph_was_active {
            return;
        }
        if self.paragraph_checkpoint_demand.is_none() {
            return;
        }
        let root_is_active = source_role == Some(tex_command::SourceRole::RootDocument)
            && self.command.current_file_source_id() == self.root_main_source;
        let context = &*stores;
        if root_is_active
            && context.execution_group_depth() == 0
            && self.modes.current_mode() == Mode::Vertical
            && self.modes.depth() == 1
        {
            self.paragraph_checkpoint_cut = true;
        }
    }
}

impl MainControl {
    pub(super) fn observe_committed(
        &mut self,
        records: impl IntoIterator<Item = CommandObservation>,
    ) {
        if let Some(buffer) = self.operation_observations.as_mut() {
            buffer.extend(records);
        }
    }
}

impl MainControl {
    pub(super) fn publish_pdf_fatal_error(
        stores: &mut Universe,
        error: &ExecError,
    ) -> Result<(), ExecError> {
        if error.is_pdftex_output_fatal() {
            crate::job::report_pdf_fatal_error(stores, &error.to_string());
            stores.publish_effect_prefix(stores.world().effect_pos())?;
        }
        Ok(())
    }

    pub(super) fn finish_resource_preflight_failure(
        &mut self,
        stores: &mut Universe,
        error: ExecError,
        diagnostic_effects: &mut DiagnosticEffects,
    ) -> Result<StepResult, ExecError> {
        let error = {
            let context = &mut *stores;
            error.freeze_diagnostic_origin(context, self.command.diagnostic_input_context(8))
        };
        if let Some(fatal) = error.as_fatal() {
            if self.first_causal_context.is_none() {
                let context = &*stores;
                self.first_causal_context = Some(crate::FrozenDiagnosticContext::capture(
                    &context,
                    self.command.diagnostic_input_context(8),
                    "command-error",
                ));
            }
            self.promote_first_recoverable(stores, diagnostic_effects);
            let context = self
                .command
                .output_open_context(&stores);
            crate::diagnostics::report_irrecoverable_error(stores, fatal, context);
            self.captured_fatal_origin = match &error {
                ExecError::Captured { site, frozen, .. } if fatal != FatalError::TooManyErrors => {
                    Some((
                        *site,
                        frozen
                            .as_deref()
                            .and_then(|evidence| evidence.origin.clone()),
                        self.first_causal_context.clone().or_else(|| {
                            frozen
                                .as_deref()
                                .and_then(|evidence| evidence.context.clone())
                        }),
                    ))
                }
                _ => None,
            };
            let mut records = Vec::with_capacity(3);
            if let Some(location) = self.command.last_diagnostic_location() {
                records.push(CommandObservation::DiagnosticLifecycle(
                    tex_command::DiagnosticLifecycleRecord::Report {
                        class: tex_command::DiagnosticClass::Fatal,
                        severity: "fatal",
                        diagnostic: fatal.diagnostic(),
                        arguments: fatal.record().arguments,
                        location,
                    },
                ));
            }
            records.push(CommandObservation::Diagnostic(fatal.record()));
            records.push(CommandObservation::Effect(engine_termination_effect()));
            self.observe_committed(records);
            let evidence_error =
                self.admit_observed_receipt(stores, OperationTermination::Fatal(fatal));
            let terminal = self.succumb(fatal);
            return evidence_error.map_or(Ok(StepResult::Progress(terminal)), Err);
        }
        // A provider decline is surfaced by the scanner as the ordinary
        // missing-capability error so that all transient command state can
        // unwind. Preserve the provider's exact canonical request here;
        // aliases (notably `TeXinputs:` input lookup) must not be rewritten
        // to the scanner's packed fallback before the outer driver consumes
        // the one attempted-resource sideband.
        let declined_need = self.declined_resource_attempt.clone();
        match error {
            ExecError::Captured {
                error,
                site,
                frozen,
            } => match *error {
                ExecError::MissingInput {
                    name,
                    original_name,
                } => {
                    self.pending_resource_site = site.primary_origin();
                    Ok(
                        self.observed_suspension(declined_need.unwrap_or(ResourceNeed::Input {
                            name,
                            original_name,
                        })),
                    )
                }
                ExecError::MissingInputProbe { request } => {
                    self.pending_resource_site = site.primary_origin();
                    Ok(self.observed_suspension(
                        declined_need.unwrap_or(ResourceNeed::InputProbe { request }),
                    ))
                }
                ExecError::MissingFont { request } => {
                    self.pending_resource_site = site.primary_origin();
                    Ok(self.observed_suspension(
                        declined_need.unwrap_or(ResourceNeed::Font { request }),
                    ))
                }
                ExecError::MissingPdfImage { request } => {
                    self.pending_resource_site = site.primary_origin();
                    Ok(self.observed_suspension(
                        declined_need.unwrap_or(ResourceNeed::PdfImage { request }),
                    ))
                }
                error => Err(ExecError::Captured {
                    error: Box::new(error),
                    site,
                    frozen,
                }),
            },
            ExecError::MissingInput {
                name,
                original_name,
            } => Ok(
                self.observed_suspension(declined_need.unwrap_or(ResourceNeed::Input {
                    name,
                    original_name,
                })),
            ),
            ExecError::MissingInputProbe { request } => Ok(self.observed_suspension(
                declined_need.unwrap_or(ResourceNeed::InputProbe { request }),
            )),
            ExecError::MissingFont { request } => {
                Ok(self
                    .observed_suspension(declined_need.unwrap_or(ResourceNeed::Font { request })))
            }
            ExecError::MissingPdfImage { request } => Ok(self
                .observed_suspension(declined_need.unwrap_or(ResourceNeed::PdfImage { request }))),
            error => Err(error),
        }
    }

    pub(super) fn observed_suspension(&mut self, need: ResourceNeed) -> StepResult {
        // The direct operation has already discarded its transient command
        // attempt before this value escapes.  A host answer is retained by
        // the outer candidate, but it cannot revive this MainControl object;
        // only full checkpoint replay clears the latch.
        self.resource_replay_required = true;
        if let Some(pending) = self.operation_observations.as_mut() {
            pending.record_resource(need.clone());
            pending
                .receipt
                .set_termination(OperationTermination::Suspended);
        }
        StepResult::Suspended(need)
    }
}

pub(super) const MAX_OPERATION_EVIDENCE_RECORDS: usize = 1_000_000;

#[derive(Debug)]
pub(super) struct ObservationBuffer {
    pub(super) records: Vec<CommandObservation>,
    pub(super) attempted: usize,
    pub(super) overflowed: bool,
    pub(super) receipt_attempted: usize,
    pub(super) receipt_overflowed: bool,
    pub(super) receipt: ExecutionReceipt,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct OperationReceiptStart {
    pub(super) effect: u64,
    pub(super) artifact: usize,
}

/// Explicit live-observer boundary for detached shipout geometry.
pub(super) struct MainControlShipoutGeometrySink<'a> {
    pub(super) command: &'a CommandState,
    pub(super) observations: &'a mut ObservationSlot,
}

/// Explicit operation-local boundary for TeX82 §§649--676 packing geometry.
///
/// The command cursor supplies detached source coordinates while the
/// observation slot remains the sole rollback/publication owner. The sink
/// cannot outlive this command operation and owns no engine-state handle.
pub(super) struct MainControlPackGeometrySink<'a> {
    pub(super) line: u32,
    pub(super) source: Option<tex_command::SourceId>,
    pub(super) observations: &'a mut ObservationSlot,
}

pub(super) fn pack_geometry_sink<'a>(
    command: &CommandState,
    observations: &'a mut ObservationSlot,
) -> MainControlPackGeometrySink<'a> {
    MainControlPackGeometrySink {
        line: command.current_file_line_number(),
        source: command.current_file_source_id(),
        observations,
    }
}

impl crate::geometry::PackGeometrySink for MainControlPackGeometrySink<'_> {
    fn committed_hpack(&mut self, width: Scaled, height: Scaled, depth: Scaled) {
        let Some(observations) = self.observations.as_mut() else {
            return;
        };
        observations.committed(CommandObservation::Geometry(GeometryRecord::Hpack {
            width_sp: i64::from(width.raw()),
            height_sp: i64::from(height.raw()),
            depth_sp: i64::from(depth.raw()),
            line: self.line,
            source: self.source,
        }));
    }

    fn committed_vpack(&mut self, width: Scaled, height: Scaled, depth: Scaled) {
        let Some(observations) = self.observations.as_mut() else {
            return;
        };
        observations.committed(CommandObservation::Geometry(GeometryRecord::Vpack {
            width_sp: i64::from(width.raw()),
            height_sp: i64::from(height.raw()),
            depth_sp: i64::from(depth.raw()),
            line: self.line,
            source: self.source,
        }));
    }
}

impl crate::shipout::ShipoutGeometrySink for MainControlShipoutGeometrySink<'_> {
    fn committed_shipout_geometry(&mut self, geometry: crate::shipout::ShipoutGeometry) {
        let Some(observations) = self.observations.as_mut() else {
            return;
        };
        observations.committed(CommandObservation::Geometry(GeometryRecord::Shipout {
            page_width_sp: geometry.page_width_sp,
            page_height_sp: geometry.page_height_sp,
            counts: geometry.counts,
            line: self.command.current_file_line_number(),
            source: self.command.current_file_source_id(),
        }));
    }
}

impl Default for ObservationBuffer {
    fn default() -> Self {
        Self {
            records: Vec::new(),
            attempted: 0,
            overflowed: false,
            receipt_attempted: 1,
            receipt_overflowed: false,
            receipt: ExecutionReceipt::default(),
        }
    }
}

impl ObservationBuffer {
    pub(super) fn consume_into(
        self,
        observer: Option<&mut dyn CommandObserver>,
    ) -> ConsumedExecutionReceipt {
        if let Some(observer) = observer {
            for observation in self.records {
                observer.committed(observation);
            }
        }
        self.receipt.consume()
    }

    pub(super) fn extend(&mut self, records: impl IntoIterator<Item = CommandObservation>) {
        for record in records {
            self.committed(record);
        }
    }

    pub(super) fn append(&mut self, other: &mut Self) {
        let omitted = other.attempted.saturating_sub(other.records.len());
        self.overflowed |= other.overflowed;
        self.receipt_overflowed |= other.receipt_overflowed;
        for record in other.records.drain(..) {
            self.committed(record);
        }
        let consumed = other.receipt.reset_for_next_operation();
        debug_assert!(consumed.records <= MAX_EXECUTION_RECEIPT_RECORDS);
        self.attempted = self.attempted.saturating_add(omitted);
        self.receipt_attempted = self.receipt_attempted.saturating_add(
            other
                .receipt_attempted
                .saturating_sub(other.receipt.record_count()),
        );
        self.overflowed |= self.attempted > MAX_OPERATION_EVIDENCE_RECORDS;
        self.receipt_overflowed |= self.receipt_attempted > MAX_EXECUTION_RECEIPT_RECORDS;
    }

    pub(super) fn append_to(&mut self, records: &mut Vec<CommandObservation>) {
        records.append(&mut self.records);
        let consumed = self.receipt.reset_for_next_operation();
        debug_assert!(consumed.records <= MAX_EXECUTION_RECEIPT_RECORDS);
        self.attempted = 0;
        self.overflowed = false;
        self.receipt_attempted = 1;
        self.receipt_overflowed = false;
    }

    pub(super) fn clear(&mut self) {
        self.records.clear();
        let consumed = self.receipt.reset_for_next_operation();
        debug_assert!(consumed.records <= MAX_EXECUTION_RECEIPT_RECORDS);
        self.attempted = 0;
        self.overflowed = false;
        self.receipt_attempted = 1;
        self.receipt_overflowed = false;
    }

    pub(super) fn limit_error(&self) -> Option<ExecError> {
        if self.overflowed {
            Some(ExecError::ResourceBudgetExceeded {
                resource: "operation evidence records",
                limit: MAX_OPERATION_EVIDENCE_RECORDS as u64,
                attempted: self.attempted.try_into().unwrap_or(u64::MAX),
            })
        } else if self.receipt_overflowed {
            Some(ExecError::ResourceBudgetExceeded {
                resource: "operation receipt records",
                limit: self.receipt.limit().try_into().unwrap_or(u64::MAX),
                attempted: self.receipt_attempted.try_into().unwrap_or(u64::MAX),
            })
        } else {
            None
        }
    }

    pub(super) fn record_receipt(&mut self, append: impl FnOnce(&mut ExecutionReceipt) -> bool) {
        self.receipt_attempted = self.receipt_attempted.saturating_add(1);
        if !append(&mut self.receipt) {
            self.receipt_overflowed = true;
        }
    }

    pub(super) fn record_world_effect(&mut self, effect: tex_state::EffectRecord) {
        self.record_receipt(|receipt| receipt.record_world_effect(effect));
    }

    pub(super) fn record_artifact(&mut self, artifact: tex_state::ContentHash) {
        self.record_receipt(|receipt| receipt.record_artifact(artifact));
    }

    pub(super) fn record_resource(&mut self, resource: ResourceNeed) {
        self.record_receipt(|receipt| receipt.record_resource(resource));
    }
}

impl CommandObserver for ObservationBuffer {
    fn committed(&mut self, observation: CommandObservation) {
        self.attempted = self.attempted.saturating_add(1);
        if self.records.len() < MAX_OPERATION_EVIDENCE_RECORDS {
            if matches!(
                observation,
                CommandObservation::Mutation(_)
                    | CommandObservation::Diagnostic(_)
                    | CommandObservation::Effect(_)
            ) {
                self.receipt_attempted = self.receipt_attempted.saturating_add(1);
                if !self.receipt.capture_observation(&observation) {
                    self.receipt_overflowed = true;
                }
            }
            self.records.push(observation);
        } else {
            self.overflowed = true;
        }
    }
}
