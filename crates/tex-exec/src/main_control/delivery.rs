//! Command delivery, preflight scanning, and typed retry transitions.

use super::*;

pub(super) struct PreparedAlignmentPreamble {
    pub(super) alignment: AlignmentIdentity,
    pub(super) columns: Vec<PreparedAlignmentCellTemplates>,
    pub(super) tabskips: Vec<tex_state::node::GlueValue>,
    pub(super) default_tabskip: tex_state::node::GlueValue,
    pub(super) repeat_start: Option<usize>,
}

/// The uncommon barrier selected by direct semantic dispatch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CommandBarrier {
    /// Operand scanning may suspend on an immutable host resource.
    Resource,
    /// The operation can fail after mutation and needs a transaction boundary.
    Transaction,
}

pub(super) fn canonical_static_command_barrier(meaning: Meaning) -> Option<CommandBarrier> {
    use UnexpandablePrimitive as P;
    use tex_state::meaning::ExpandablePrimitive;

    match meaning {
        Meaning::ExpandablePrimitive(ExpandablePrimitive::Input)
        | Meaning::UnexpandablePrimitive(
            P::Font | P::OpenIn | P::Read | P::ReadLine | P::PdfXImage,
        ) => Some(CommandBarrier::Resource),
        Meaning::UnexpandablePrimitive(
            P::Immediate
            | P::PdfMapFile
            | P::PdfMapLine
            | P::PdfGlyphToUnicode
            | P::PdfResetTimer
            | P::PdfSetRandomSeed
            | P::Shipout
            | P::End
            | P::Dump
            | P::PdfStartLink,
        ) => Some(CommandBarrier::Transaction),
        _ => None,
    }
}

pub(super) fn canonical_command_barrier(meaning: ResolvedMeaning) -> Option<CommandBarrier> {
    match meaning {
        ResolvedMeaning::Static(meaning) => canonical_static_command_barrier(meaning),
        ResolvedMeaning::Macro { .. } => None,
    }
}

/// Whether this command family consults `\pdfoutput` before operand work.
pub(super) fn command_uses_pdf_output(meaning: ResolvedMeaning) -> bool {
    matches!(
        meaning,
        ResolvedMeaning::Static(Meaning::UnexpandablePrimitive(
            UnexpandablePrimitive::PdfXImage
                | UnexpandablePrimitive::PdfStartLink
                | UnexpandablePrimitive::PdfLiteral
                | UnexpandablePrimitive::PdfSetMatrix
                | UnexpandablePrimitive::PdfSave
                | UnexpandablePrimitive::PdfRestore
                | UnexpandablePrimitive::PdfColorStack
                | UnexpandablePrimitive::PdfSavePos
                | UnexpandablePrimitive::PdfSnapRefPoint
                | UnexpandablePrimitive::PdfSnapY
                | UnexpandablePrimitive::PdfSnapYComp
                | UnexpandablePrimitive::PdfXForm
                | UnexpandablePrimitive::PdfRefXForm
                | UnexpandablePrimitive::PdfRefXImage
                | UnexpandablePrimitive::PdfObject
                | UnexpandablePrimitive::PdfReferenceObject
                | UnexpandablePrimitive::PdfInfo
                | UnexpandablePrimitive::PdfCatalog
                | UnexpandablePrimitive::PdfNames
                | UnexpandablePrimitive::PdfTrailer
                | UnexpandablePrimitive::PdfTrailerId
                | UnexpandablePrimitive::PdfInterwordSpaceOn
                | UnexpandablePrimitive::PdfInterwordSpaceOff
                | UnexpandablePrimitive::PdfFakeSpace
                | UnexpandablePrimitive::PdfSpaceFont
                | UnexpandablePrimitive::PdfAnnot
                | UnexpandablePrimitive::PdfEndLink
                | UnexpandablePrimitive::PdfRunningLinkOn
                | UnexpandablePrimitive::PdfRunningLinkOff
                | UnexpandablePrimitive::PdfOutline
                | UnexpandablePrimitive::PdfDest
                | UnexpandablePrimitive::PdfThread
                | UnexpandablePrimitive::PdfStartThread
                | UnexpandablePrimitive::PdfEndThread
        ))
    )
}

#[derive(Clone, Debug)]
pub(super) enum LeaderGlueResult {
    Payload {
        kind: GlueKind,
        payload: LeaderPayload,
    },
    Register {
        kind: GlueKind,
        index: u16,
        copy: bool,
    },
}

/// The fetched front of one main-control step, owned outside any open
/// [`CommandProcessor`] borrow.
pub(super) enum FetchedStep {
    EndOfInput,
    ReplayCompleted(tex_command::CommandReplayEpisode),
    NoBoundaryRight(Option<tex_command::SourceRole>),
    AlignmentOrDisplayTail,
    Command {
        command: tex_command::CurrentCommand,
        cursor: Option<tex_command::CommandDeliveryCursor>,
    },
}

/// Whether operand scanning must wait for a resource/transaction boundary.
pub(super) fn command_requires_transaction_from_facts(
    mode: Mode,
    boxes: &ReplayBoxes,
    command: &tex_command::CurrentCommand,
    pdf_output: Option<i32>,
    innermost_group: Option<GroupKind>,
) -> bool {
    // pdfTeX's `check_pdfoutput` fails before operand scanning. ErrorStop can
    // change `\pdfoutput` and retry that untouched command, so DVI mode keeps
    // the retry transaction.
    if pdf_output.is_some_and(|pdf_output| pdf_output <= 0) {
        return true;
    }
    if matches!(mode, Mode::Vertical | Mode::InternalVertical)
        && matches!(
            command.meaning(),
            ResolvedMeaning::Static(Meaning::UnexpandablePrimitive(
                UnexpandablePrimitive::PdfStartLink
            ))
        )
    {
        return true;
    }
    // A brace packaging an active box can enter page or shipout work. Braces
    // inside the box remain ordinary because their save-stack group differs.
    if matches!(
        command.meaning(),
        ResolvedMeaning::Static(Meaning::CharToken {
            cat: Catcode::EndGroup,
            ..
        })
    ) && boxes
        .active_boxes
        .last()
        .is_some_and(|active| innermost_group == Some(active.group_kind))
    {
        return true;
    }
    matches!(
        command.meaning(),
        ResolvedMeaning::Static(Meaning::UnexpandablePrimitive(
            UnexpandablePrimitive::Global
                | UnexpandablePrimitive::Long
                | UnexpandablePrimitive::Outer
                | UnexpandablePrimitive::Protected
                | UnexpandablePrimitive::IgnoreSpaces
                | UnexpandablePrimitive::NoBoundary
        ))
    )
}

/// Whether a command fetched by `main_loop_lookahead` stays inside TeX82
/// §§1034/1038's character loop rather than entering §1030's `reswitch`
/// trace boundary.
pub(super) fn command_continues_main_loop(
    main_loop_active: bool,
    command: &tex_command::CurrentCommand,
) -> bool {
    main_loop_active
        && matches!(
            command.meaning(),
            ResolvedMeaning::Static(
                Meaning::CharToken {
                    cat: Catcode::Letter | Catcode::Other,
                    ..
                } | Meaning::CharGiven(_)
                    | Meaning::UnexpandablePrimitive(UnexpandablePrimitive::Char)
            )
        )
}

