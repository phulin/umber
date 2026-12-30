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
