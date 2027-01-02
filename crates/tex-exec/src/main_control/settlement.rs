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

#[derive(Clone, Copy)]
pub(super) struct OperationOutputStart {
    pub(super) outer_paragraph_was_active: bool,
    pub(super) source_role: Option<tex_command::SourceRole>,
}

pub(super) struct DirectFailureContext {
    pub(super) operations: usize,
    pub(super) initial_artifacts: usize,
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
                site.observed_token,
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
        self.first_recoverable_diagnostic = Some(Box::new(crate::FirstRecoverableDiagnostic {
            kind: candidate.kind,
            message: candidate.message,
            arguments: candidate.arguments,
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
                context,
                self.command.diagnostic_input_context(8),
                cause_kind,
            ));
        }
    }

    pub(super) fn capture_first_reported_command_error_context(&mut self, stores: &mut Universe) {
        if self.first_causal_context.is_none() && stores.world().error_channel().error_count() > 0 {
            let context = &*stores;
            self.first_causal_context = Some(crate::FrozenDiagnosticContext::capture(
                context,
                self.command.diagnostic_input_context(8),
                "command-error",
            ));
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
        stores
            .restore_state(mark.state)
            .expect("direct operation state cursor belongs to the live generation");
        self.modes
            .rollback_journal(mark.mode)
            .expect("direct operation owns the top mode journal frame");
        self.boxes.active_boxes.truncate(mark.active_box_len);
        self.command.rollback_scratch_to(mark.scratch_macro_depth);
    }

    fn record_and_report_fatal(
        &mut self,
        stores: &mut Universe,
        diagnostic_effects: &mut DiagnosticEffects,
        fatal: FatalError,
        error: &ExecError,
    ) {
        self.promote_first_recoverable(stores, diagnostic_effects);
        let context = self.command.output_open_context(stores);
        crate::diagnostics::report_irrecoverable_error(stores, fatal, context);
        self.captured_fatal_origin = match error {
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
            initial_effect_pos,
        } = context;
        let error =
            { error.freeze_diagnostic_origin(stores, self.command.diagnostic_input_context(8)) };
        if error.requires_terminal_settlement() {
            if error.is_pdftex_output_fatal() {
                Self::publish_pdf_fatal_error(stores, &error)?;
            }
            self.commit_direct_operation(stores, operation_mark, &mut diagnostic_effects);
            self.record_direct_episode_commit(
                stores,
                operations,
                crate::EpisodeCommitBoundary::Semantic(crate::SemanticEpisodeBarrier::Diagnostic),
                initial_artifacts,
                initial_effect_pos,
            );
            return Err(error);
        }
        let Some(fatal) = error.as_fatal() else {
            self.discard_direct_operation(stores, operation_mark);
            return Err(error);
        };
        self.record_and_report_fatal(stores, &mut diagnostic_effects, fatal, &error);
        stores
            .world_mut()
            .publish_diagnostic_effects_preserving(&mut diagnostic_effects);
        self.commit_direct_operation(stores, operation_mark, &mut diagnostic_effects);
        self.record_direct_episode_commit(
            stores,
            operations,
            crate::EpisodeCommitBoundary::Semantic(crate::SemanticEpisodeBarrier::Diagnostic),
            initial_artifacts,
            initial_effect_pos,
        );
        let terminal = self.succumb(fatal);
        Ok(StepResult::Progress(terminal))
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
}

impl StepOutcome {
    pub(super) const fn done() -> Self {
        Self {
            step: ReplayStep::Continue,
            main_loop_active: Some(false),
            fires_afterassignment: false,
        }
    }

    pub(super) const fn assignment() -> Self {
        Self {
            step: ReplayStep::Continue,
            main_loop_active: Some(false),
            fires_afterassignment: true,
        }
    }

    pub(super) const fn step(step: ReplayStep) -> Self {
        Self {
            step,
            main_loop_active: Some(false),
            fires_afterassignment: false,
        }
    }

    pub(super) const fn preserve_parking() -> Self {
        Self {
            step: ReplayStep::Continue,
            main_loop_active: None,
            fires_afterassignment: false,
        }
    }
}

/// Unified post-apply settlement parameters shared by all main-control
/// execution paths.
pub(super) struct StepSettlement {
    pub(super) main_loop_active: Option<bool>,
    pub(super) pending_page_output: PendingPageOutputFacts,
    pub(super) fires_afterassignment: bool,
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
        let snapshot =
            self.command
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
        let value = outcome.map_err(TypedOperationError::Scan)?;
        report_pending_diagnostics(stores, diagnostic_effects, diagnostics)
            .map_err(TypedOperationError::Scan)?;
        Ok(value)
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
        self.run_command_scan(
            stores,
            diagnostic_effects,
            resource_provider,
            cursor,
            None,
            origin,
            |processor| {
                processor.resume_current_command(&command);
                f(processor, command)
            },
        )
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
        } = settlement;
        let applied = result?;
        if let Some(main_loop_active) = main_loop_active {
            self.main_loop_active = main_loop_active;
        }
        self.fire_pending_page_output(stores, diagnostic_effects, pending_page_output)?;
        publish_named_token_list_pushes(&mut self.command, stores, diagnostic_effects);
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
                diagnostic_effects,
                stores,
            )?;
        }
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
                    context,
                    self.command.diagnostic_input_context(8),
                    "command-error",
                ));
            }
            self.record_and_report_fatal(stores, diagnostic_effects, fatal, &error);
            let terminal = self.succumb(fatal);
            return Ok(StepResult::Progress(terminal));
        }
        // A provider decline is surfaced by the scanner as the ordinary
        // missing-capability error so that all transient command state can
        // unwind. Preserve the provider's exact canonical request here;
        // aliases (notably `TeXinputs:` input lookup) must not be rewritten
        // to the scanner's packed fallback before the outer driver consumes
        // the one attempted-resource sideband.
        let declined_need = self.declined_resource_attempt.clone();
        let (inner_need, site_origin) = match error {
            ExecError::Captured {
                error,
                site,
                frozen,
            } => match missing_resource_need(*error) {
                Ok(need) => (need, site.primary_origin()),
                Err(error) => {
                    return Err(ExecError::Captured {
                        error: Box::new(error),
                        site,
                        frozen,
                    });
                }
            },
            error => (missing_resource_need(error)?, None),
        };
        if site_origin.is_some() {
            self.pending_resource_site = site_origin;
        }
        Ok(self.observed_suspension(declined_need.unwrap_or(inner_need)))
    }

    pub(super) fn observed_suspension(&mut self, need: ResourceNeed) -> StepResult {
        // The direct operation has already discarded its transient command
        // attempt before this value escapes.  A host answer is retained by
        // the outer candidate, but it cannot revive this MainControl object;
        // only full checkpoint replay clears the latch.
        self.resource_replay_required = true;
        StepResult::Suspended(need)
    }
}

fn missing_resource_need(error: ExecError) -> Result<ResourceNeed, ExecError> {
    match error {
        ExecError::MissingInput {
            name,
            original_name,
        } => Ok(ResourceNeed::Input {
            name,
            original_name,
        }),
        ExecError::MissingInputProbe { request } => Ok(ResourceNeed::InputProbe { request }),
        ExecError::MissingFont { request } => Ok(ResourceNeed::Font { request }),
        ExecError::MissingPdfImage { request } => Ok(ResourceNeed::PdfImage { request }),
        error => Err(error),
    }
}