impl MainControl {
    pub(super) fn fetch_next_step(
        &mut self,
        stores: &mut Universe,
        diagnostic_effects: &mut DiagnosticEffects,
        resource_provider: &mut Option<&mut dyn ResourceProvider>,
    ) -> Result<FetchedStep, ExecError> {
        self.ensure_primitive_handles(stores);
        let mode = self.modes.current_mode();
        if self.active_alignment.is_some()
            || (mode == Mode::DisplayMath && self.modes.current_list().has_display_alignment())
        {
            return Ok(FetchedStep::AlignmentOrDisplayTail);
        }
        if self.enter_main_control(stores) {
            publish_named_token_list_pushes(
                &mut self.command,
                stores,
                diagnostic_effects,
                &mut self.operation_observations,
            );
        }
        let mut diagnostics = Vec::new();
        let mut command = None;
        let mut cursor = None;
        let mut trace_reported = false;
        let delivery_status = {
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
            prepare_command_trace(&mut processor, mode, self.shown_mode);
            let raw_delivery = if self.main_loop_active {
                processor.main_loop_lookahead_into(&mut command)
            } else {
                processor.preflight_command_into(&mut command)
            };
            let status = match raw_delivery {
                Ok(status) => status,
                Err(error) => {
                    drop(processor);
                    return Err(command_error(error));
                }
            };
            diagnostics.extend(
                processor
                    .take_semantic_diagnostics()
                    .into_iter()
                    .map(PendingDiagnostic::Command),
            );
            if processor.command_trace_printed() {
                self.shown_mode = Some(mode);
            }
            if diagnostics.is_empty() && status == tex_command::DeliveryStatus::Command {
                let current = command
                    .as_ref()
                    .expect("command status initializes command slot");
                if !command_continues_main_loop(self.main_loop_active, current) {
                    prepare_command_trace(&mut processor, mode, self.shown_mode);
                    report_main_control_command_trace(
                        &mut processor,
                        mode,
                        current,
                        &self.boxes,
                        &mut self.shown_mode,
                    );
                    trace_reported = true;
                }
            }
            if status == tex_command::DeliveryStatus::Command {
                cursor = Some(processor.delivery_cursor());
            }
            status
        };

        self.capture_first_reported_command_error_context(stores);
        self.capture_first_causal_context(stores, &diagnostics);
        report_pending_diagnostics(stores, diagnostic_effects, diagnostics)?;

        match delivery_status {
            tex_command::DeliveryStatus::End => {
                debug_assert!(command.is_none());
                return Ok(FetchedStep::EndOfInput);
            }
            tex_command::DeliveryStatus::ReplayCompleted(episode) => {
                debug_assert!(command.is_none());
                return Ok(FetchedStep::ReplayCompleted(episode));
            }
            tex_command::DeliveryStatus::Command => {}
            _ => unreachable!("raw preflight delivery has no alignment event"),
        }

        let command = command.expect("command status initializes command slot");
        if !command_continues_main_loop(self.main_loop_active, &command) && !trace_reported {
            let mut host_facts = ExecutorHostFacts {
                modes: &self.modes,
                pdf_ignore_depth: self.pdf_ignore_depth,
                telemetry: &mut self.episode_telemetry,
            };
            let mut processor = command_processor(
                &mut self.command,
                self.fuel.fuel_mut(),
                &mut self.capabilities,
                &mut host_facts,
                &mut self.operation_observations,
                diagnostic_effects,
                stores,
            );
            prepare_command_trace(&mut processor, mode, self.shown_mode);
            report_main_control_command_trace(
                &mut processor,
                mode,
                &command,
                &self.boxes,
                &mut self.shown_mode,
            );
        }

        if self.main_loop_active
            && matches!(mode, Mode::Horizontal | Mode::RestrictedHorizontal)
            && matches!(
                command.meaning(),
                ResolvedMeaning::Static(Meaning::UnexpandablePrimitive(
                    UnexpandablePrimitive::NoBoundary
                ))
            )
            && self.operation_observations.is_none()
        {
            return Ok(FetchedStep::NoBoundaryRight(command.active_source_role()));
        }

        Ok(FetchedStep::Command { command, cursor })
    }
}

/// The closer TeX82 §1065 selects for `cur_group`, in the form its report
/// prints it: `print_esc` for the two frozen control sequences, `print_char`
/// for the two literal characters.
#[derive(Clone, Copy)]
pub(super) enum OffSaveCloser {
    EndGroup,
    MathShift,
    NullRight,
    RightBrace,
}

impl OffSaveCloser {
    pub(super) fn print(self, report: &mut tex_state::print::ErrorReport<'_>) {
        match self {
            Self::EndGroup => report.print_esc("endgroup"),
            Self::MathShift => report.print_char('$'),
            Self::NullRight => report.print_esc("right."),
            Self::RightBrace => report.print_char('}'),
        };
    }
}

/// TeX82 §1069's `case cur_group of`: the group opener a stray `}` was
/// probably standing in for.
///
/// This is deliberately not [`OffSaveCloser`]. §1064 inserts a closer and says
/// what it inserted, so its `math_left_group` arm is `\right.` -- a complete
/// command. §1069 deletes the brace and only names what was forgotten, so its
/// arm is the bare `\right`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ForgottenGroupOpener {
    /// `semi_simple_group`.
    EndGroup,
    /// `math_shift_group`.
    MathShift,
    /// `math_left_group`.
    Right,
}

impl ForgottenGroupOpener {
    pub(super) fn print(self, report: &mut tex_state::print::ErrorReport<'_>) {
        match self {
            Self::EndGroup => report.print_esc("endgroup"),
            Self::MathShift => report.print_char('$'),
            Self::Right => report.print_esc("right"),
        };
    }
}

/// Selects the one alignment scanner that consumes input before ordinary
/// main control. Alignment preamble setup validates and backs up its opening
/// brace twice through successive command-owned backup levels; only the second
/// replay reaches TeX82's live preamble scanner.
///
/// Returns `Ok(Some((command, alignment)))` when a substantive command was
/// fetched from a `\noalign` or cell body and should run through the unified
/// main-control command executor outside any open [`CommandProcessor`].
#[allow(clippy::too_many_arguments)] // owns the replay-only command/input seam
pub(super) fn scan_alignment_step(
    processor: &mut CommandProcessor<'_>,
    mode: Mode,
    boxes: &ReplayBoxes,
    alignment_preamble: (AlignmentIdentity, AlignmentPreamblePhase),
    innermost_group: Option<GroupKind>,
    main_loop_active: bool,
    shown_mode: &mut Option<Mode>,
    frame: &mut ScannedCommand,
    cold: &mut ColdOperationSlot,
) -> Result<Option<(tex_command::CurrentCommand, Option<AlignmentIdentity>)>, ExecError> {
    let (alignment, phase) = alignment_preamble;
    match phase {
        AlignmentPreamblePhase::Opening => {
            prepare_command_trace(processor, mode, *shown_mode);
            let packing = processor
                .scan_alignment_preamble_opening()
                .map_err(command_error)?;
            if processor.command_trace_printed() {
                *shown_mode = Some(mode);
            }
            retain_cold_operation(
                frame,
                cold,
                ColdOperation::AlignmentPreambleOpening { alignment, packing },
            )?;
            Ok(None)
        }
        AlignmentPreamblePhase::Start { owner } => {
            prepare_command_trace(processor, mode, *shown_mode);
            processor
                .begin_alignment_preamble_scan(owner)
                .map_err(command_error)?;
            if processor.command_trace_printed() {
                *shown_mode = Some(mode);
            }
            retain_cold_operation(
                frame,
                cold,
                ColdOperation::AlignmentPreambleStart { alignment },
            )?;
            Ok(None)
        }
        AlignmentPreamblePhase::CellOpening => {
            let opening = processor
                .scan_alignment_cell_opening()
                .map_err(command_error)?;
            retain_cold_operation(
                frame,
                cold,
                ColdOperation::AlignmentCellOpening { alignment, opening },
            )?;
            Ok(None)
        }
        AlignmentPreamblePhase::NextCellOpening => {
            let opening = processor
                .scan_alignment_next_cell_opening()
                .map_err(command_error)?;
            retain_cold_operation(
                frame,
                cold,
                ColdOperation::AlignmentCellOpening { alignment, opening },
            )?;
            Ok(None)
        }
        AlignmentPreamblePhase::AlignPeek { after_noalign } => {
            scan_alignment_peek(cold, processor, alignment, after_noalign)?;
            Ok(None)
        }
        AlignmentPreamblePhase::NoAlignBody => scan_noalign_body(
            processor,
            alignment,
            boxes,
            innermost_group,
            mode,
            shown_mode,
            frame,
            cold,
        )
        .map(|command| command.map(|command| (command, None))),
        AlignmentPreamblePhase::CellDelivery => scan_alignment_delivery_step(
            processor,
            alignment,
            boxes,
            innermost_group,
            mode,
            main_loop_active,
            shown_mode,
            frame,
            cold,
        )
        .map(|command| command.map(|command| (command, Some(alignment)))),
    }
}

#[derive(Clone, Copy)]
pub(super) enum AlignmentPreamblePhase {
    Opening,
    Start {
        owner: Option<tex_state::interner::Symbol>,
    },
    CellOpening,
    NextCellOpening,
    AlignPeek {
        after_noalign: bool,
    },
    NoAlignBody,
    CellDelivery,
}

