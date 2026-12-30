//! Command delivery, preflight scanning, and typed retry transitions.

use super::*;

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

pub(super) fn scan_unary_scalar_operation(
    cold: &mut ColdOperationSlot,
    processor: &mut CommandProcessor<'_>,
    meaning: Meaning,
    origin: tex_state::token::OriginId,
) -> Result<(), ExecError> {
    match meaning {
        Meaning::UnexpandablePrimitive(UnexpandablePrimitive::HSkip) => {
            let value = processor.scan_glue(false).map_err(command_error)?.value;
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
        Meaning::UnexpandablePrimitive(UnexpandablePrimitive::Penalty) => {
            let amount = processor.scan_integer().map_err(command_error)?.value;
            complete_cold_scan!(cold, ColdOperation::Penalty { amount })
        }
        Meaning::UnexpandablePrimitive(UnexpandablePrimitive::SetLanguage) => {
            let language = processor.scan_integer().map_err(command_error)?.value;
            complete_cold_scan!(cold, ColdOperation::SetLanguage { language })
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
        _ => unreachable!("unary scalar descriptor restricts command meanings"),
    }
}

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