pub(super) fn alignment_preamble(
    active: Option<&mut ActiveReplayAlignment>,
) -> Option<(AlignmentIdentity, AlignmentPreamblePhase)> {
    let active = active?;
    if active.preamble_opening_pending {
        Some((active.identity, AlignmentPreamblePhase::Opening))
    } else if active.preamble_start_pending {
        Some((
            active.identity,
            AlignmentPreamblePhase::Start {
                owner: active.owner,
            },
        ))
    } else if active.cell_opening_pending {
        Some((active.identity, AlignmentPreamblePhase::CellOpening))
    } else if active.next_cell_opening_pending {
        Some((active.identity, AlignmentPreamblePhase::NextCellOpening))
    } else if active.align_peek_pending {
        let after_noalign = active.align_peek_after_noalign;
        active.align_peek_after_noalign = false;
        Some((
            active.identity,
            AlignmentPreamblePhase::AlignPeek { after_noalign },
        ))
    } else if active.noalign_open {
        Some((active.identity, AlignmentPreamblePhase::NoAlignBody))
    } else {
        Some((active.identity, AlignmentPreamblePhase::CellDelivery))
    }
}

/// TeX82 §37's post-row lookahead.  This is deliberately separate from
/// `init_col`: `\\noalign` consumes its opening brace directly, whereas an
/// ordinary next-cell command is backed up for template installation.
pub(super) fn scan_alignment_peek(
    cold: &mut ColdOperationSlot,
    processor: &mut CommandProcessor<'_>,
    alignment: AlignmentIdentity,
    _after_noalign: bool,
) -> Result<(), ExecError> {
    processor
        .begin_alignment_peek(_after_noalign)
        .map_err(command_error)?;
    let lookahead = processor
        .next_alignment_lookahead()
        .map_err(command_error)?
        .ok_or(ExecError::MissingToken {
            context: "alignment lookahead",
        })?;
    match lookahead.command().meaning() {
        ResolvedMeaning::Static(Meaning::UnexpandablePrimitive(UnexpandablePrimitive::NoAlign)) => {
            let _ = processor.commit_alignment_lookahead_delivery(lookahead);
            processor
                .scan_alignment_noalign_opening()
                .map_err(command_error)?;
            complete_cold_scan!(cold, ColdOperation::BeginNoAlign { alignment })
        }
        ResolvedMeaning::Static(Meaning::UnexpandablePrimitive(UnexpandablePrimitive::CrCr)) => {
            let _ = processor.commit_alignment_lookahead_delivery(lookahead);
            complete_cold_scan!(cold, ColdOperation::AlignPeekRestart { alignment })
        }
        ResolvedMeaning::Static(Meaning::CharToken {
            cat: Catcode::EndGroup,
            ..
        }) => {
            let command = processor.commit_alignment_lookahead_delivery(lookahead);
            let current_line = command
                .direct_source_line_number()
                .unwrap_or_else(|| processor.current_file_line_number());
            complete_cold_scan!(
                cold,
                ColdOperation::AlignmentFinish {
                    alignment,
                    current_line,
                }
            )
        }
        ResolvedMeaning::Static(Meaning::UnexpandablePrimitive(UnexpandablePrimitive::Omit)) => {
            let _ = processor.commit_alignment_lookahead_delivery(lookahead);
            complete_cold_scan!(
                cold,
                ColdOperation::AlignmentPeekCell {
                    alignment,
                    omit: true,
                }
            )
        }
        _ => {
            processor
                .back_alignment_lookahead(lookahead)
                .map_err(command_error)?;
            complete_cold_scan!(
                cold,
                ColdOperation::AlignmentPeekCell {
                    alignment,
                    omit: false,
                }
            )
        }
    }
}

#[allow(clippy::too_many_arguments)] // carries command-owned noalign replay facts
pub(super) fn scan_noalign_body(
    processor: &mut CommandProcessor<'_>,
    alignment: AlignmentIdentity,
    boxes: &ReplayBoxes,
    innermost_group: Option<GroupKind>,
    mode: Mode,
    shown_mode: &mut Option<Mode>,
    frame: &mut ScannedCommand,
    cold: &mut ColdOperationSlot,
) -> Result<Option<tex_command::CurrentCommand>, ExecError> {
    prepare_command_trace(processor, mode, *shown_mode);
    let mut destination = None;
    if processor
        .get_x_token_into(&mut destination)
        .map_err(command_error)?
        != tex_command::DeliveryStatus::Command
    {
        retain_cold_operation(frame, cold, ColdOperation::EndOfInput)?;
        return Ok(None);
    }
    let command = destination
        .take()
        .expect("command status initializes destination");
    report_main_control_command_trace(processor, mode, &command, boxes, shown_mode);
    match command.meaning() {
        ResolvedMeaning::Static(Meaning::CharToken {
            cat: Catcode::EndGroup,
            ..
        }) if innermost_group == Some(GroupKind::NoAlign) => {
            if partoken_context_replays(processor, mode, 2) {
                processor
                    .insert_partoken_before(command)
                    .map_err(command_error)?;
                retain_cold_operation(frame, cold, ColdOperation::Continue)?;
                return Ok(None);
            }
            retain_cold_operation(frame, cold, ColdOperation::NoAlignEndGroup { alignment })?;
            Ok(None)
        }
        _ => Ok(Some(command)),
    }
}

/// Delivers one active cell command through the command-owned alignment
/// boundary.  This remains separate from preamble and opener scans because a
/// completed scanner (such as a rule specification) can leave a backed-up
/// delimiter ready for the next main-control step.
#[allow(clippy::too_many_arguments)] // carries command-owned replay facts
pub(super) fn scan_alignment_delivery_step(
    processor: &mut CommandProcessor<'_>,
    alignment: AlignmentIdentity,
    boxes: &ReplayBoxes,
    innermost_group: Option<GroupKind>,
    mode: Mode,
    main_loop_active: bool,
    shown_mode: &mut Option<Mode>,
    frame: &mut ScannedCommand,
    cold: &mut ColdOperationSlot,
) -> Result<Option<tex_command::CurrentCommand>, ExecError> {
    prepare_command_trace(processor, mode, *shown_mode);
    let mut destination = None;
    let delivery = processor
        .get_x_alignment_delivery_into(main_loop_active, &mut destination)
        .map_err(command_error)?;
    match delivery {
        tex_command::DeliveryStatus::End => {
            retain_cold_operation(frame, cold, ColdOperation::EndOfInput)?;
            Ok(None)
        }
        tex_command::DeliveryStatus::ReplayCompleted(episode) => {
            retain_cold_operation(frame, cold, ColdOperation::ReplayCompleted(episode))?;
            Ok(None)
        }
        tex_command::DeliveryStatus::Command => {
            let command = destination.expect("command status initializes destination");
            if !command_continues_main_loop(main_loop_active, &command) {
                report_main_control_command_trace(processor, mode, &command, boxes, shown_mode);
            }
            if innermost_group == Some(GroupKind::Align)
                && matches!(
                    command.meaning(),
                    ResolvedMeaning::Static(Meaning::CharToken {
                        cat: Catcode::EndGroup,
                        ..
                    })
                )
            {
                processor
                    .recover_alignment_closing_brace(
                        tex_command::AlignmentDeliveryEvent::ClosingBrace(command),
                    )
                    .map_err(command_error)?;
                retain_cold_operation(frame, cold, ColdOperation::MissingAlignmentCr)?;
                return Ok(None);
            }
            if matches!(command.meaning(), ResolvedMeaning::Static(Meaning::EndV)) {
                if matches!(mode, Mode::Math | Mode::DisplayMath) {
                    processor
                        .recover_missing_math_shift(command)
                        .map_err(command_error)?;
                    retain_cold_operation(frame, cold, ColdOperation::MissingMathShift)?;
                    return Ok(None);
                }
                if partoken_context_replays(processor, mode, 2) {
                    processor
                        .insert_partoken_before(command)
                        .map_err(command_error)?;
                    retain_cold_operation(frame, cold, ColdOperation::Continue)?;
                    return Ok(None);
                }
                if boxes.recovery_simple_group_open
                    || innermost_group == Some(GroupKind::SemiSimple)
                {
                    scan_off_save(cold, processor, command, innermost_group)?;
                    return Ok(None);
                }
                retain_cold_operation(
                    frame,
                    cold,
                    ColdOperation::AlignmentCellFinish { alignment },
                )?;
                return Ok(None);
            }
            Ok(Some(command))
        }
        tex_command::DeliveryStatus::AlignmentEndTemplate => {
            let event = tex_command::AlignmentDeliveryEvent::EndTemplate(
                destination.expect("alignment status initializes destination"),
            );
            scan_alignment_delivery_event(cold, processor, alignment, event)?;
            Ok(None)
        }
        tex_command::DeliveryStatus::AlignmentClosingBrace => {
            let event = tex_command::AlignmentDeliveryEvent::ClosingBrace(
                destination.expect("alignment status initializes destination"),
            );
            scan_alignment_delivery_event(cold, processor, alignment, event)?;
            Ok(None)
        }
        tex_command::DeliveryStatus::PendingExpanded => {
            unreachable!("alignment delivery commits terminal observations")
        }
    }
}

/// Applies a raw-delivery alignment boundary surfaced while TeX82 main
/// control owns an active entry.
///
/// Most boundaries come from `scan_alignment_delivery_step`'s initial
/// `get_x_token`, but §1045's `\ignorespaces` performs another expanded fetch
/// before returning to `reswitch`. TeX82 §342 still inserts the v-template at
/// that nested fetch, so the split executor must receive the same typed event
/// instead of dispatching the resulting frozen `\endv` as ordinary content.
pub(super) fn scan_alignment_delivery_event(
    cold: &mut ColdOperationSlot,
    processor: &mut CommandProcessor<'_>,
    alignment: AlignmentIdentity,
    event: tex_command::AlignmentDeliveryEvent,
) -> Result<(), ExecError> {
    match event {
        tex_command::AlignmentDeliveryEvent::EndTemplate(delimiter) => {
            processor
                .begin_alignment_v_template(
                    alignment,
                    tex_command::AlignmentDeliveryEvent::EndTemplate(delimiter),
                )
                .map_err(command_error)?;
            complete_cold_scan!(cold, ColdOperation::AlignmentTemplateEntered)
        }
        tex_command::AlignmentDeliveryEvent::ClosingBrace(_) => {
            // TeX82 §1132 selects this executor-owned align_group branch. Raw
            // brace backup/correction and frozen-\cr insertion remain entirely
            // command-owned.
            processor
                .recover_alignment_closing_brace(event)
                .map_err(command_error)?;
            complete_cold_scan!(cold, ColdOperation::MissingAlignmentCr)
        }
    }
}

pub(super) fn scan_count_register_assignment(
    cold: &mut ColdOperationSlot,
    processor: &mut CommandProcessor<'_>,
    index: Option<u16>,
    global: bool,
) -> Result<(), ExecError> {
    let index = match index {
        Some(index) => index,
        None => processor
            .scan_profile_register_index()
            .map_err(command_error)?,
    };
    let _ = processor.scan_optional_equals().map_err(command_error)?;
    let value = processor.scan_integer().map_err(command_error)?.value;
    complete_cold_scan!(
        cold,
        ColdOperation::Count {
            index,
            value,
            global,
        }
    )
}

pub(super) fn scan_dimension_register_assignment(
    cold: &mut ColdOperationSlot,
    processor: &mut CommandProcessor<'_>,
    index: Option<u16>,
    global: bool,
) -> Result<(), ExecError> {
    let index = match index {
        Some(index) => index,
        None => processor
            .scan_profile_register_index()
            .map_err(command_error)?,
    };
    let _ = processor.scan_optional_equals().map_err(command_error)?;
    let value = processor.scan_dimension().map_err(command_error)?.value;
    complete_cold_scan!(
        cold,
        ColdOperation::Dimen {
            index,
            value,
            global,
        }
    )
}

pub(super) fn scan_glue_register_assignment(
    cold: &mut ColdOperationSlot,
    processor: &mut CommandProcessor<'_>,
    index: Option<u16>,
    global: bool,
    mu: bool,
) -> Result<(), ExecError> {
    let index = match index {
        Some(index) => index,
        None => processor
            .scan_profile_register_index()
            .map_err(command_error)?,
    };
    let _ = processor.scan_optional_equals().map_err(command_error)?;
    let value = processor.scan_glue(mu).map_err(command_error)?.value;
    let source_identity = processor.scanned_glue_identity();
    let source_register = processor.scanned_glue_register();
    if mu {
        complete_cold_scan!(
            cold,
            ColdOperation::Muskip {
                index,
                value,
                source_identity,
                source_register,
                global,
            }
        )
    } else {
        complete_cold_scan!(
            cold,
            ColdOperation::Skip {
                index,
                value,
                source_identity,
                source_register,
                global,
            }
        )
    }
}

pub(super) fn scan_box_dimension_assignment(
    cold: &mut ColdOperationSlot,
    processor: &mut CommandProcessor<'_>,
    index: Option<u16>,
    dimension: tex_state::BoxDimension,
    global: bool,
) -> Result<(), ExecError> {
    let index = match index {
        Some(index) => index,
        None => processor
            .scan_profile_register_index()
            .map_err(command_error)?,
    };
    let _ = processor.scan_optional_equals().map_err(command_error)?;
    let value = processor.scan_dimension().map_err(command_error)?.value;
    complete_cold_scan!(
        cold,
        ColdOperation::BoxDimensionAssignment {
            index,
            dimension,
            value,
            global,
        }
    )
}

pub(super) fn scan_unary_scalar_operation(
    cold: &mut ColdOperationSlot,
    processor: &mut CommandProcessor<'_>,
    meaning: Meaning,
    global: bool,
    origin: tex_state::token::OriginId,
) -> Result<(), ExecError> {
    let has_optional_equals = matches!(
        meaning,
        Meaning::UnexpandablePrimitive(
            UnexpandablePrimitive::PrevDepth
                | UnexpandablePrimitive::InteractionMode
                | UnexpandablePrimitive::SpaceFactor
                | UnexpandablePrimitive::PrevGraf
        ) | Meaning::IntParam(_)
            | Meaning::DimenParam(_)
            | Meaning::PageDimension(_)
            | Meaning::PageInteger(_)
    );
    if has_optional_equals {
        let _ = processor.scan_optional_equals().map_err(command_error)?;
    }
    match meaning {
        Meaning::UnexpandablePrimitive(UnexpandablePrimitive::HSkip) => {
            let value = processor.scan_glue(false).map_err(command_error)?.value;
            // pdftex.web §§454, 485, 1003, 1236: an internal zero glue
            // quantity retains the shared `zero_glue` pointer when appended.
            // Scanned literal zero glue and negated internal glue are fresh.
            let shared_zero_glue = processor.scanned_glue_shared_zero();
            complete_cold_scan!(
                cold,
                ColdOperation::HorizontalSkip {
                    value,
                    shared_zero_glue
                }
            )
        }
        Meaning::UnexpandablePrimitive(UnexpandablePrimitive::VSkip) => {
            let value = processor.scan_glue(false).map_err(command_error)?.value;
            let shared_zero_glue = processor.scanned_glue_shared_zero();
            complete_cold_scan!(
                cold,
                ColdOperation::VerticalSkip {
                    value,
                    shared_zero_glue
                }
            )
        }
        Meaning::UnexpandablePrimitive(UnexpandablePrimitive::Kern) => {
            let amount = processor.scan_dimension().map_err(command_error)?.value;
            complete_cold_scan!(cold, ColdOperation::Kern { amount })
        }
        Meaning::UnexpandablePrimitive(UnexpandablePrimitive::PrevDepth) => {
            let value = processor.scan_dimension().map_err(command_error)?.value;
            complete_cold_scan!(cold, ColdOperation::PrevDepth { value })
        }
        Meaning::UnexpandablePrimitive(UnexpandablePrimitive::Penalty) => {
            let amount = processor.scan_integer().map_err(command_error)?.value;
            complete_cold_scan!(cold, ColdOperation::Penalty { amount })
        }
        Meaning::UnexpandablePrimitive(UnexpandablePrimitive::SetLanguage) => {
            let language = processor.scan_integer().map_err(command_error)?.value;
            complete_cold_scan!(cold, ColdOperation::SetLanguage { language })
        }
        Meaning::UnexpandablePrimitive(UnexpandablePrimitive::InteractionMode) => {
            let value = processor.scan_integer().map_err(command_error)?.value;
            complete_cold_scan!(
                cold,
                ColdOperation::SetInteractionModeValue {
                    value,
                    context: processor.diagnostic_context_coordinate(),
                }
            )
        }
        Meaning::UnexpandablePrimitive(UnexpandablePrimitive::SpaceFactor) => {
            let value = processor.scan_integer().map_err(command_error)?.value;
            complete_cold_scan!(cold, ColdOperation::SpaceFactor { value })
        }
        Meaning::UnexpandablePrimitive(UnexpandablePrimitive::PrevGraf) => {
            let value = processor.scan_integer().map_err(command_error)?.value;
            complete_cold_scan!(cold, ColdOperation::PrevGraf { value })
        }
        Meaning::UnexpandablePrimitive(UnexpandablePrimitive::Char) => {
            let value = processor.scan_integer().map_err(command_error)?.value;
            complete_cold_scan!(
                cold,
                ColdOperation::CharacterCode {
                    value,
                    origin,
                    suppress_left_boundary: false,
                }
            )
        }
        Meaning::IntParam(index) => {
            let value = processor.scan_integer().map_err(command_error)?.value;
            complete_cold_scan!(
                cold,
                ColdOperation::IntParam {
                    index,
                    value,
                    global,
                }
            )
        }
        Meaning::DimenParam(index) => {
            let value = processor.scan_dimension().map_err(command_error)?.value;
            complete_cold_scan!(
                cold,
                ColdOperation::DimenParam {
                    index,
                    value,
                    global,
                }
            )
        }
        Meaning::PageDimension(dimension) => {
            let value = processor.scan_dimension().map_err(command_error)?.value;
            complete_cold_scan!(cold, ColdOperation::PageDimension { dimension, value })
        }
        Meaning::PageInteger(integer) => {
            let value = processor.scan_integer().map_err(command_error)?.value;
            complete_cold_scan!(cold, ColdOperation::PageInteger { integer, value })
        }
        _ => unreachable!("unary scalar descriptor restricts command meanings"),
    }
}

pub(super) fn scan_paragraph_shape_assignment(
    cold: &mut ColdOperationSlot,
    processor: &mut CommandProcessor<'_>,
    global: bool,
) -> Result<(), ExecError> {
    let _ = processor.scan_optional_equals().map_err(command_error)?;
    let count = processor
        .scan_integer()
        .map_err(command_error)?
        .value
        .max(0) as usize;
    let mut lines = Vec::new();
    lines
        .try_reserve_exact(count)
        .map_err(|_| ExecError::ArithmeticOverflow)?;
    for _ in 0..count {
        let indent = processor.scan_dimension().map_err(command_error)?.value;
        let width = processor.scan_dimension().map_err(command_error)?.value;
        lines.push(ParagraphShapeLine { indent, width });
    }
    complete_cold_scan!(cold, ColdOperation::ParagraphShape { lines, global })
}

pub(super) fn scan_penalty_array_assignment(
    cold: &mut ColdOperationSlot,
    processor: &mut CommandProcessor<'_>,
    kind: tex_state::PenaltyArrayKind,
    global: bool,
) -> Result<(), ExecError> {
    let _ = processor.scan_optional_equals().map_err(command_error)?;
    let count = processor
        .scan_integer()
        .map_err(command_error)?
        .value
        .max(0) as usize;
    let mut values = Vec::new();
    values
        .try_reserve_exact(count)
        .map_err(|_| ExecError::ArithmeticOverflow)?;
    for _ in 0..count {
        let value = processor.scan_integer().map_err(command_error)?.value;
        values.push(value);
    }
    complete_cold_scan!(
        cold,
        ColdOperation::PenaltyArray {
            kind,
            values,
            global,
        }
    )
}

pub(super) fn scan_font_dimen_assignment(
    cold: &mut ColdOperationSlot,
    processor: &mut CommandProcessor<'_>,
) -> Result<(), ExecError> {
    let number = processor.scan_integer().map_err(command_error)?.value;
    let font = processor.scan_font_selector().map_err(command_error)?;
    let recovery_context =
        (!processor.font_dimen_writable(font, number)).then(|| processor.error_context());
    let _ = processor.scan_optional_equals().map_err(command_error)?;
    let value = processor.scan_dimension().map_err(command_error)?;
    complete_cold_scan!(
        cold,
        ColdOperation::FontDimen {
            font,
            number,
            value: value.value,
            recovery_context,
        }
    )
}

pub(super) fn scan_font_integer_assignment(
    cold: &mut ColdOperationSlot,
    processor: &mut CommandProcessor<'_>,
    primitive: UnexpandablePrimitive,
) -> Result<(), ExecError> {
    let font = processor.scan_font_selector().map_err(command_error)?;
    let _ = processor.scan_optional_equals().map_err(command_error)?;
    let value = processor.scan_integer().map_err(command_error)?.value;
    complete_cold_scan!(
        cold,
        ColdOperation::FontInteger {
            font,
            skew: primitive == UnexpandablePrimitive::SkewChar,
            value,
        }
    )
}

pub(super) fn scan_code_table_assignment(
    cold: &mut ColdOperationSlot,
    processor: &mut CommandProcessor<'_>,
    primitive: UnexpandablePrimitive,
    global: bool,
) -> Result<(), ExecError> {
    let (character, value) = scan_code_table_operands(processor)?;
    complete_cold_scan!(
        cold,
        ColdOperation::CodeTable {
            primitive,
            character,
            value,
            global,
        }
    )
}

/// TeX82 §1230's shared `def_code` operand order for every code table.
/// The hot `\catcode` path and the other cold table paths must consume the
/// character selector, optional equals, and signed value identically.
pub(super) fn scan_code_table_operands(
    processor: &mut CommandProcessor<'_>,
) -> Result<(char, i32), ExecError> {
    let character = processor
        .scan_restricted_integer(RestrictedIntegerClass::CharacterCode)
        .map_err(command_error)?
        .value;
    let character =
        char::from_u32(character as u32).expect("scan_char_num returns a valid character");
    let _ = processor.scan_optional_equals().map_err(command_error)?;
    let value = processor.scan_integer().map_err(command_error)?.value;
    Ok((character, value))
}

pub(super) fn scan_marks_operation(
    cold: &mut ColdOperationSlot,
    processor: &mut CommandProcessor<'_>,
) -> Result<(), ExecError> {
    let class = processor
        .scan_extended_register_index()
        .map_err(command_error)?;
    let text = processor.scan_balanced_text(true).map_err(command_error)?;
    complete_cold_scan!(
        cold,
        ColdOperation::Mark {
            class,
            tokens: text.tokens,
        }
    )
}

pub(super) fn scan_math_family_assignment(
    cold: &mut ColdOperationSlot,
    processor: &mut CommandProcessor<'_>,
    size: tex_command::MathFamilySize,
    global: bool,
) -> Result<(), ExecError> {
    let family = processor.scan_math_family(size).map_err(command_error)?;
    let _ = processor.scan_optional_equals().map_err(command_error)?;
    let font = processor.scan_font_selector().map_err(command_error)?;
    complete_cold_scan!(
        cold,
        ColdOperation::MathFamily {
            family,
            font,
            global,
        }
    )
}

/// Dispatches one already-fetched command through TeX82 §1030's `reswitch:`
/// label and the big case below it.
///
/// This is the shared tail of *every* main-control step, whatever fetched the
/// command: §1030's own `get_x_token`, §1038's `main_loop_lookahead`, or an
/// alignment cell's template-aware delivery. tex.web has no second dispatcher
/// for alignment bodies -- §785's `align_peek` and §1130's `endv` case only
/// bound a cell, and everything between those bounds runs through the same
/// `main_control` big case -- so a caller that reaches `scan_command` without
/// passing through here is dispatching a *narrowed* main control that silently
/// drops whatever this function handles (`umber2-johp.208`).
///
/// Two things are handled here rather than in `scan_command` because tex.web
/// handles them before its big case reaches an assignment:
///
/// - §1211 `prefixed_command`'s `while cur_cmd=prefix` loop. §1210 routes
///   `any_mode(prefix)` -- so `\global`/`\long`/`\outer` (and e-TeX's
///   `\protected`) are prefixes in every mode, never mode-dispatched
///   primitives, and the accumulated `a` is what the assignment cases below
///   consult. Hoisting the loop above `scan_command` keeps that single
///   accumulation point, but only if every dispatch path runs it.
/// - §1045's `any_mode(ignore_spaces): begin <Get the next non-blank non-call
///   token>; goto reswitch; end`.
/// TeX82 §1030's `if tracing_commands>0 then show_cur_cmd_chr` at `reswitch`,
/// reached after `big_switch` and after cases such as §1045 `ignore_spaces`
/// fetch a replacement command. §1211's prefix loop does not return to that
/// label, so its internal fetches remain untraced.
pub(super) fn report_command_trace(
    processor: &mut CommandProcessor<'_>,
    mode: Mode,
    command: &tex_command::CurrentCommand,
    shown_mode: &mut Option<Mode>,
) {
    if processor.int_param(IntParam::TRACING_COMMANDS) > 0 {
        *shown_mode = Some(mode);
        processor.print_command_trace(tex_command::PrintCommand::from_current(command));
    }
}

/// Applies TeX82's §1030 main-control trace boundary to a fetched command.
///
/// A constructed leader payload is one exception: after its box closes,
/// §1078's `box_end` fetches the following glue inside the leader case and
/// never returns to `big_switch`. The split replay lifecycle leaves that
/// internal fetch to the next processor episode, so `pending_leader` retains
/// the canonical boundary distinction and suppresses only §1030's settled
/// unexpandable-command trace. Expansion tracing performed by `get_x_token`
/// remains unchanged.
///
/// The opening brace of an output routine is the other exception. TeX82
/// §1025 consumes it with `scan_left_brace` before entering §1030, whereas
/// split replay delivers it as an explicit step. Suppressing that delivery
/// also leaves the mode prefix pending for the first command in the routine.
///
/// A `\shipout` box constructor is likewise scanner-owned: §§1075/1084 call
/// `scan_box` from the already-traced `leader_ship` case, so its `\hbox`,
/// `\vbox`, or `\vtop` never returns to §1030's `reswitch`. Split replay
/// retains `pending_shipout` across that internal fetch.
pub(super) fn report_main_control_command_trace(
    processor: &mut CommandProcessor<'_>,
    mode: Mode,
    command: &tex_command::CurrentCommand,
    boxes: &ReplayBoxes,
    shown_mode: &mut Option<Mode>,
) {
    // Expansion can invoke §299 itself for e-TeX's `\tracingifs`. Its mode
    // prefix and `shown_mode` transition precede this settled command.
    if processor.command_trace_printed() {
        *shown_mode = Some(mode);
    }
    let output_routine_opening = boxes.output_routine_opening_pending
        && matches!(
            command.meaning(),
            ResolvedMeaning::Static(Meaning::CharToken {
                cat: Catcode::BeginGroup,
                ..
            })
        );
    let shipout_box_constructor = boxes.pending_shipout
        && matches!(
            command.meaning(),
            ResolvedMeaning::Static(Meaning::UnexpandablePrimitive(
                UnexpandablePrimitive::HBox
                    | UnexpandablePrimitive::VBox
                    | UnexpandablePrimitive::VTop
            ))
        );
    if boxes.pending_leader.is_none() && !output_routine_opening && !shipout_box_constructor {
        report_command_trace(processor, mode, command, shown_mode);
    }
}

pub(super) fn prepare_command_trace(
    processor: &mut CommandProcessor<'_>,
    mode: Mode,
    shown_mode: Option<Mode>,
) {
    // The mode text is owned because expansion may retain it until a later
    // command in this processor episode.  Do not allocate that ownership when
    // neither command nor conditional tracing can consume the prefix: this is
    // the ordinary production path and this boundary is crossed once per
    // main-control operation.
    let tracing_can_consume_prefix = processor.int_param(IntParam::TRACING_COMMANDS) > 0
        || processor.int_param(IntParam::TRACING_IFS) > 0;
    let mode_prefix = (tracing_can_consume_prefix && shown_mode != Some(mode))
        .then(|| mode_text_for_command_trace(mode).into());
    processor.set_command_trace_mode_prefix(mode_prefix);
}

pub(super) fn scan_leaders_step(
    cold: &mut ColdOperationSlot,
    processor: &mut CommandProcessor<'_>,
    primitive: UnexpandablePrimitive,
    mode: Mode,
) -> Result<(), ExecError> {
    let kind = crate::box_runtime::leader_glue_kind(primitive);
    let payload = processor.scan_leader_payload().map_err(command_error)?;
    match payload {
        ScannedLeaderPayload::Missing => {
            complete_cold_scan!(cold, ColdOperation::MissingLeaderPayload)
        }
        ScannedLeaderPayload::Construction(construction) => {
            complete_cold_scan!(cold, ColdOperation::BeginLeaderBox { construction, kind })
        }
        ScannedLeaderPayload::Rule(rule) => {
            let payload = LeaderPayload::Rule {
                width: rule.width,
                height: rule.height,
                depth: rule.depth,
            };
            let result = LeaderGlueResult::Payload { kind, payload };
            let mut destination = None;
            if next_non_blank_non_relax_x_token_into(processor, &mut destination)
                .map_err(command_error)?
                != tex_command::DeliveryStatus::Command
            {
                return Err(ExecError::MissingToken {
                    context: "leader glue",
                });
            }
            let mut glue_command = destination;
            if !scan_leader_glue_command(cold, processor, &mut glue_command, mode, result)? {
                return complete_cold_scan!(cold, ColdOperation::LeadersNotFollowedByGlue);
            }
            Ok(())
        }
        // Register payloads must retain their destructive/copy ownership at
        // replay time.  Keep the command scanner's completed glue read, then
        // use the regular typed box read path to obtain the node.
        ScannedLeaderPayload::BoxRegister { index, copy } => {
            let result = LeaderGlueResult::Register { kind, index, copy };
            let mut destination = None;
            if next_non_blank_non_relax_x_token_into(processor, &mut destination)
                .map_err(command_error)?
                != tex_command::DeliveryStatus::Command
            {
                return Err(ExecError::MissingToken {
                    context: "leader glue",
                });
            }
            let mut glue_command = destination;
            if !scan_leader_glue_command(cold, processor, &mut glue_command, mode, result)? {
                return complete_cold_scan!(cold, ColdOperation::LeadersNotFollowedByGlue);
            }
            Ok(())
        }
    }
}

pub(super) fn scan_leader_glue_command(
    cold: &mut ColdOperationSlot,
    processor: &mut CommandProcessor<'_>,
    command: &mut Option<tex_command::CurrentCommand>,
    mode: Mode,
    result: LeaderGlueResult,
) -> Result<bool, ExecError> {
    let horizontal = matches!(
        mode,
        Mode::Horizontal | Mode::RestrictedHorizontal | Mode::Math | Mode::DisplayMath
    );
    let primitive = match command
        .as_ref()
        .expect("leader glue scanner owns its current command")
        .meaning()
    {
        ResolvedMeaning::Static(Meaning::UnexpandablePrimitive(primitive)) => primitive,
        _ => {
            processor
                .back_input(
                    command
                        .take()
                        .expect("leader glue scanner owns its current command"),
                )
                .map_err(command_error)?;
            return Ok(false);
        }
    };
    if (horizontal && primitive == UnexpandablePrimitive::HSkip)
        || (!horizontal && primitive == UnexpandablePrimitive::VSkip)
    {
        let glue = processor.scan_glue(false).map_err(command_error)?.value;
        write_completed_leader_glue(cold, result, glue, processor.scanned_glue_shared_zero());
        return Ok(true);
    }
    let infinite = match (horizontal, primitive) {
        (true, UnexpandablePrimitive::HFil) | (false, UnexpandablePrimitive::VFil) => {
            Some((Order::Fil, false, false))
        }
        (true, UnexpandablePrimitive::HFill) | (false, UnexpandablePrimitive::VFill) => {
            Some((Order::Fill, false, false))
        }
        (true, UnexpandablePrimitive::HSs) | (false, UnexpandablePrimitive::VSs) => {
            Some((Order::Fil, false, true))
        }
        (true, UnexpandablePrimitive::HFilNeg) | (false, UnexpandablePrimitive::VFilNeg) => {
            Some((Order::Fil, true, false))
        }
        _ => None,
    };
    let Some((order, negative, shrink)) = infinite else {
        processor
            .back_input(
                command
                    .take()
                    .expect("leader glue scanner owns its current command"),
            )
            .map_err(command_error)?;
        return Ok(false);
    };
    let unit = Scaled::from_raw(if negative {
        -Scaled::UNITY
    } else {
        Scaled::UNITY
    });
    let zero = Scaled::from_raw(0);
    let glue = if shrink {
        GlueSpec {
            width: zero,
            stretch: zero,
            stretch_order: Order::Normal,
            shrink: unit,
            shrink_order: order,
        }
    } else {
        GlueSpec {
            width: zero,
            stretch: unit,
            stretch_order: order,
            shrink: zero,
            shrink_order: Order::Normal,
        }
    };
    write_completed_leader_glue(cold, result, glue, false);
    Ok(true)
}

fn write_completed_leader_glue(
    cold: &mut ColdOperationSlot,
    result: LeaderGlueResult,
    glue: GlueSpec,
    shared_zero_glue: bool,
) {
    write_cold_scan!(
        cold,
        match result {
            LeaderGlueResult::Payload { kind, payload } => ColdOperation::Leaders {
                kind,
                payload,
                glue,
                shared_zero_glue,
            },
            LeaderGlueResult::Register { kind, index, copy } => ColdOperation::LeaderRegister {
                kind,
                index,
                copy,
                glue,
                shared_zero_glue,
            },
        }
    );
}

/// Recognizes membership in TeX82 §1090's shared vertical-mode
/// `back_input; new_graf(true)` case, listed there as
/// `vmode+letter,vmode+other_char,vmode+char_num,vmode+char_given,`
/// `vmode+math_shift,vmode+un_hbox,vmode+vrule,vmode+accent,`
/// `vmode+discretionary,vmode+hskip,vmode+valign,vmode+ex_space,`
/// `vmode+no_boundary`.
///
/// The caller has already established that the mode is (internal) vertical:
/// tex.web's big case is `case abs(mode)+cur_cmd of`, so `vmode+x` covers both
/// `vmode` and `-vmode`. Membership is decided purely from the delivered
/// command, exactly as tex.web decides it from `cur_cmd`.
pub(super) fn starts_paragraph_in_vertical_mode(meaning: ResolvedMeaning) -> bool {
    match meaning {
        // `vmode+letter`, `vmode+other_char`, and `vmode+math_shift`. A
        // `spacer` is deliberately absent: §1045's `vmode+spacer: do_nothing`
        // leaves vertical mode untouched, and every other category code
        // (braces, `#`, `^`, `_`, `~`) has its own case elsewhere.
        ResolvedMeaning::Static(Meaning::CharToken { cat, .. }) => {
            matches!(cat, Catcode::Letter | Catcode::Other | Catcode::MathShift)
        }
        // `vmode+char_given`: a `\chardef`'d token (§1224 installs it as
        // `char_given`), which §1090 treats exactly like `char_num`.
        ResolvedMeaning::Static(Meaning::CharGiven(_)) => true,
        ResolvedMeaning::Static(Meaning::UnexpandablePrimitive(primitive)) => matches!(
            primitive,
            // `vmode+char_num`: §265's `primitive("char",char_num,0)`.
            UnexpandablePrimitive::Char
                // `vmode+un_hbox`: §1107 installs `\unhbox` and
                // `\unhcopy` under the one `un_hbox` command code. `un_vbox`
                // is not in this group -- `\unvbox` legitimately appends an
                // unboxed vertical list to the enclosing vertical list.
                | UnexpandablePrimitive::UnHBox
                | UnexpandablePrimitive::UnHCopy
                // `vmode+vrule`: §265's `primitive("vrule",vrule,0)`.
                // `\hrule` is instead §1056's `vmode+hrule:
                // tail_append(scan_rule_spec)`, which stays in vertical mode.
                | UnexpandablePrimitive::VRule
                // `vmode+accent`: §265's `primitive("accent",accent,0)`.
                | UnexpandablePrimitive::Accent
                // `vmode+discretionary`: §1114 installs both `\-`
                // (chr 1) and `\discretionary` (chr 0) as `discretionary`.
                | UnexpandablePrimitive::Discretionary
                | UnexpandablePrimitive::DiscretionaryHyphen
                // `vmode+hskip`: §1058 installs `\hskip`, `\hfil`,
                // `\hfill`, `\hss`, and `\hfilneg` under the one `hskip`
                // command code. `\kern` is `kern`, not `hskip`, and §1057's
                // `vmode+kern` appends to the vertical list instead.
                | UnexpandablePrimitive::HSkip
                | UnexpandablePrimitive::HFil
                | UnexpandablePrimitive::HFill
                | UnexpandablePrimitive::HSs
                | UnexpandablePrimitive::HFilNeg
                // `vmode+valign`: §265's `primitive("valign",valign,0)`.
                // e-TeX 2.6 [53a.3826--3883] deliberately gives all four
                // text-direction primitives this same command code with
                // nonzero modifiers. TeX §1090 dispatches by command code,
                // so they also start a paragraph before their hmode action.
                | UnexpandablePrimitive::VAlign
                | UnexpandablePrimitive::BeginL
                | UnexpandablePrimitive::EndL
                | UnexpandablePrimitive::BeginR
                | UnexpandablePrimitive::EndR
                // `vmode+ex_space`: §265's `primitive("␣",ex_space,0)`.
                | UnexpandablePrimitive::ControlSpace
                // `vmode+no_boundary`: §265's
                // `primitive("noboundary",no_boundary,0)`.
                | UnexpandablePrimitive::NoBoundary
        ),
        _ => false,
    }
}

#[allow(clippy::too_many_arguments)] // mirrors TeX main-control dispatch inputs
pub(super) fn scan_command(
    processor: &mut CommandProcessor<'_>,
    command: &mut ScannedCommand,
    cold: &mut ColdOperationSlot,
    global: bool,
    flags: MeaningFlags,
    mode: Mode,
    boxes: &ReplayBoxes,
    innermost_group: Option<GroupKind>,
    job_is_all_over: bool,
    display_eq_no: bool,
    set_box_allowed: bool,
    shown_mode: &mut Option<Mode>,
) -> Result<(), ExecError> {
    if let ResolvedMeaning::Static(Meaning::UnexpandablePrimitive(
        primitive @ (UnexpandablePrimitive::TextFont
        | UnexpandablePrimitive::ScriptFont
        | UnexpandablePrimitive::ScriptScriptFont),
    )) = command.meaning()
    {
        let size = tex_command::MathFamilySize::of_primitive(primitive)
            .expect("the outer match restricts this to `def_family`");
        return scan_math_family_assignment(cold, processor, size, global);
    }
    // Math operands are scanned exclusively by `tex-command`.  The replay
    // driver receives a typed scalar request and schedules any opaque field
    // episode only after this processor borrow has ended.
    if matches!(mode, Mode::Math | Mode::DisplayMath)
        && let ResolvedMeaning::Static(Meaning::UnexpandablePrimitive(
            primitive @ (UnexpandablePrimitive::Left
            | UnexpandablePrimitive::Right
            | UnexpandablePrimitive::Middle),
        )) = command.meaning()
    {
        let kind = match primitive {
            UnexpandablePrimitive::Left => MathDelimiterBoundaryKind::Left,
            UnexpandablePrimitive::Right => MathDelimiterBoundaryKind::Right,
            UnexpandablePrimitive::Middle => MathDelimiterBoundaryKind::Middle,
            _ => unreachable!(),
        };
        let boundary = match processor.scan_math_delimiter_boundary(kind) {
            Ok(boundary) => boundary,
            Err(error) => {
                let error = command_error(error);
                return Err(error);
            }
        };
        return retain_cold_operation(command, cold, ColdOperation::MathDelimiter(boundary));
    }
    if matches!(mode, Mode::Math | Mode::DisplayMath)
        && let Some(request) = processor
            .scan_math_request(command)
            .map_err(command_error)?
    {
        return retain_cold_operation(command, cold, ColdOperation::Math(request));
    }
    if matches!(mode, Mode::Math | Mode::DisplayMath)
        && let ResolvedMeaning::Static(Meaning::CharToken {
            cat: Catcode::Superscript,
            ..
        }) = command.meaning()
    {
        return retain_cold_operation(
            command,
            cold,
            ColdOperation::Math(MathRequest::Script(tex_command::ScannedMathScript {
                kind: MathScriptKind::Superscript,
                provenance: tex_command::StructuredProvenance {
                    primary: command.origin(),
                },
            })),
        );
    }
    if matches!(mode, Mode::Math | Mode::DisplayMath)
        && let ResolvedMeaning::Static(Meaning::CharToken {
            cat: Catcode::Subscript,
            ..
        }) = command.meaning()
    {
        return retain_cold_operation(
            command,
            cold,
            ColdOperation::Math(MathRequest::Script(tex_command::ScannedMathScript {
                kind: MathScriptKind::Subscript,
                provenance: tex_command::StructuredProvenance {
                    primary: command.origin(),
                },
            })),
        );
    }

    if boxes.output_routine_opening_pending
        && matches!(
            command.meaning(),
            ResolvedMeaning::Static(Meaning::CharToken {
                cat: Catcode::BeginGroup,
                ..
            })
        )
    {
        return retain_cold_operation(command, cold, ColdOperation::OutputRoutineOpeningBrace);
    }
    // `align_error`'s inserted brace is an actual execution group, even when
    // it appears inside a replayed box body.  It must therefore win over the
    // box body's brace-depth bookkeeping so §1131 can observe it at end-v.
    if boxes.recovery_simple_group_pending
        && matches!(
            command.meaning(),
            ResolvedMeaning::Static(Meaning::CharToken {
                cat: Catcode::BeginGroup,
                ..
            })
        )
    {
        return retain_cold_operation(command, cold, ColdOperation::BeginSimpleGroup);
    }
    if boxes.recovery_simple_group_open
        && matches!(
            command.meaning(),
            ResolvedMeaning::Static(Meaning::CharToken {
                cat: Catcode::EndGroup,
                ..
            })
        )
    {
        return retain_cold_operation(command, cold, ColdOperation::EndSimpleGroup);
    }
    // TeX82 §1068 dispatches a right brace from the current `cur_group`.
    // An ancestor simple group must not make a nested box's body closer look
    // like an ordinary group closer.
    if innermost_group == Some(GroupKind::Simple)
        && matches!(
            command.meaning(),
            ResolvedMeaning::Static(Meaning::CharToken {
                cat: Catcode::EndGroup,
                ..
            })
        )
    {
        return retain_cold_operation(
            command,
            cold,
            ColdOperation::LeaveGroup {
                kind: GroupKind::Simple,
                context: "ordinary simple group",
            },
        );
    }
    // TeX82 §1186's `math_group` arm of `handle_right_brace` (the brace that
    // closes a subformula scanned by §1151's `scan_math`) and §1174's
    // `math_choice_group` arm (the brace that closes one `\mathchoice`
    // branch). §1153 and §1172/§1174 opened these levels with `push_math`,
    // so each pair really does bracket a save-stack level and its closer must
    // not fall through to the ordinary or box brace arms below.
    if let Some(kind @ (GroupKind::Math | GroupKind::MathChoice)) = innermost_group
        && matches!(
            command.meaning(),
            ResolvedMeaning::Static(Meaning::CharToken {
                cat: Catcode::EndGroup,
                ..
            })
        )
    {
        return retain_cold_operation(command, cold, ColdOperation::EndMathGroup(kind));
    }
    if innermost_group == Some(GroupKind::Disc)
        && matches!(
            command.meaning(),
            ResolvedMeaning::Static(Meaning::CharToken {
                cat: Catcode::EndGroup,
                ..
            })
        )
    {
        return retain_cold_operation(command, cold, ColdOperation::DiscretionaryPartEnd);
    }
    // TeX82 §1150's `mmode+left_brace`: a bare explicit brace encountered
    // directly in math mode starts a subformula that becomes the nucleus of a
    // freshly appended noad -- `tail_append(new_noad); back_input;
    // scan_math(nucleus(tail))` -- rather than an ordinary `simple_group`
    // scope. This must be checked before the general brace arms below: a math
    // formula nested inside an active box body (for example plain.tex's
    // `\maketable` macro, which replays its whole `\halign` argument inside
    // `\setbox1=\vbox{#2}`) otherwise had its bare `{`/`}` swallowed with no
    // noad ever appended, so a following `^`/`_` incorrectly saw the
    // *enclosing* list's last node (an ordinary character, from *outside*
    // the formula) as its attachment target instead of a fresh empty
    // nucleus. Reusing the existing `TextField(Ord)` request (the same
    // completed-field plumbing `\mathord{...}` already drives) is exact:
    // `scan_math`'s brace case and `\mathord`'s explicit field scan both
    // bottom out in one §1153 `math_group`/`fin_mlist` cycle, and an
    // Ord-classified noad is what an unornamented brace group produces. A
    // box's own mandatory opening brace never reaches this dispatch at all:
    // `scan_left_brace` (TeX82 §403) consumed it while the construction was
    // still being scanned.
    if matches!(mode, Mode::Math | Mode::DisplayMath)
        && let ResolvedMeaning::Static(Meaning::CharToken {
            cat: Catcode::BeginGroup,
            ..
        }) = command.meaning()
    {
        processor
            .back_input(command.take_current())
            .map_err(command_error)?;
        return retain_cold_operation(
            command,
            cold,
            ColdOperation::Math(MathRequest::TextField(MathTextFieldKind::Ord)),
        );
    }
    // TeX82 §1068's `handle_right_brace` dispatches purely on `cur_group`, so
    // a box body's own closing brace is exactly the one delivered while the
    // innermost group is still the group `scan_spec`/`begin_insert_or_adjust`
    // opened for that body. Braces nested inside the body opened ordinary
    // `simple_group` levels of their own (§1063), and §1069's `simple_group:
    // unsave` -- reached through the `EndOrdinaryGroup` arm above -- closes
    // those. No separate brace-depth count is kept: the save stack already
    // holds every open level, and counting braces instead silently skipped
    // `unsave`, losing both the nested group's local restores and the
    // `\aftergroup` tokens §282 backs up when it pops.
    if let Some(box_state) = boxes.active_boxes.last()
        && innermost_group == Some(box_state.group_kind)
        && matches!(
            command.meaning(),
            ResolvedMeaning::Static(Meaning::CharToken {
                cat: Catcode::EndGroup,
                ..
            })
        )
    {
        let threshold = match box_state.kind {
            ReplayBoxKind::VBox | ReplayBoxKind::VTop | ReplayBoxKind::VCenter => 1,
            ReplayBoxKind::Insert(..) => 2,
            ReplayBoxKind::HBox => 0,
        };
        if threshold != 0 && partoken_context_replays(processor, mode, threshold) {
            processor
                .insert_partoken_before(command.take_current())
                .map_err(command_error)?;
            return retain_cold_operation(command, cold, ColdOperation::Continue);
        }
        return retain_cold_operation(
            command,
            cold,
            ColdOperation::BoxEndGroup {
                ships_out: box_state.ships_out,
                current_line: i32::try_from(processor.current_file_line_number())
                    .unwrap_or(i32::MAX),
            },
        );
    }
    // TeX82 §1016 opens `output_group` before replaying the braced output
    // token list. A box body nested in that list owns its closing brace first;
    // only the live output group can close the enclosing output routine.
    if boxes.output_routine_active
        && innermost_group == Some(GroupKind::Output)
        && matches!(
            command.meaning(),
            ResolvedMeaning::Static(Meaning::CharToken {
                cat: Catcode::EndGroup,
                ..
            })
        )
    {
        if partoken_context_replays(processor, mode, 2) {
            processor
                .insert_partoken_before(command.take_current())
                .map_err(command_error)?;
            return retain_cold_operation(command, cold, ColdOperation::Continue);
        }
        return retain_cold_operation(command, cold, ColdOperation::EndOutputRoutine);
    }
    // TeX82 §1090's `@<Cases of |main_control| that build boxes and lists@>`
    // opens with one shared vertical-mode case, not thirteen separate ones:
    //
    //     vmode+letter,vmode+other_char,vmode+char_num,vmode+char_given,
    //     vmode+math_shift,vmode+un_hbox,vmode+vrule,
    //     vmode+accent,vmode+discretionary,vmode+hskip,vmode+valign,
    //     vmode+ex_space,vmode+no_boundary:
    //       begin back_input; new_graf(true); end;
    //
    // Every member takes the same two actions in the same order, *before* any
    // operand of its own is looked at: the triggering command is pushed back
    // (§325 `back_input`, which opens a `backed_up` input level), and §1091
    // `new_graf` then opens the paragraph and pushes `\everypar`. The backed-up
    // command is redelivered afterwards and dispatched again, now in horizontal
    // mode, where it scans its operand.
    //
    // Scanning the operand here instead -- `\char`'s character number,
    // `\hskip`'s glue, `\vrule`'s rule spec, `\accent`'s accent number and base
    // character, `\discretionary`'s three lists -- reads it in vertical mode,
    // before `\everypar` has run and before the paragraph's horizontal list
    // exists, and skips the backup level and redelivery entirely.
    if matches!(mode, Mode::Vertical | Mode::InternalVertical)
        && starts_paragraph_in_vertical_mode(command.meaning())
    {
        processor
            .back_input(command.take_current())
            .map_err(command_error)?;
        return retain_cold_operation(command, cold, ColdOperation::ParagraphStart);
    }
    scan_cold_operation(
        processor,
        command,
        cold,
        global,
        flags,
        mode,
        boxes,
        innermost_group,
        job_is_all_over,
        display_eq_no,
        set_box_allowed,
        shown_mode,
    )
}
