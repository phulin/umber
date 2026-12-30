//! Semantic application of typed cold operations.
//!
//! The handler mutates one admitted [`tex_state::Universe`], the
//! [`ModeNest`], and the [`CommandState`] used by fused hot dispatch.
//! It owns no fallback executor and performs no input delivery.

use super::super::*;
use super::alignment::*;
use super::operation::*;
use super::pdf::*;
use super::support::*;

pub(in crate::main_control) fn enter_group(
    stores: &mut tex_state::Universe,
    command: &mut tex_command::CommandState,
    diagnostic_effects: &mut DiagnosticEffects,
    kind: GroupKind,
) {
    let entered_line = command.current_file_line_number();
    let frame = command
        .begin_group(stores, kind, entered_line)
        .expect("executor and command group stacks remain synchronized");
    let level = u32::try_from(stores.execution_group_depth()).unwrap_or(u32::MAX);
    stores.trace_group_enter(diagnostic_effects, frame.kind(), level, entered_line);
}

pub(in crate::main_control) fn leave_group_payloads(
    stores: &mut tex_state::Universe,
    command: &mut tex_command::CommandState,
    diagnostic_effects: &mut DiagnosticEffects,
    kind: GroupKind,
) -> Result<Vec<tex_state::token::TracedTokenWord>, tex_command::CommandGroupError> {
    let frame = stores
        .group_frames()
        .last()
        .copied()
        .ok_or(tex_command::CommandGroupError::NoOpenGroup)?;
    let level = u32::try_from(stores.execution_group_depth()).unwrap_or(u32::MAX);
    let closed = command.end_group(stores, kind)?;
    // e-TeX [19.282--283]: each trace observes the already restored/retained
    // live word, and all of them precede §282's `\aftergroup` backups.
    crate::assignments::tracing::trace_group_restorations(
        stores,
        diagnostic_effects,
        closed.restorations(),
    );
    stores.trace_group_leave(
        diagnostic_effects,
        frame.kind(),
        level,
        frame.entered_line(),
    );
    Ok(closed.into_aftergroup())
}

/// Commits one rootless register or parameter assignment, TeX82 §1228's
/// `word_define` or `define` of a scanned value. The admitted run's cold
/// arms and the command lane share it. Returns `None` for every other
/// operation.
pub(in crate::main_control) fn commit_scalar_assignment(
    operation: &ColdOperation,
    profile: CommandProfile,
    stores: &mut tex_state::Universe,
    diagnostic_effects: &mut DiagnosticEffects,
) -> Option<crate::assignments::committer::MutationReceipt> {
    let mut committer = AssignmentCommitter::new(stores, diagnostic_effects);
    let receipt = match operation {
        ColdOperation::Count {
            index,
            value,
            global,
        } => committer.count(*index, *value, *global),
        ColdOperation::Dimen {
            index,
            value,
            global,
        } => committer.dimension(*index, *value, *global),
        ColdOperation::IntParam {
            index,
            value,
            global,
        } => {
            let key = parameter_mutation_key_for_dialect(
                profile.dialect(),
                ParameterClass::Integer,
                *index,
            );
            committer.int_parameter(*index, *value, key, *global)
        }
        ColdOperation::DimenParam {
            index,
            value,
            global,
        } => {
            let key = parameter_mutation_key_for_dialect(
                profile.dialect(),
                ParameterClass::Dimension,
                *index,
            );
            committer.dimension_parameter(*index, *value, key, *global)
        }
        ColdOperation::GlueParam {
            index,
            value,
            global,
        } => {
            let key =
                parameter_mutation_key_for_dialect(profile.dialect(), ParameterClass::Glue, *index);
            committer.glue_parameter(*index, *value, key, *global)
        }
        _ => return None,
    };
    Some(receipt)
}

impl MainControl {
#[allow(clippy::too_many_arguments)] // applies the complete canonical replay state atomically
pub(in crate::main_control) fn apply_cold_operation(
    &mut self,
    scanned: &mut ColdOperation,
    stores: &mut tex_state::Universe,
    diagnostic_effects: &mut DiagnosticEffects,
    resource_provider: &mut Option<&mut dyn ResourceProvider>,
    font_resource: Option<&FontResource>,
) -> Result<ReplayStep, ExecError> {
    match scanned {
        ColdOperation::Continue => Ok(ReplayStep::Continue),
        ColdOperation::MacroDefinition {
            target,
            definition,
            flags,
            global,
        } => {
            crate::box_runtime::flush_pending_hchars_with_fuel(
                &mut self.modes,
                stores,
                diagnostic_effects,
                self.fuel.fuel_mut(),
            )?;
            let observed_definition = self.observes_mutations().then_some(*definition);
            assignment_tracing::trace_meaning_write(
                stores,
                diagnostic_effects,
                Token::Cs(*target),
                true,
                *global,
                |stores| {
                    stores
                        .assign_resolved_meaning(
                            *target,
                            tex_state::meaning::ResolvedMeaning::Macro {
                                flags: *flags,
                                definition: *definition,
                            },
                            assignment_scope(*global),
                        )
                        .expect("macro target belongs to the admitted generation");
                },
            );
            if let Some(definition) = observed_definition {
                let stored = stores.definition(definition);
                if flags.contains(MeaningFlags::PROTECTED) {
                    self.retain_hot_observation(CommandObservation::TokenList(
                        TokenListRecord {
                            transition: "complete",
                            purpose: "protected_macro",
                            tokens: observed_macro_body(
                                stored.parameter_text(),
                                stored.replacement_text(),
                                stores,
                            ),
                        },
                    ));
                }
                let record = MutationRecord {
                    target: MutationTarget::Meaning,
                    key: ObservationValue::Name(stores.resolve(*target).to_owned()),
                    value: ObservationValue::Tokens(observed_stored_macro_body(
                        *flags,
                        stored.parameter_text(),
                        stored.replacement_text(),
                        stores,
                    )),
                    global: *global,
                };
                self.retain_assignment_receipt(
                    crate::assignments::committer::MutationReceipt::observed(record),
                );
            }
            Ok(ReplayStep::Continue)
        }
        ColdOperation::Let {
            target,
            meaning,
            global,
        } => {
            crate::box_runtime::flush_pending_hchars_with_fuel(
                &mut self.modes,
                stores,
                diagnostic_effects,
                self.fuel.fuel_mut(),
            )?;
            let mut meaning = *meaning;
            if *global
                && let tex_state::meaning::ResolvedMeaning::Macro { definition, .. } = &mut meaning
            {
                *definition = stores.promote_definition_global(*definition).map_err(|_| {
                    ExecError::Command(tex_command::CommandError::Fatal(
                        tex_command::FatalError::overflow("definition arena", i32::MAX),
                    ))
                })?;
            }
            let redundant = if !*global && stores.int_param(IntParam::ETEX_EXTENDED_MODE) > 0 {
                let current = stores.meaning(*target);
                crate::assignments::committer::redundant_local_assignment(
                    true, &current, &meaning, false,
                )
            } else {
                false
            };
            let committed = !redundant;
            assignment_tracing::trace_meaning_write(
                stores,
                diagnostic_effects,
                Token::Cs(*target),
                committed,
                *global,
                |stores| {
                    if committed {
                        stores
                            .assign_resolved_meaning(*target, meaning, assignment_scope(*global))
                            .expect("let target belongs to the admitted generation");
                    }
                },
            );
            if committed && self.observes_mutations() {
                let record = MutationRecord {
                    target: MutationTarget::Meaning,
                    key: ObservationValue::Name(stores.resolve(*target).to_owned()),
                    value: meaning_mutation_value(meaning, stores),
                    global: *global,
                };
                self.retain_assignment_receipt(
                    crate::assignments::committer::MutationReceipt::observed(record),
                );
            }
            Ok(ReplayStep::Continue)
        }
        ColdOperation::EnterGroup(kind) => {
            crate::box_runtime::flush_pending_hchars_with_fuel(
                &mut self.modes,
                stores,
                diagnostic_effects,
                self.fuel.fuel_mut(),
            )?;
            enter_group(stores, &mut self.command, diagnostic_effects, *kind);
            Ok(ReplayStep::Continue)
        }
        ColdOperation::LeaveGroup { kind, context } => {
            crate::box_runtime::flush_pending_hchars_with_fuel(
                &mut self.modes,
                stores,
                diagnostic_effects,
                self.fuel.fuel_mut(),
            )?;
            self.warn_cross_file_group_close(stores, diagnostic_effects);
            let aftergroup =
                leave_group_payloads(stores, &mut self.command, diagnostic_effects, *kind)
                    .map_err(|_| ExecError::MissingToken { context })?;
            self.schedule_aftergroup_tokens(stores, diagnostic_effects, aftergroup)?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::AlignmentTemplateEntered => {
            // TeX82 §§1034--1038's character lookahead calls `get_next`,
            // whose alignment interception inserts the v-template and then
            // resumes that same lookahead. Characters at the end of a cell
            // body can therefore ligate or kern with the v-template prefix.
            // The run ends at §1131's `endv` below, before `fin_col` advances
            // across a tab or span delimiter.
            let _active = self.active_alignment.as_mut().ok_or(ExecError::MissingToken {
                context: "active replay alignment",
            })?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::Relax => {
            // TeX82 §1030 reaches §1045's do-nothing arm only after leaving
            // the ligature loop. The command itself has no list effect, but
            // it is still a word boundary: `?\\relax\\char96` must not form
            // the `?`` ligature across the relax.
            crate::box_runtime::flush_pending_hchars_with_fuel(
                &mut self.modes,
                stores,
                diagnostic_effects,
                self.fuel.fuel_mut(),
            )?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::TextDirection { direction, enabled } => {
            if *enabled {
                crate::box_runtime::flush_pending_hchars_with_fuel(
                    &mut self.modes,
                    stores,
                    diagnostic_effects,
                    self.fuel.fuel_mut(),
                )?;
                self.modes
                    .current_list_mutation()
                    .construct(stores, |destination| {
                        destination.direction(*direction);
                    });
            } else {
                let name = match direction {
                    tex_state::node::Direction::BeginM => "beginM",
                    tex_state::node::Direction::EndM => "endM",
                    tex_state::node::Direction::BeginL => "beginL",
                    tex_state::node::Direction::EndL => "endL",
                    tex_state::node::Direction::BeginR => "beginR",
                    tex_state::node::Direction::EndR => "endR",
                };
                // etex.ch's `eTeX_enabled`: one report for every optional
                // feature, so the help names the disabled feature generally
                // rather than the primitive the message already named.
                let context = self.command.output_open_context(stores);
                report_escaped_error(
                    stores,
                    diagnostic_effects,
                    "Improper ",
                    name,
                    "",
                    &["Sorry, this optional e-TeX feature has been disabled."],
                    context,
                )?;
            }
            Ok(ReplayStep::Continue)
        }
        ColdOperation::AlignPeekRestart { alignment } => {
            let active = self.active_alignment
                .as_mut()
                .filter(|active| active.identity == *alignment)
                .ok_or(ExecError::MissingToken {
                    context: "alignment restart lookahead",
                })?;
            active.align_peek_pending = true;
            active.align_peek_after_noalign = true;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::MissingMathShift => {
            // TeX82 §1047's `insert_dollar_sign` diagnostic; the matching
            // input recovery (backing up the offending command behind an
            // inserted `$`) already ran in `recover_missing_math_shift`.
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
            )?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::MissingAlignmentCr => {
            // TeX82 §1132 reaches §82's `ins_error` only after §325 has
            // backed up the brace and frozen `\cr` has been inserted. The
            // open context therefore labels the repair `<inserted text>` and
            // leaves the original brace below it as `<to be read again>`.
            let context = self.command.output_open_context(stores);
            crate::error_report::report_error(
                stores,
                diagnostic_effects,
                "Missing \\cr inserted",
                &["I'm guessing that you meant to end an alignment here."],
                context,
            )?;
            Ok(ReplayStep::Continue)
        }
        // These are intercepted by `MainControl::apply_operation`, where
        // the owning opaque episode and mutable replay driver are available.
        ColdOperation::ReplayCompleted(episode) => {
            self.completed_replay_episode = Some(*episode);
            Ok(ReplayStep::Continue)
        }
        ColdOperation::Math(request) => {
            let request = *request;
            if matches!(request, MathRequest::Choice) {
                self.with_transient_command_snapshot(stores, |this, stores| {
                    this.apply_math_request(request, stores, diagnostic_effects, resource_provider)
                })
            } else {
                self.apply_math_request(request, stores, diagnostic_effects, resource_provider)
            }
        }
        ColdOperation::DisplayAlignmentRecovery => {
            self.recover_display_alignment_closer(stores, diagnostic_effects, resource_provider)
        }
        ColdOperation::MathDelimiter(boundary) => {
            self.apply_math_delimiter(*boundary, stores, diagnostic_effects)
        }
        ColdOperation::MathFamily {
            family,
            font,
            global,
        } => {
            AssignmentCommitter::new(stores, diagnostic_effects).try_unscoped(
                None,
                |stores| {
                    assign_math_family_font(
                        stores,
                        MathFontSize::from(family.size),
                        family.family,
                        *font,
                        *global,
                    )
                },
            )?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::EndOfInput => Ok(ReplayStep::EndOfInput),
        ColdOperation::End {
            dump,
            incomplete_conditions: _,
        } => {
            // TeX82 §1054 has accepted `its_all_over`; the page-builder-owned
            // replay fence must not enter terminal or INITEX format state.
            stores.finish_end_job();
            // §1335's final_cleanup tail -- closing every still-open paren,
            // reporting `incomplete_conditions`, the "(see the transcript
            // file..." note, and this same `dump` flag's
            // `(\dump is performed only by INITEX)` note, in that exact
            // order -- runs in `MainControl::end_of_job_final_cleanup`
            // once this returns: the paren close needs `self`'s job-framing
            // state, which this free function does not have, and tex.web
            // orders it first. `incomplete_conditions` is discarded here
            // rather than used, because the caller re-derives it from the
            // `ColdOperation::End` it matched before moving `scanned` into this
            // call (see `apply_operation`).
            //
            // TeX82 §1335's INITEX tail releases `last_glue` before
            // `store_fmt_file`; e-TeX 2.6's [45.999] change may meanwhile
            // have retained top-of-page glue, kerns, and penalties in
            // `page_discards`, which are deliberately absent from the
            // format. `its_all_over` (§1054) already proved that the page and
            // contribution lists contain no live material. Normalize the
            // remaining page-builder scalars while preserving both e-TeX
            // discard lists, so the host-side format encoder still rejects
            // genuine page material instead of mistaking `last_penalty` or
            // `last_node_type` for it.
            if *dump && self.initex && crate::page_output::job_is_all_over(stores) {
                stores.start_new_page();
            }
            // TeX82 §1378 closes every still-open numbered output file after
            // `final_cleanup`. The two normalized fallback selectors are not
            // file slots (§1342), so the state boundary exposes only 0..15
            // here. `close_out` preserves §1378's `if write_open[k]` guard:
            // never-opened and already-closed slots produce no close effect.
            // This runs here, synchronously with `\end`/`\dump` applying,
            // rather than in the driver-facing §1333 `finish_job` that prints
            // §642's DVI report: it is a `World` state effect, not a print,
            // and it has already happened by the time a driver can call
            // `finish_job` (which only runs after this step has already
            // returned), so its position here can't reorder anything
            // `finish_job` prints. Leaving it here also keeps it exactly
            // where `effects::tests::
            // output_stream_final_cleanup_closes_only_live_numbered_files`
            // already observes it, synchronous with the terminating step.
            for raw in 0..tex_state::world::STREAM_SLOT_COUNT as u8 {
                stores.close_output_stream(StreamSlot::new(raw));
            }
            Ok(ReplayStep::End)
        }
        operation @ (ColdOperation::Count { .. }
        | ColdOperation::Dimen { .. }
        | ColdOperation::IntParam { .. }
        | ColdOperation::DimenParam { .. }
        | ColdOperation::GlueParam { .. }) => {
            let receipt = commit_scalar_assignment(
                operation,
                self.command.profile(),
                stores,
                diagnostic_effects,
            )
            .expect("scalar assignment arms commit through the scalar committer");
            self.retain_assignment_receipt(receipt);
            Ok(ReplayStep::Continue)
        }
        ColdOperation::BoxDimensionAssignment {
            index,
            dimension,
            value,
            global,
        } => {
            // `Universe::set_box_dimension{,_global}` share one body: TeX82
            // §1055's `alter_box_dimen` mutates the visible box node
            // directly rather than through the save stack, so the assignment
            // prefix does not change which binding level is affected.
            let _ = global;
            AssignmentCommitter::new(stores, diagnostic_effects).unscoped(None, |stores| {
                assign_box_dimension(stores, *index, *dimension, *value)
            });
            Ok(ReplayStep::Continue)
        }
        ColdOperation::Skip {
            index,
            value,
            source_identity,
            source_register,
            global,
        } => {
            self.assign_glue_register(
                false,
                *index,
                *value,
                *source_identity,
                *source_register,
                *global,
                stores,
                diagnostic_effects,
            );
            Ok(ReplayStep::Continue)
        }
        ColdOperation::Muskip {
            index,
            value,
            source_identity,
            source_register,
            global,
        } => {
            self.assign_glue_register(
                true,
                *index,
                *value,
                *source_identity,
                *source_register,
                *global,
                stores,
                diagnostic_effects,
            );
            Ok(ReplayStep::Continue)
        }
        ColdOperation::HorizontalSkip {
            value,
            shared_zero_glue,
        } => {
            if matches!(
                self.modes.current_mode(),
                Mode::Vertical | Mode::InternalVertical
            ) {
                start_paragraph(
                    &mut self.command,
                    &mut self.modes,
                    stores,
                    diagnostic_effects,
                    true,
                )?;
            }
            crate::box_runtime::flush_pending_hchars_with_fuel(
                &mut self.modes,
                stores,
                diagnostic_effects,
                self.fuel.fuel_mut(),
            )?;
            self.modes.current_list_mutation().push(
                stores,
                Node::Glue {
                    spec: *value,
                    kind: GlueKind::Normal,
                    origin: if *shared_zero_glue {
                        tex_state::node::GlueSpecOrigin::SharedZero
                    } else {
                        tex_state::node::GlueSpecOrigin::Owned
                    },
                    leader: None,
                },
            );
            Ok(ReplayStep::Continue)
        }
        ColdOperation::Kern { amount } => {
            // TeX82 §1057's `any_mode(kern),mmode+mkern: append_kern`
            // (§1061: `tail_append(new_kern(cur_val)); subtype(tail):=s`).
            // Unlike `\hskip` (§1090's `head_for_vmode`, which is genuinely
            // `vmode+hskip`-listed), `\kern` has no mode-specific dispatch
            // entry at all -- it is legal in every mode and appends directly,
            // with no paragraph start and no page-builder call. The outer
            // vertical list is represented by the page contribution queue,
            // so it still uses the shared contribution splice (contrast
            // `\penalty`, §1103, which also calls `build_page` there).
            crate::box_runtime::flush_pending_hchars_with_fuel(
                &mut self.modes,
                stores,
                diagnostic_effects,
                self.fuel.fuel_mut(),
            )?;
            crate::vertical::append_vertical_contribution(
                &mut self.modes,
                stores,
                Node::Kern {
                    amount: *amount,
                    kind: KernKind::Explicit,
                },
            );
            Ok(ReplayStep::Continue)
        }
        ColdOperation::Penalty { amount } => {
            // TeX82 §1103's `append_penalty`: `tail_append(new_penalty(cur_val))`
            // in whichever list is current, then `if mode=vmode then
            // build_page` -- i.e. only in *outer* vertical mode, not internal
            // vertical mode, matching `append_vertical_contribution`'s own
            // `is_outer_vertical` gate and (unlike `\vskip`'s `append_glue`,
            // §1057) always followed by a page-builder call in that case.
            crate::box_runtime::flush_pending_hchars_with_fuel(
                &mut self.modes,
                stores,
                diagnostic_effects,
                self.fuel.fuel_mut(),
            )?;
            crate::vertical::append_vertical_contribution(&mut self.modes, stores, Node::Penalty(*amount));
            crate::vertical::build_page_if_outer_vertical(
                &self.modes,
                stores,
                diagnostic_effects,
                &mut self.command,
            )?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::DeleteLast { primitive, context } => {
            let state = &self.command;
            crate::box_runtime::execute_delete_last(
                *primitive,
                |stores| {
                    state
                        .render_diagnostic_context(*context, stores)
                        .map_err(|_| ExecError::Command(tex_command::CommandError::StaleDelivery))
                },
                &mut self.modes,
                stores,
                diagnostic_effects,
                self.fuel.fuel_mut(),
            )?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::SetInteractionMode(primitive) => {
            let mode = match primitive {
                UnexpandablePrimitive::BatchMode => tex_state::InteractionMode::Batch,
                UnexpandablePrimitive::NonstopMode => tex_state::InteractionMode::Nonstop,
                UnexpandablePrimitive::ScrollMode => tex_state::InteractionMode::Scroll,
                UnexpandablePrimitive::ErrorStopMode => tex_state::InteractionMode::ErrorStop,
                _ => unreachable!("only the four interaction-mode primitives are scanned"),
            };
            // TeX82 §1264's `new_interaction`: `print_ln` under the *old*
            // interaction mode's selector, unconditionally, before
            // `interaction:=cur_chr` takes effect. Skipping it left whichever
            // channel's column tracking stale until something else happened
            // to force a newline later -- invisible while every diagnostic
            // wrote both channels in lockstep, but a real divergence once
            // `\tracingonline<=0` redirects one channel alone (`umber2-
            // alfh.9`): the terminal's stale column then forces an extra,
            // unwanted newline into the log too, the first time anything
            // prints through the restored `term_and_log` selector.
            AssignmentCommitter::new(stores, diagnostic_effects).unscoped(None, |stores| {
                stores.printer().print_ln();
                stores.set_interaction_mode(mode);
            });
            Ok(ReplayStep::Continue)
        }
        ColdOperation::SetInteractionModeValue { value, context } => {
            let mode = match value {
                0 => tex_state::InteractionMode::Batch,
                1 => tex_state::InteractionMode::Nonstop,
                2 => tex_state::InteractionMode::Scroll,
                3 => tex_state::InteractionMode::ErrorStop,
                value => {
                    let context = render_diagnostic_context(&self.command, stores, *context)?;
                    crate::diagnostics::report_bad_interaction_mode_with_context(
                        stores,
                        diagnostic_effects,
                        *value,
                        context,
                    )?;
                    return Ok(ReplayStep::Continue);
                }
            };
            // See the sibling `SetInteractionMode` arm's comment.
            AssignmentCommitter::new(stores, diagnostic_effects).unscoped(None, |stores| {
                stores.printer().print_ln();
                stores.set_interaction_mode(mode);
            });
            Ok(ReplayStep::Continue)
        }
        ColdOperation::ItalicCorrection => {
            match self.modes.current_mode() {
                Mode::Horizontal | Mode::RestrictedHorizontal => {
                    crate::box_runtime::append_italic_correction_with_fuel(
                        &mut self.modes,
                        stores,
                        diagnostic_effects,
                        self.fuel.fuel_mut(),
                    )?;
                }
                Mode::Math | Mode::DisplayMath => {
                    // TeX82 §1112: `mmode+ital_corr: tail_append(new_kern(0));`
                    // -- `new_kern`'s default subtype (`normal`) is never
                    // overridden here (unlike hmode's italic-correction kern,
                    // or an explicit `\kern`), so it must not become a legal
                    // kern-then-glue line-break point.
                    self.modes.current_list_mutation().push(
                        stores,
                        Node::Kern {
                            amount: Scaled::from_raw(0),
                            kind: KernKind::Font,
                        },
                    );
                }
                Mode::Vertical | Mode::InternalVertical => {
                    unreachable!("vertical \\/ is scanned as IllegalItalicCorrection")
                }
            }
            Ok(ReplayStep::Continue)
        }
        ColdOperation::IllegalItalicCorrection { token } => {
            let context = self.command.output_open_context(stores);
            crate::diagnostics::report_illegal_case_with_context(
                stores,
                diagnostic_effects,
                *token,
                self.modes.current_mode(),
                Some(context),
            )?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::IllegalMacroParameter { token } => {
            let context = self.command.output_open_context(stores);
            crate::diagnostics::report_illegal_case_with_context(
                stores,
                diagnostic_effects,
                *token,
                self.modes.current_mode(),
                Some(context),
            )?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::ExtraEndCsName => {
            // TeX82 §1135's `cs_error`.
            let context = self.command.output_open_context(stores);
            report_escaped_error(
                stores,
                diagnostic_effects,
                "Extra ",
                "endcsname",
                "",
                &["I'm ignoring this, since I wasn't doing a \\csname."],
                context,
            )?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::NoBoundary { suppress_right } => {
            if *suppress_right {
                crate::box_runtime::flush_pending_hchars_without_right_boundary(
                    &mut self.modes,
                    stores,
                    diagnostic_effects,
                    self.fuel.fuel_mut(),
                )?;
            }
            Ok(ReplayStep::Continue)
        }
        ColdOperation::NonScript => {
            // TeX82 §1171: a zero glue with the `cond_math_glue` subtype.
            self.modes.current_list_mutation().push(
                stores,
                Node::Glue {
                    origin: tex_state::node::GlueSpecOrigin::SharedZero,
                    spec: GlueSpec::ZERO,
                    kind: GlueKind::NonScript,
                    leader: None,
                },
            );
            Ok(ReplayStep::Continue)
        }
        ColdOperation::CharacterCode {
            value,
            origin,
            suppress_left_boundary,
        } => {
            let ch = u32::try_from(*value).ok().and_then(char::from_u32).ok_or(
                ExecError::InvalidCode {
                    context: "\\char",
                    value: *value,
                },
            )?;
            if matches!(self.modes.current_mode(), Mode::Math | Mode::DisplayMath) {
                // TeX82 `main_control`'s `mmode+char_num` (§1154) scans the
                // character number and then calls `set_math_char` (§1155)
                // with its `math_code`, exactly like the sibling
                // `mmode+letter`/`mmode+other_char`/`mmode+char_given` cases:
                // it appends a math-char noad and never begins or continues
                // a horizontal list from math mode.
                self.set_math_char(ch, *origin, stores, diagnostic_effects)?;
                return Ok(ReplayStep::Continue);
            }
            if matches!(
                self.modes.current_mode(),
                Mode::Vertical | Mode::InternalVertical
            ) {
                start_paragraph(
                    &mut self.command,
                    &mut self.modes,
                    stores,
                    diagnostic_effects,
                    true,
                )?;
            }
            self.modes
                .current_list_mutation()
                .set_no_boundary(*suppress_left_boundary);
            crate::box_runtime::append_character_with_fuel(
                &mut self.modes,
                stores,
                diagnostic_effects,
                ch,
                *origin,
                self.command.profile() == CommandProfile::ETEX26,
                self.fuel.fuel_mut(),
            )?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::ControlSpace => {
            match self.modes.current_mode() {
                Mode::Math | Mode::DisplayMath => {
                    // TeX82 §1030's `mmode+ex_space: goto append_normal_space`
                    // (§1041) appends real interword glue in math mode, unlike
                    // an ordinary `mmode+spacer`, which §1045 makes a no-op.
                    let spec = crate::box_runtime::control_space_glue_spec(stores);
                    self.modes.current_list_mutation().push(
                        stores,
                        Node::Glue {
                            origin: tex_state::node::GlueSpecOrigin::Owned,
                            spec,
                            kind: GlueKind::Normal,
                            leader: None,
                        },
                    );
                }
                Mode::Vertical | Mode::InternalVertical => {
                    start_paragraph(
                        &mut self.command,
                        &mut self.modes,
                        stores,
                        diagnostic_effects,
                        true,
                    )?;
                    crate::box_runtime::append_control_space_with_fuel(
                        &mut self.modes,
                        stores,
                        diagnostic_effects,
                        self.fuel.fuel_mut(),
                    )?;
                }
                _ => {
                    crate::box_runtime::append_control_space_with_fuel(
                        &mut self.modes,
                        stores,
                        diagnostic_effects,
                        self.fuel.fuel_mut(),
                    )?;
                }
            }
            Ok(ReplayStep::Continue)
        }
        ColdOperation::PrevDepth { value } => {
            debug_assert!(matches!(
                self.modes.current_mode(),
                Mode::Vertical | Mode::InternalVertical
            ));
            AssignmentCommitter::new(stores, diagnostic_effects).unscoped(None, |_| {
                self.modes.current_list_mutation().set_prev_depth(*value)
            });
            Ok(ReplayStep::Continue)
        }
        ColdOperation::IllegalPrevDepth { token } => {
            let context = self.command.output_open_context(stores);
            crate::diagnostics::report_illegal_case_with_context(
                stores,
                diagnostic_effects,
                *token,
                self.modes.current_mode(),
                Some(context),
            )?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::SpaceFactor { value } => {
            debug_assert!(matches!(
                self.modes.current_mode(),
                Mode::Horizontal | Mode::RestrictedHorizontal
            ));
            // TeX82 §1243's `alter_aux`: `if (cur_val<=0)or(cur_val>32767)
            // then int_error(cur_val) else space_factor:=cur_val` -- an
            // out-of-range value is diagnosed and left unchanged rather than
            // clamped.
            if (1..=32767).contains(value) {
                AssignmentCommitter::new(stores, diagnostic_effects).unscoped(None, |_| {
                    self.modes.current_list_mutation().set_space_factor(*value);
                });
            } else {
                // §91's `int_error` appends ` (value)` to the message before
                // §82 completes the report, so the value is not part of the
                // `print_err` text.
                let context = self.command.output_open_context(stores);
                let mut report = stores.print_err("Bad space factor");
                report
                    .help(&["I allow only values in the range 1..32767 here."])
                    .context(context);
                report
                    .int_error(*value)
                    .defer_recovery(diagnostic_effects)?;
            }
            Ok(ReplayStep::Continue)
        }
        ColdOperation::IllegalSpaceFactor { token } => {
            let context = self.command.output_open_context(stores);
            crate::diagnostics::report_illegal_case_with_context(
                stores,
                diagnostic_effects,
                *token,
                self.modes.current_mode(),
                Some(context),
            )?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::PrevGraf { value } => {
            // TeX82 §1244's `alter_prev_graf`: `\prevgraf` is `any_mode` (it
            // walks the mode nest up to its nearest enclosing vertical level
            // rather than checking the current mode), unlike `\spacefactor`/
            // `\prevdepth`'s §1243 `report_illegal_case`.
            if *value < 0 {
                let context = self.command.output_open_context(stores);
                let mut report = stores.print_err("Bad ");
                report
                    .print_esc("prevgraf")
                    .help(&["I allow only nonnegative values here."])
                    .context(context);
                report
                    .int_error(*value)
                    .defer_recovery(diagnostic_effects)?;
            } else {
                AssignmentCommitter::new(stores, diagnostic_effects).unscoped(None, |_| {
                    self.modes.set_enclosing_vertical_prev_graf(*value);
                });
            }
            Ok(ReplayStep::Continue)
        }
        ColdOperation::PageDimension { dimension, value } => {
            // TeX82 §1245's `alter_page_so_far`: a direct
            // `page_so_far[c]:=cur_val` store with no mode check, no
            // diagnostic, and no save-stack entry (§1242: "these definitions
            // are always global"). The page builder reads the same slots.
            AssignmentCommitter::new(stores, diagnostic_effects)
                .unscoped(None, |stores| stores.set_page_dimension(*dimension, *value));
            Ok(ReplayStep::Continue)
        }
        ColdOperation::PageInteger { integer, value } => {
            // TeX82 §1246's `alter_integer`, scoped exactly like
            // `alter_page_so_far` above. `\deadcycles` in particular is what
            // §1024's output-routine loop guard compares against
            // `\maxdeadcycles`, so a wrong value here is only visible once a
            // page ships.
            AssignmentCommitter::new(stores, diagnostic_effects)
                .unscoped(None, |stores| stores.set_page_integer(*integer, *value));
            Ok(ReplayStep::Continue)
        }
        ColdOperation::FixedHorizontalGlue { primitive } => {
            if matches!(
                self.modes.current_mode(),
                Mode::Vertical | Mode::InternalVertical
            ) {
                start_paragraph(
                    &mut self.command,
                    &mut self.modes,
                    stores,
                    diagnostic_effects,
                    true,
                )?;
            }
            crate::box_runtime::flush_pending_hchars_with_fuel(
                &mut self.modes,
                stores,
                diagnostic_effects,
                self.fuel.fuel_mut(),
            )?;
            self.modes.current_list_mutation().push(
                stores,
                Node::Glue {
                    origin: tex_state::node::GlueSpecOrigin::Owned,
                    spec: crate::box_runtime::fixed_infinite_glue(*primitive),
                    kind: GlueKind::Normal,
                    leader: None,
                },
            );
            Ok(ReplayStep::Continue)
        }
        ColdOperation::VerticalSkip {
            value,
            shared_zero_glue,
        } => {
            // TeX82 §1054's `vmode+vskip: append_glue` (§1057): unlike
            // `\hskip` in vertical mode, `\vskip` never starts a paragraph --
            // the scan side (`scan_command`) only produces this step when the
            // mode is already `Vertical` or `InternalVertical`. §1057 also
            // notes `append_glue` deliberately never calls `build_page`
            // itself ("it is used in at least one place where that would be
            // a mistake"), unlike `append_penalty` (§1103); no page build
            // follows here.
            crate::box_runtime::append_node_to_current_list(
                &mut self.modes,
                stores,
                diagnostic_effects,
                Node::Glue {
                    spec: *value,
                    kind: GlueKind::Normal,
                    origin: if *shared_zero_glue {
                        tex_state::node::GlueSpecOrigin::SharedZero
                    } else {
                        tex_state::node::GlueSpecOrigin::Owned
                    },
                    leader: None,
                },
                self.fuel.fuel_mut(),
            )?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::FixedVerticalGlue { primitive } => {
            // See `ColdOperation::VerticalSkip` above: same §1054/§1057
            // `append_glue`, no paragraph start, no page build.
            let spec = crate::box_runtime::fixed_infinite_glue(*primitive);
            crate::box_runtime::append_node_to_current_list(
                &mut self.modes,
                stores,
                diagnostic_effects,
                Node::Glue {
                    origin: tex_state::node::GlueSpecOrigin::Owned,
                    spec,
                    kind: GlueKind::Normal,
                    leader: None,
                },
                self.fuel.fuel_mut(),
            )?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::ParagraphIndent { indent } => {
            // TeX82 §1090 routes only `vmode+start_par` to §1091 `new_graf`,
            // the single site that pushes `\everypar`. §1092 routes both
            // `hmode+start_par` and `mmode+start_par` to §1093
            // `indent_in_hmode`, which appends the paragraph-indent box (as
            // an ordinary `sub_box` noad in math mode) without beginning a
            // paragraph -- so an `\indent` inside a paragraph already under
            // way must not replay `\everypar` a second time.
            if matches!(
                self.modes.current_mode(),
                Mode::Vertical | Mode::InternalVertical
            ) {
                start_paragraph(
                    &mut self.command,
                    &mut self.modes,
                    stores,
                    diagnostic_effects,
                    *indent,
                )?;
            } else {
                crate::box_runtime::indent_in_hmode(
                    &mut self.modes,
                    stores,
                    diagnostic_effects,
                    *indent,
                    self.fuel.fuel_mut(),
                )?;
            }
            Ok(ReplayStep::Continue)
        }
        ColdOperation::ParagraphShape { lines, global } => {
            // TeX82 §1214's "Adjust for the setting of `\globaldefs`" runs
            // unconditionally before `prefixed_command`'s `case cur_cmd of
            // @<Assignments@> endcases`, so it applies uniformly to all
            // thirty assignment forms §1210 dispatches -- `set_shape`
            // (§1248's `define(par_shape_loc,shape_ref,p)`) among them,
            // since `\parshape` is an ordinary `eqtb` entry that `define`
            // scopes through the save stack. This was the third canonical
            // apply arm (after `\def`/`\edef`/`\gdef`/`\xdef` and
            // `\let`/`\futurelet`) that passed the raw `\global` prefix bit
            // straight through and silently ignored a nonzero
            // `\globaldefs`; it was missed by both earlier sweeps because
            // `set_shape` belongs to neither definition family.
            AssignmentCommitter::new(stores, diagnostic_effects).unscoped(None, |stores| {
                stores
                    .assign_paragraph_shape(lines, assignment_scope(*global))
                    .expect("paragraph shape fits admitted durable storage")
            });
            Ok(ReplayStep::Continue)
        }
        ColdOperation::PenaltyArray {
            kind,
            values,
            global,
        } => {
            // e-TeX 2.6 change [49.1248] commits every selector through
            // `define(q, shape_ref, p)`, so this uses the same save-stack and
            // `\globaldefs`-adjusted scope bit as TeX82 §1214/§1248.
            let record = MutationRecord {
                target: MutationTarget::Register,
                key: ObservationValue::Name(format!(
                    "toks:{}",
                    match kind {
                        PenaltyArrayKind::InterLine => 256,
                        PenaltyArrayKind::Club => 257,
                        PenaltyArrayKind::Widow => 258,
                        PenaltyArrayKind::DisplayWidow => 259,
                    }
                )),
                value: ObservationValue::Tokens(Vec::new()),
                global: *global,
            };
            let receipt = AssignmentCommitter::new(stores, diagnostic_effects)
                .unscoped_with_effects(Some(record), |stores, diagnostic_effects| {
                    let old = stores.penalty_array(*kind);
                    stores
                        .assign_penalty_array(*kind, values, assignment_scope(*global))
                        .expect("penalty array fits admitted durable storage");
                    assignment_tracing::trace_penalty_array(
                        stores,
                        diagnostic_effects,
                        *kind,
                        *global,
                        &old,
                        values,
                    );
                });
            self.retain_assignment_receipt(receipt);
            Ok(ReplayStep::Continue)
        }
        ColdOperation::Toks {
            index,
            tokens,
            source,
            global,
        } => {
            let durable = match (source.as_ref(), tokens.as_deref()) {
                (Some(source), _) => Some(source.clone()),
                (None, Some(words)) => Some(stores.allocate_token_list(words).map_err(|_| {
                    ExecError::MissingToken {
                        context: "token register allocation",
                    }
                })?),
                (None, None) => None,
            };
            let observed = ObservationValue::Tokens(
                durable
                    .as_ref()
                    .map(|new| {
                        stores
                            .token_list(new.clone())
                            .iter()
                            .map(|word| observed_macro_token(word.semantic_token(), stores))
                            .collect()
                    })
                    .unwrap_or_default(),
            );
            let receipt = AssignmentCommitter::new(stores, diagnostic_effects)
                .toks(*index, durable, observed, *global);
            self.retain_assignment_receipt(receipt);
            Ok(ReplayStep::Continue)
        }
        ColdOperation::TokParam {
            index,
            tokens,
            source,
            global,
        } => {
            let durable = match (source.as_ref(), tokens.as_deref()) {
                (Some(source), _) => Some(source.clone()),
                (None, Some(words)) => Some(stores.allocate_token_list(words).map_err(|_| {
                    ExecError::MissingToken {
                        context: "token parameter allocation",
                    }
                })?),
                (None, None) => None,
            };
            let observed = ObservationValue::Tokens(
                durable
                    .as_ref()
                    .map(|tokens| {
                        stores
                            .token_list(tokens.clone())
                            .iter()
                            .map(|word| observed_macro_token(word.semantic_token(), stores))
                            .collect()
                    })
                    .unwrap_or_default(),
            );
            let key = parameter_mutation_key_for_dialect(
                self.command.profile().dialect(),
                ParameterClass::Token,
                *index,
            );
            let receipt = AssignmentCommitter::new(stores, diagnostic_effects)
                .token_parameter(*index, durable, observed, key, *global);
            self.retain_assignment_receipt(receipt);
            Ok(ReplayStep::Continue)
        }
        ColdOperation::PdfFontCode {
            table,
            font,
            character,
            value,
        } => {
            let record = MutationRecord {
                target: MutationTarget::Register,
                key: ObservationValue::Name(format!("{table:?}:{}:{character}", font.raw())),
                value: ObservationValue::Integer(i64::from(*value)),
                global: true,
            };
            let receipt = AssignmentCommitter::new(stores, diagnostic_effects)
                .unscoped(Some(record), |stores| {
                    stores.set_pdf_font_code(*table, *font, *character, *value)
                });
            self.retain_assignment_receipt(receipt);
            Ok(ReplayStep::Continue)
        }
        ColdOperation::PdfNoLigatures { font } => {
            let record = MutationRecord {
                target: MutationTarget::Register,
                key: ObservationValue::Name("pdf_no_ligatures".into()),
                value: ObservationValue::Name(font.raw().to_string()),
                global: true,
            };
            let receipt = AssignmentCommitter::new(stores, diagnostic_effects)
                .unscoped(Some(record), |stores| {
                    stores.disable_pdf_font_ligatures(*font)
                });
            self.retain_assignment_receipt(receipt);
            Ok(ReplayStep::Continue)
        }
        ColdOperation::CodeTable {
            primitive,
            character,
            value,
            global,
        } => {
            crate::box_runtime::flush_pending_hchars_with_fuel(
                &mut self.modes,
                stores,
                diagnostic_effects,
                self.fuel.fuel_mut(),
            )?;
            // TeX82 §§1230--1234's `def_code` reports an invalid table
            // value after scanning it, substitutes zero, and commits the
            // assignment. In particular, this is not an operation failure:
            // rolling the command snapshot back would reread the operand and
            // lose ownership of the following input.
            let value = recover_code_table_value(*primitive, *value, stores, &self.command, diagnostic_effects)?;
            match primitive {
                UnexpandablePrimitive::CatCode => {
                    let catcode = match value {
                        0 => Catcode::Escape,
                        1 => Catcode::BeginGroup,
                        2 => Catcode::EndGroup,
                        3 => Catcode::MathShift,
                        4 => Catcode::AlignmentTab,
                        5 => Catcode::EndLine,
                        6 => Catcode::Parameter,
                        7 => Catcode::Superscript,
                        8 => Catcode::Subscript,
                        9 => Catcode::Ignored,
                        10 => Catcode::Space,
                        11 => Catcode::Letter,
                        12 => Catcode::Other,
                        13 => Catcode::Active,
                        14 => Catcode::Comment,
                        15 => Catcode::Invalid,
                        _ => {
                            return Err(ExecError::InvalidCode {
                                context: "\\catcode",
                                value,
                            });
                        }
                    };
                    let old = stores.catcode(*character);
                    let committed = AssignmentCommitter::new(stores, diagnostic_effects)
                        .direct_scoped_word(
                            old,
                            catcode,
                            *global,
                            |stores, global| {
                                stores
                                    .assign_code(
                                        tex_state::env::CodeTableKind::Catcode,
                                        *character,
                                        i64::from(catcode as u8),
                                        assignment_scope(global),
                                    )
                                    .expect("catcode target belongs to the admitted generation");
                            },
                            |stores, diagnostic_effects, _| {
                                assignment_tracing::trace_code(
                                    stores,
                                    diagnostic_effects,
                                    "catcode",
                                    *character,
                                    *global,
                                    old as i32,
                                    catcode as i32,
                                )
                            },
                        );
                    if committed && self.observes_mutations() {
                        let record = MutationRecord {
                            target: MutationTarget::Catcode,
                            key: ObservationValue::Character(u32::from(*character)),
                            value: ObservationValue::Name(
                                tex_command::canonical_names::catcode_assignment_name(i64::from(
                                    value,
                                ))
                                .expect("validated category code")
                                .into(),
                            ),
                            global: *global,
                        };
                        self.retain_assignment_receipt(
                            crate::assignments::committer::MutationReceipt::observed(record),
                        );
                    }
                }
                UnexpandablePrimitive::LcCode => {
                    let value = u32::try_from(value).map_err(|_| ExecError::InvalidCode {
                        context: "\\lccode",
                        value,
                    })? as LcCode;
                    let old = stores.lccode(*character);
                    let record = code_table_mutation("lccode", *character, value as i64, *global);
                    let receipt = AssignmentCommitter::new(stores, diagnostic_effects)
                        .scoped_word(
                            old,
                            value,
                            *global,
                            record,
                            |stores, global| {
                                stores
                                    .assign_code(
                                        tex_state::env::CodeTableKind::Lccode,
                                        *character,
                                        i64::from(value),
                                        assignment_scope(global),
                                    )
                                    .expect("lccode target belongs to admitted state")
                            },
                            |stores, diagnostic_effects, _| {
                                assignment_tracing::trace_code(
                                    stores,
                                    diagnostic_effects,
                                    "lccode",
                                    *character,
                                    *global,
                                    old as i32,
                                    value as i32,
                                )
                            },
                        );
                    self.retain_assignment_receipt(receipt);
                }
                UnexpandablePrimitive::UcCode => {
                    let value = checked_character_code(value, "\\uccode")? as UcCode;
                    let old = stores.uccode(*character);
                    let record = code_table_mutation("uccode", *character, value as i64, *global);
                    let receipt = AssignmentCommitter::new(stores, diagnostic_effects)
                        .scoped_word(
                            old,
                            value,
                            *global,
                            record,
                            |stores, global| {
                                stores
                                    .assign_code(
                                        tex_state::env::CodeTableKind::Uccode,
                                        *character,
                                        i64::from(value),
                                        assignment_scope(global),
                                    )
                                    .expect("uccode target belongs to admitted state")
                            },
                            |stores, diagnostic_effects, _| {
                                assignment_tracing::trace_code(
                                    stores,
                                    diagnostic_effects,
                                    "uccode",
                                    *character,
                                    *global,
                                    old as i32,
                                    value as i32,
                                )
                            },
                        );
                    self.retain_assignment_receipt(receipt);
                }
                UnexpandablePrimitive::SfCode => {
                    let value = u16::try_from(value)
                        .ok()
                        .filter(|value| *value <= 32_767)
                        .ok_or(ExecError::InvalidCode {
                            context: "\\sfcode",
                            value,
                        })? as SfCode;
                    let old = stores.sfcode(*character);
                    let record =
                        code_table_mutation("sfcode", *character, i64::from(value), *global);
                    let receipt = AssignmentCommitter::new(stores, diagnostic_effects)
                        .scoped_word(
                            old,
                            value,
                            *global,
                            record,
                            |stores, global| {
                                stores
                                    .assign_code(
                                        tex_state::env::CodeTableKind::Sfcode,
                                        *character,
                                        i64::from(value),
                                        assignment_scope(global),
                                    )
                                    .expect("sfcode target belongs to admitted state")
                            },
                            |stores, diagnostic_effects, _| {
                                assignment_tracing::trace_code(
                                    stores,
                                    diagnostic_effects,
                                    "sfcode",
                                    *character,
                                    *global,
                                    i32::from(old),
                                    i32::from(value),
                                )
                            },
                        );
                    self.retain_assignment_receipt(receipt);
                }
                UnexpandablePrimitive::MathCode => {
                    let value = u32::try_from(value)
                        .ok()
                        .filter(|value| *value <= 32_768)
                        .ok_or(ExecError::InvalidCode {
                            context: "\\mathcode",
                            value,
                        })? as MathCode;
                    let old = stores.mathcode(*character);
                    let record = code_table_mutation("mathcode", *character, value as i64, *global);
                    let receipt = AssignmentCommitter::new(stores, diagnostic_effects)
                        .scoped_word(
                            old,
                            value,
                            *global,
                            record,
                            |stores, global| {
                                stores
                                    .assign_code(
                                        tex_state::env::CodeTableKind::Mathcode,
                                        *character,
                                        i64::from(value),
                                        assignment_scope(global),
                                    )
                                    .expect("mathcode target belongs to admitted state")
                            },
                            |stores, diagnostic_effects, _| {
                                assignment_tracing::trace_code(
                                    stores,
                                    diagnostic_effects,
                                    "mathcode",
                                    *character,
                                    *global,
                                    old as i32,
                                    value as i32,
                                )
                            },
                        );
                    self.retain_assignment_receipt(receipt);
                }
                UnexpandablePrimitive::DelCode => {
                    let value = (-1..=0xFF_FFFF)
                        .contains(&value)
                        .then_some(value as DelCode)
                        .ok_or(ExecError::InvalidCode {
                            context: "\\delcode",
                            value,
                        })?;
                    let old = stores.delcode(*character);
                    let record =
                        code_table_mutation("delcode", *character, i64::from(value), *global);
                    let receipt = AssignmentCommitter::new(stores, diagnostic_effects)
                        .scoped_word(
                            old,
                            value,
                            *global,
                            record,
                            |stores, global| {
                                stores
                                    .assign_code(
                                        tex_state::env::CodeTableKind::Delcode,
                                        *character,
                                        i64::from(value),
                                        assignment_scope(global),
                                    )
                                    .expect("delcode target belongs to admitted state")
                            },
                            |stores, diagnostic_effects, _| {
                                assignment_tracing::trace_code(
                                    stores,
                                    diagnostic_effects,
                                    "delcode",
                                    *character,
                                    *global,
                                    old,
                                    value,
                                )
                            },
                        );
                    self.retain_assignment_receipt(receipt);
                }
                _ => unreachable!("only code-table primitives are scanned"),
            }
            Ok(ReplayStep::Continue)
        }
        ColdOperation::FontSelect {
            font,
            _selector: _,
            global,
        } => {
            AssignmentCommitter::new(stores, diagnostic_effects).unscoped(None, |stores| {
                stores
                    .assign_current_font(*font, assignment_scope(*global))
                    .expect("current font belongs to admitted state")
            });
            Ok(ReplayStep::Continue)
        }
        ColdOperation::FontDefinition { request, global } => {
            // TeX82 §1257 records `font_id_text(f):=t` at `common_ending`,
            // including the `f=null_font` recovery path. Active targets use
            // the synthesized string `FONT<char>` rather than their bare
            // control-sequence text.
            let identifier = font_identifier_for_definition(stores, request.target);
            let observe_font_definition = self.command.profile().capabilities().supports_etex();
            // TeX82 §1258/§1259 report an illegal `at`/`scaled` size and
            // continue with the replaced value; §1257 then loads the font
            // normally. The replacement is the scanner's, the report this
            // seam's.
            if let Some(recovery) = &request.size_recovery {
                report_font_size_recovery(stores, diagnostic_effects, recovery)?;
            }
            let bind_null_font =
                |stores: &mut tex_state::Universe,
                 diagnostic_effects: &mut DiagnosticEffects| {
                    let record = font_definition_mutation(
                        stores,
                        request.target,
                        *global,
                        observe_font_definition,
                    );
                    AssignmentCommitter::new(stores, diagnostic_effects).unscoped(
                        record,
                        |stores| {
                            stores
                                .assign_resolved_meaning(
                                    request.target,
                                    tex_state::meaning::ResolvedMeaning::Static(Meaning::Font(
                                        tex_state::font::NULL_FONT,
                                    )),
                                    assignment_scope(*global),
                                )
                                .expect("font selector belongs to admitted state");
                            stores
                                .set_font_identifier_symbol(tex_state::font::NULL_FONT, identifier);
                        },
                    )
                };
            let resource = font_resource.expect("font resource is resolved before application");
            if matches!(resource, FontResource::Unavailable) {
                // TeX.web §§1257/561 diagnose the failed TFM open before
                // continuing with the selector bound to `null_font`. The
                // scanner has already backed up the delimiter token, so the
                // live input context also shows the command that follows the
                // font specification.
                let selector = stores.resolve(request.target).to_owned();
                let selector_kind = stores.control_sequence_kind(request.target);
                report_font_not_loadable_with_context(
                    stores,
                    diagnostic_effects,
                    selector_kind,
                    &selector,
                    &request.name,
                    request.size,
                    if request.name.starts_with("opentype:") {
                        FontLoadFailure::MissingOpenType
                    } else {
                        FontLoadFailure::MissingTfm
                    },
                    request.error_context.clone(),
                )?;
                let receipt = bind_null_font(stores, diagnostic_effects);
                self.retain_assignment_receipt(receipt);
                return Ok(ReplayStep::Continue);
            }
            let loaded = match load_font(request, resource) {
                Ok(loaded) => loaded,
                Err(ExecError::FontParse(_)) => {
                    // TeX.web §564 treats malformed metrics exactly like the
                    // recoverable not-loadable path. The fulfilled resource
                    // remains retained by the host; only this definition is
                    // replaced by nullfont with its requested assignment scope.
                    let selector = stores.resolve(request.target).to_owned();
                    let selector_kind = stores.control_sequence_kind(request.target);
                    report_font_not_loadable_with_context(
                        stores,
                        diagnostic_effects,
                        selector_kind,
                        &selector,
                        &request.name,
                        request.size,
                        FontLoadFailure::MalformedTfm,
                        request.error_context.clone(),
                    )?;
                    let receipt = bind_null_font(stores, diagnostic_effects);
                    self.retain_assignment_receipt(receipt);
                    return Ok(ReplayStep::Continue);
                }
                Err(error) => return Err(error),
            };
            let mut loaded = Some(loaded);
            let id = match stores.try_intern_font_with_identifier(&mut loaded, identifier) {
                Ok(id) => id,
                Err(_) => {
                    let selector = stores.resolve(request.target).to_owned();
                    let selector_kind = stores.control_sequence_kind(request.target);
                    report_font_capacity(
                        stores,
                        diagnostic_effects,
                        selector_kind,
                        &selector,
                        &request.name,
                        request.size,
                        request.error_context.clone(),
                    )?;
                    let receipt = bind_null_font(stores, diagnostic_effects);
                    self.retain_assignment_receipt(receipt);
                    return Ok(ReplayStep::Continue);
                }
            };
            // Web2C tex.ch [49.1260] removes TeX82 §1254's `flush_string`:
            // [29.517]'s `slow_make_string` may have returned an older pool
            // string, so flushing it would retire an unrelated allocation.
            let record =
                font_definition_mutation(stores, request.target, *global, observe_font_definition);
            let receipt = AssignmentCommitter::new(stores, diagnostic_effects).unscoped(
                record,
                |stores| {
                    stores
                        .assign_resolved_meaning(
                            request.target,
                            tex_state::meaning::ResolvedMeaning::Static(Meaning::Font(id)),
                            assignment_scope(*global),
                        )
                        .expect("font selector belongs to admitted state")
                },
            );
            self.retain_assignment_receipt(receipt);
            Ok(ReplayStep::Continue)
        }
        ColdOperation::GeneratedFontDefinition { definition, global } => {
            if definition.kind == GeneratedFontKind::Copy
                && matches!(
                    stores.font_construction(definition.source),
                    tex_fonts::FontConstruction::Letterspaced { .. }
                        | tex_fonts::FontConstruction::Expanded { .. }
                )
            {
                let reason = match stores.font_construction(definition.source) {
                    tex_fonts::FontConstruction::Expanded { .. } => "cannot copy an expanded font",
                    _ => "cannot copy a letterspaced font",
                };
                return Err(ExecError::CannotCopyFont(reason));
            }
            let id = match definition.kind {
                GeneratedFontKind::Copy => {
                    stores.try_copy_font_with_identifier(definition.source, definition.target)?
                }
                GeneratedFontKind::Letterspace => {
                    let zero_em = stores.font_parameter(definition.source, 6).raw() == 0;
                    let id = stores.try_letterspace_font_with_identifier(
                        definition.source,
                        definition.target,
                        definition.amount,
                        definition.no_ligatures,
                    )?;
                    if zero_em {
                        stores.printer().print_rendered(
                            "\npdfTeX warning (\\letterspacefont): font has zero em size (\\fontdimen6)\n",
                        );
                    }
                    id
                }
            };
            let record = font_definition_mutation(stores, definition.target, *global, true);
            let receipt = AssignmentCommitter::new(stores, diagnostic_effects).unscoped(
                record,
                |stores| {
                    stores
                        .assign_resolved_meaning(
                            definition.target,
                            tex_state::meaning::ResolvedMeaning::Static(Meaning::Font(id)),
                            assignment_scope(*global),
                        )
                        .expect("generated-font selector belongs to admitted state")
                },
            );
            self.retain_assignment_receipt(receipt);
            Ok(ReplayStep::Continue)
        }
        ColdOperation::InputStream { request, resource } => {
            match request {
                tex_command::InputStreamRequest::Open {
                    stream, file_name, ..
                } => {
                    let slot = replay_stream_slot(*stream);
                    let packed_name = file_name.packed();
                    stores.world_mut().close_in(slot);
                    if let Some(resource) = resource {
                        if let Some(record) = resource.active_world_record() {
                            stores.world_mut().open_in_record(slot, record)?;
                        } else {
                            stores
                                .world_mut()
                                .set_memory_file(&packed_name, resource.bytes().to_vec())?;
                            let content = InputReadState::read_input_file(
                                &mut stores.input_open_context(),
                                std::path::Path::new(&packed_name),
                            )?;
                            stores.world_mut().open_in_content(slot, &content)?;
                        }
                    }
                }
                tex_command::InputStreamRequest::Close { stream, .. } => {
                    stores.world_mut().close_in(replay_stream_slot(*stream));
                }
                // TeX82 §482 has already collected the list inside the
                // command core, which also reported §1225's missing-`to`
                // recovery at the point tex.web reports it; the definition is
                // all that is left.
                tex_command::InputStreamRequest::Read {
                    target,
                    global,
                    definition,
                    ..
                } => {
                    // TeX82 §1225 installs `read_toks`'s freshly allocated
                    // macro through `define(p,call,cur_val)`, so e-TeX
                    // [17.687-750] traces the same pre/post eqtb write as a
                    // `\def`, immediately after collection and before the
                    // next command is fetched.
                    let observed = ObservationValue::Tokens(observed_read_body(definition, stores));
                    let record = MutationRecord {
                        target: MutationTarget::Meaning,
                        key: ObservationValue::Name(stores.resolve(*target).to_owned()),
                        value: observed,
                        global: *global,
                    };
                    let receipt = AssignmentCommitter::new(stores, diagnostic_effects)
                        .unscoped_with_effects(Some(record), |stores, diagnostic_effects| {
                            assignment_tracing::trace_meaning_write(
                                stores,
                                diagnostic_effects,
                                Token::Cs(*target),
                                true,
                                *global,
                                |stores| {
                                    stores
                                        .assign_resolved_meaning(
                                            *target,
                                            tex_state::meaning::ResolvedMeaning::Macro {
                                                flags: MeaningFlags::EMPTY,
                                                definition: *definition,
                                            },
                                            assignment_scope(*global),
                                        )
                                        .expect(
                                            "prepared read definition belongs to admitted state",
                                        )
                                },
                            );
                        });
                    self.retain_assignment_receipt(receipt);
                }
            }
            Ok(ReplayStep::Continue)
        }
        ColdOperation::PdfXImage { request, resource } => {
            if stores.int_param(IntParam::PDF_OUTPUT) <= 0 {
                return Err(ExecError::PdfExtensionInDviMode("pdfximage"));
            }
            let source = match std::mem::replace(resource, PdfImageResource::Unavailable) {
                PdfImageResource::Available(source) => source,
                PdfImageResource::Unavailable => {
                    return Err(ExecError::PdfImageOpen {
                        name: std::mem::take(&mut request.name),
                        message: "image is unavailable".to_owned(),
                    });
                }
                PdfImageResource::Invalid(message) => {
                    return Err(ExecError::PdfImageOpen {
                        name: std::mem::take(&mut request.name),
                        message,
                    });
                }
            };
            let dimensions =
                pdf_image_dimensions(&source, request.width, request.height, request.depth);
            // pdftex.web §776 prints the `scan_image` attribute token list
            // verbatim before the image backend contributes its dictionary.
            let attributes = request
                .attr
                .as_deref()
                .map(|tokens| pdf_graphics_text(tokens, stores))
                .unwrap_or_default();
            stores
                .allocate_pdf_external_image(
                    source,
                    dimensions,
                    request.color_space_object,
                    attributes,
                )
                .map_err(|_| ExecError::PdfObjectCapacity)?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::PdfRefXImage { object } => {
            if stores.int_param(IntParam::PDF_OUTPUT) <= 0 {
                return Err(ExecError::PdfExtensionInDviMode("pdfrefximage"));
            }
            let image = u32::try_from(*object)
                .ok()
                .and_then(|raw| tex_state::PdfExternalImageId::new(raw).ok())
                .and_then(|id| stores.pdf_external_image_record(id))
                .ok_or(ExecError::PdfReferencedObjectNotFound)?;
            let dimensions = image.dimensions();
            crate::box_runtime::append_whatsit(
                &mut self.modes,
                stores,
                diagnostic_effects,
                self.fuel.fuel_mut(),
                Whatsit::PdfRefXImage {
                    object: image.id().raw(),
                    width: dimensions.width,
                    height: dimensions.height,
                    depth: dimensions.depth,
                },
            )?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::PdfSetRandomSeed { seed } => {
            stores.world_mut().set_pdf_random_seed(*seed);
            Ok(ReplayStep::Continue)
        }
        ColdOperation::PdfResetTimer => {
            stores.world_mut().reset_pdf_timer();
            Ok(ReplayStep::Continue)
        }
        ColdOperation::PdfInterwordSpace(control) => {
            if stores.int_param(IntParam::PDF_OUTPUT) <= 0 {
                let name = match control {
                    tex_state::node::PdfAccessibilityControl::InterwordSpaceOn => {
                        "pdfinterwordspaceon"
                    }
                    tex_state::node::PdfAccessibilityControl::InterwordSpaceOff => {
                        "pdfinterwordspaceoff"
                    }
                    tex_state::node::PdfAccessibilityControl::FakeSpace => "pdffakespace",
                };
                return Err(ExecError::PdfExtensionInDviMode(name));
            }
            crate::box_runtime::append_whatsit(
                &mut self.modes,
                stores,
                diagnostic_effects,
                self.fuel.fuel_mut(),
                Whatsit::PdfAccessibility(*control),
            )?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::PdfRunningLink(enabled) => {
            if stores.int_param(IntParam::PDF_OUTPUT) <= 0 {
                return Err(ExecError::PdfExtensionInDviMode(if *enabled {
                    "pdfrunninglinkon"
                } else {
                    "pdfrunninglinkoff"
                }));
            }
            crate::box_runtime::append_whatsit(
                &mut self.modes,
                stores,
                diagnostic_effects,
                self.fuel.fuel_mut(),
                Whatsit::PdfRunningLink(*enabled),
            )?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::PdfSpaceFont(tokens) => {
            if stores.int_param(IntParam::PDF_OUTPUT) <= 0 {
                return Err(ExecError::PdfExtensionInDviMode("pdfspacefont"));
            }
            let name = pdf_graphics_text(tokens, stores);
            stores.set_pdf_space_font_name(name);
            Ok(ReplayStep::Continue)
        }
        ColdOperation::PdfGraphics(request) => apply_pdf_graphics_request(
            request,
            stores,
            &mut self.modes,
            &mut self.command,
            diagnostic_effects,
            self.fuel.fuel_mut(),
        ),
        ColdOperation::PdfNavigation(request) => apply_pdf_navigation_request(
            request,
            stores,
            &mut self.modes,
            diagnostic_effects,
            self.fuel.fuel_mut(),
        ),
        ColdOperation::PdfObject(request) => apply_pdf_object_request(request, stores, false),
        ColdOperation::PdfReferenceObject(request) => {
            if stores.int_param(IntParam::PDF_OUTPUT) <= 0 {
                return Err(ExecError::PdfExtensionInDviMode("pdfrefobj"));
            }
            let object = u32::try_from(request.object)
                .ok()
                .filter(|object| stores.pdf_raw_object(*object).is_some())
                .ok_or(ExecError::PdfReferencedObjectNotFound)?;
            crate::box_runtime::append_whatsit(
                &mut self.modes,
                stores,
                diagnostic_effects,
                self.fuel.fuel_mut(),
                Whatsit::PdfReferenceObject { object },
            )?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::PdfForm(request) => {
            self.apply_pdf_form_request(request, stores, diagnostic_effects, false).map(|pending| {
                debug_assert!(pending.is_none());
                ReplayStep::Continue
            })
        }
        ColdOperation::PdfDocumentFragment(request) => {
            let dvi_only_error = matches!(request.kind, tex_state::PdfDocumentFragmentKind::Names);
            if stores.int_param(IntParam::PDF_OUTPUT) <= 0 {
                if dvi_only_error {
                    return Err(ExecError::PdfExtensionInDviMode("pdfnames"));
                }
                let name = match request.kind {
                    tex_state::PdfDocumentFragmentKind::Info => "pdfinfo",
                    tex_state::PdfDocumentFragmentKind::Catalog => "pdfcatalog",
                    tex_state::PdfDocumentFragmentKind::Trailer => "pdftrailer",
                    tex_state::PdfDocumentFragmentKind::TrailerId => "pdftrailerid",
                    tex_state::PdfDocumentFragmentKind::Names => {
                        unreachable!("pdfnames is rejected before the ignored-fragment warning")
                    }
                };
                stores.printer().print_rendered(&format!(
                        "\npdfTeX warning (\\{name}): not allowed in DVI mode (\\pdfoutput <= 0); ignoring it\n"
                    ));
                return Ok(ReplayStep::Continue);
            }
            let fragment_tokens = stores
                .allocate_token_list(&request.text.tokens)
                .map_err(|_| ExecError::PdfObjectCapacity)?;
            stores.append_pdf_document_fragment(request.kind, fragment_tokens);
            if let Some(action) = &request.open_action {
                let action = allocate_pdf_action(stores, action)?;
                if stores.pdf_catalog_open_action().is_some() {
                    return Err(ExecError::PdfDuplicateOpenAction);
                }
                let (destination, structure, thread) =
                    pdf_action_target_identities(stores, &action);
                stores
                    .set_pdf_catalog_open_action_with_targets(
                        action,
                        destination,
                        structure,
                        thread,
                    )
                    .map_err(|_| ExecError::PdfObjectCapacity)?;
            }
            Ok(ReplayStep::Continue)
        }
        ColdOperation::PdfFontExpand { font, spec } => {
            stores.configure_font_expansion(
                *font,
                tex_state::font::FontExpansion {
                    stretch: spec.stretch() as u16,
                    shrink: spec.shrink() as u16,
                    step: spec.step() as u8,
                    auto_expand: spec.auto_expand(),
                },
            )?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::PdfFontAction {
            primitive,
            font,
            first,
            second,
        } => {
            let first = first
                .as_deref()
                .map(|tokens| pdf_graphics_text(tokens, stores));
            match primitive {
                UnexpandablePrimitive::PdfFontAttr => stores.set_pdf_font_attribute(
                    font.expect("font attribute scanned a font"),
                    first.expect("font attribute scanned text"),
                ),
                UnexpandablePrimitive::PdfIncludeChars => stores.include_pdf_font_chars(
                    font.expect("include chars scanned a font"),
                    first.expect("include chars scanned text"),
                ),
                UnexpandablePrimitive::PdfNoBuiltinToUnicode => stores
                    .disable_pdf_builtin_to_unicode(
                        font.expect("no builtin ToUnicode scanned a font"),
                    ),
                UnexpandablePrimitive::PdfGlyphToUnicode => {
                    let glyph = first.expect("glyph mapping scanned a glyph");
                    let unicode = pdf_graphics_text(
                        second
                            .as_deref()
                            .expect("glyph mapping scanned a Unicode value"),
                        stores,
                    );
                    match parse_glyph_to_unicode(&glyph, &unicode) {
                        GlyphToUnicodeParse::Mapping(mapping) => {
                            stores.set_pdf_glyph_to_unicode(mapping)
                        }
                        GlyphToUnicodeParse::Warning(message) => {
                            stores.printer().print_rendered(&format!(
                                "\npdfTeX warning: pdftex: ToUnicode: {message}\n"
                            ));
                        }
                    }
                }
                UnexpandablePrimitive::PdfMapFile => {
                    let bytes = first.expect("map file scanned text");
                    if bytes.iter().all(u8::is_ascii_whitespace) {
                        stores.push_pdf_font_map(tex_state::PdfFontMapOperation::BlockDefault);
                    } else {
                        stores.push_pdf_font_map(tex_state::PdfFontMapOperation::File(
                            tex_fonts::PdfFontMapFile::parse(&bytes)?,
                        ));
                    }
                }
                UnexpandablePrimitive::PdfMapLine => {
                    let bytes = first.expect("map line scanned text");
                    if bytes.iter().all(u8::is_ascii_whitespace) {
                        stores.push_pdf_font_map(tex_state::PdfFontMapOperation::BlockDefault);
                    } else {
                        let duplicate_count = stores.pdf_font_map_duplicate_names().len();
                        stores.push_pdf_font_map(tex_state::PdfFontMapOperation::Line(
                            tex_fonts::PdfFontMapEntry::parse(&bytes)?,
                        ));
                        let duplicates = stores.pdf_font_map_duplicate_names();
                        if duplicates.len() > duplicate_count
                            && stores.int_param(IntParam::PDF_SUPPRESS_WARNING_DUP_MAP) <= 0
                        {
                            let name = String::from_utf8_lossy(
                                duplicates.last().expect("new duplicate has a name"),
                            );
                            stores.printer().print_rendered(&format!(
                                "\npdfTeX warning: pdftex: fontmap entry for `{name}' already exists, duplicates ignored\n"
                            ));
                        }
                    }
                }
                _ => unreachable!("scanner restricts PDF font actions"),
            }
            Ok(ReplayStep::Continue)
        }
        ColdOperation::FontDimen {
            font,
            number,
            value,
            recovery_context,
        } => {
            // tex.web §578's `find_font_dimen` resolves an unusable parameter
            // number to the scratch location `fmem_ptr`; §579 then reports
            // "Font x has only n fontdimen parameters" and §1253 still runs
            // `scan_optional_equals; scan_normal_dimen; font_info[k].sc:=
            // cur_val` into that scratch cell, so the font is unchanged and
            // the job continues. Only §580's grow path, which
            // `set_font_dimen` implements, can add a parameter.
            //
            // The scan already made §578's decision and captured §579's
            // context there, so this only writes or reports.
            match recovery_context {
                Some(context) => report_font_parameter_recovery(
                    stores,
                    diagnostic_effects,
                    *font,
                    std::mem::take(context),
                    None,
                )?,
                None => {
                    let number = u32::try_from(*number)
                        .expect("a writable parameter number is a positive u32");
                    match AssignmentCommitter::new(stores, diagnostic_effects)
                        .try_unscoped(None, |stores| stores.set_font_dimen(*font, number, *value))
                    {
                        Ok(_) => {}
                        Err(capacity) => {
                            return Err(ExecError::Fatal(tex_command::FatalError::overflow(
                                "font memory",
                                i32::try_from(capacity).expect("font capacity fits TeX integer"),
                            )));
                        }
                    }
                }
            }
            Ok(ReplayStep::Continue)
        }
        ColdOperation::FontInteger { font, skew, value } => {
            AssignmentCommitter::new(stores, diagnostic_effects).unscoped(None, |stores| {
                if *skew {
                    stores.set_font_skew_char(*font, *value)
                } else {
                    stores.set_font_hyphen_char(*font, *value)
                }
            });
            Ok(ReplayStep::Continue)
        }
        ColdOperation::DeferredOpenOut { stream, file_name } => {
            crate::box_runtime::append_whatsit(
                &mut self.modes,
                stores,
                diagnostic_effects,
                self.fuel.fuel_mut(),
                Whatsit::OpenOut {
                    slot: StreamSlot::new(*stream),
                    path: std::mem::take(file_name),
                },
            )?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::DeferredCloseOut { stream } => {
            crate::box_runtime::append_whatsit(
                &mut self.modes,
                stores,
                diagnostic_effects,
                self.fuel.fuel_mut(),
                Whatsit::CloseOut {
                    slot: stream.stream_slot(),
                },
            )?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::DeferredWrite { stream, tokens } => {
            let tokens =
                stores
                    .allocate_node_token_list(tokens)
                    .map_err(|_| ExecError::MissingToken {
                        context: "deferred write token list",
                    })?;
            crate::box_runtime::append_whatsit(
                &mut self.modes,
                stores,
                diagnostic_effects,
                self.fuel.fuel_mut(),
                Whatsit::DeferredWrite {
                    sink: replay_write_sink(*stream),
                    tokens,
                },
            )?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::DeferredSpecial {
            deferred: true,
            tokens,
        } => {
            let tokens =
                stores
                    .allocate_node_token_list(tokens)
                    .map_err(|_| ExecError::MissingToken {
                        context: "deferred special token list",
                    })?;
            crate::box_runtime::append_whatsit(
                &mut self.modes,
                stores,
                diagnostic_effects,
                self.fuel.fuel_mut(),
                Whatsit::DeferredSpecial {
                    class: "dvi".to_owned(),
                    tokens,
                },
            )?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::DeferredSpecial {
            deferred: false,
            tokens,
        } => {
            let mut text = String::new();
            for word in tokens {
                tex_state::token_show::append_token_string_text(
                    stores,
                    word.semantic_token(),
                    &mut text,
                );
            }
            crate::box_runtime::append_whatsit(
                &mut self.modes,
                stores,
                diagnostic_effects,
                self.fuel.fuel_mut(),
                Whatsit::Special {
                    class: "dvi".to_owned(),
                    payload: tex_byte_text(&text),
                },
            )?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::SetLanguage { language } => {
            // TeX82 §1377, verbatim:
            //
            //   new_whatsit(language_node,small_node_size);
            //   scan_int;
            //   if cur_val<=0 then clang:=0
            //   else if cur_val>255 then clang:=0
            //   else clang:=cur_val;
            //   what_lang(tail):=clang;
            //   what_lhm(tail):=norm_min(left_hyphen_min);
            //   what_rhm(tail):=norm_min(right_hyphen_min);
            //
            // Both out-of-range directions recover to language zero; only
            // `1..=255` survives. The pending character run is flushed
            // first, before `clang` moves, so it hyphenates under the
            // language that was current while it was being built.
            let clang = u8::try_from(*language).unwrap_or(0);
            let left_hyphen_min =
                crate::box_runtime::norm_min(stores.int_param(IntParam::LEFT_HYPHEN_MIN));
            let right_hyphen_min =
                crate::box_runtime::norm_min(stores.int_param(IntParam::RIGHT_HYPHEN_MIN));
            crate::box_runtime::append_whatsit(
                &mut self.modes,
                stores,
                diagnostic_effects,
                self.fuel.fuel_mut(),
                Whatsit::Language {
                    language: clang,
                    left_hyphen_min,
                    right_hyphen_min,
                },
            )?;
            self.modes.current_list_mutation().set_hyphen_context(
                clang,
                left_hyphen_min,
                right_hyphen_min,
            );
            Ok(ReplayStep::Continue)
        }
        ColdOperation::IllegalSetLanguage { token } => {
            let context = self.command.output_open_context(stores);
            crate::diagnostics::report_illegal_case_with_context(
                stores,
                diagnostic_effects,
                *token,
                self.modes.current_mode(),
                Some(context),
            )?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::Arithmetic {
            primitive,
            target,
            operand,
            global,
        } => {
            // TeX82 §1236 sets `arith_error` and, when it is set, reports
            // "Arithmetic overflow" and `return`s *before* `word_define`, so
            // the target keeps its old value and the job continues. Every
            // arm of `apply_arithmetic` computes its value before writing it,
            // so the target is provably unwritten on this path.
            match apply_arithmetic(
                *primitive,
                *target,
                *operand,
                *global,
                self.command.profile(),
                stores,
                diagnostic_effects,
            ) {
                Err(ExecError::ArithmeticOverflow) => {
                    let context = self.command.output_open_context(stores);
                    let mut report = stores.print_err("Arithmetic overflow");
                    report.help(&[
                        "I can't carry out that multiplication or division,",
                        "since the result is out of range.",
                    ]);
                    report.context(context);
                    report.error().defer_recovery(diagnostic_effects)?;
                }
                Ok(receipt) => {
                    self.retain_assignment_receipt(receipt);
                }
                Err(error) => return Err(error),
            }
            Ok(ReplayStep::Continue)
        }
        ColdOperation::InvalidArithmeticTarget { primitive, target } => {
            // TeX82 §1236 prints this error and returns from
            // `do_register_command`; §1269's common `done` path still gets
            // to replay a pending `\afterassignment` token.
            let target = tex_command::print_cmd_chr_text(stores, target.clone());
            let primitive = stores
                .primitive_name(Meaning::UnexpandablePrimitive(*primitive))
                .expect("installed arithmetic primitive has a canonical name")
                .to_owned();
            let context = self.command.output_open_context(stores);
            let mut report = stores.print_err("You can't use `");
            report
                .print(&target)
                .print("' after ")
                .print_esc(&primitive);
            report.help(&["I'm forgetting what you said and not changing anything."]);
            report.context(context);
            report.error().defer_recovery(diagnostic_effects)?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::CharacterDefinition {
            primitive,
            target,
            provisional_old,
            value,
            global,
            ..
        } => {
            let meaning = match primitive {
                UnexpandablePrimitive::CharDef => Meaning::CharGiven(
                    char::from_u32(*value as u32)
                        .expect("§434 recovers a character code to a character"),
                ),
                UnexpandablePrimitive::MathCharDef => Meaning::MathCharGiven(*value as u16),
                _ => unreachable!("character-definition step carries only §1224 primitives"),
            };
            assignment_tracing::trace_completed_provisional_meaning_write(
                stores,
                diagnostic_effects,
                Token::Cs(*target),
                *provisional_old,
                Meaning::Relax,
                *global,
            );
            let observed = match primitive {
                UnexpandablePrimitive::CharDef => ObservationValue::Character(*value as u32),
                UnexpandablePrimitive::MathCharDef => ObservationValue::Integer(i64::from(*value)),
                _ => unreachable!("character-definition step carries only §1224 primitives"),
            };
            let receipt = AssignmentCommitter::new(stores, diagnostic_effects).meaning(
                *target,
                Token::Cs(*target),
                meaning,
                observed,
                *global,
                |stores| {
                    stores
                        .assign_resolved_meaning(
                            *target,
                            tex_state::meaning::ResolvedMeaning::Static(meaning),
                            assignment_scope(*global),
                        )
                        .expect("character-definition target belongs to admitted state")
                },
            );
            self.retain_assignment_receipt(receipt);
            Ok(ReplayStep::Continue)
        }
        ColdOperation::RegisterDefinition {
            primitive,
            target,
            provisional_old,
            index,
            global,
        } => {
            let meaning = match primitive {
                UnexpandablePrimitive::CountDef => Meaning::CountRegister(*index),
                UnexpandablePrimitive::DimenDef => Meaning::DimenRegister(*index),
                UnexpandablePrimitive::SkipDef => Meaning::SkipRegister(*index),
                UnexpandablePrimitive::MuskipDef => Meaning::MuskipRegister(*index),
                UnexpandablePrimitive::ToksDef => Meaning::ToksRegister(*index),
                _ => unreachable!("register-definition step carries only §1224 primitives"),
            };
            assignment_tracing::trace_completed_provisional_meaning_write(
                stores,
                diagnostic_effects,
                Token::Cs(*target),
                *provisional_old,
                Meaning::Relax,
                *global,
            );
            let observed_name =
                if self.command.profile().capabilities().supports_etex() && *index > 255 {
                    if *primitive == UnexpandablePrimitive::ToksDef {
                        "toks_register"
                    } else {
                        "register"
                    }
                } else {
                    match primitive {
                        UnexpandablePrimitive::CountDef => "assign_int",
                        UnexpandablePrimitive::DimenDef => "assign_dimen",
                        UnexpandablePrimitive::SkipDef => "assign_glue",
                        UnexpandablePrimitive::MuskipDef => "assign_mu_glue",
                        UnexpandablePrimitive::ToksDef => "assign_toks",
                        _ => unreachable!("register-definition step carries only §1224 primitives"),
                    }
                };
            let receipt = AssignmentCommitter::new(stores, diagnostic_effects).meaning(
                *target,
                Token::Cs(*target),
                meaning,
                ObservationValue::Name(observed_name.into()),
                *global,
                |stores| {
                    stores
                        .assign_resolved_meaning(
                            *target,
                            tex_state::meaning::ResolvedMeaning::Static(meaning),
                            assignment_scope(*global),
                        )
                        .expect("register-definition target belongs to admitted state")
                },
            );
            self.retain_assignment_receipt(receipt);
            Ok(ReplayStep::Continue)
        }
        ColdOperation::HyphenationData {
            words,
            pattern_specs,
            patterns,
            rejection_context,
            trie_built,
        } => {
            // TeX82 §1252 rejects `\patterns` for two different reasons, and
            // the two do not share a message. The `init`/`tini` split comes
            // first: a production binary has no `new_patterns` to call, so it
            // reports "Patterns can be loaded only by INITEX" with `help0`
            // and flushes the braced group. Only INITEX reaches §960, whose
            // own `trie_not_ready=false` guard is the "Too late" one, and it
            // does carry help. `\hyphenation` is legal in both binaries.
            if *patterns && !self.initex {
                let mut report = stores.print_err("Patterns can be loaded only by INITEX");
                report.context(std::mem::take(rejection_context));
                report.error().defer_recovery(diagnostic_effects)?;
                return Ok(ReplayStep::Continue);
            }
            if *trie_built {
                let mut report = stores.print_err("Too late for \\patterns");
                report.help(&["All patterns must be given before typesetting begins."]);
                report.context(std::mem::take(rejection_context));
                report.error().defer_recovery(diagnostic_effects)?;
                return Ok(ReplayStep::Continue);
            }
            // Both halves of §§935/963's diagnostics were already reported by
            // the live scan, where §82 could still show the character that
            // caused them; installing is all that is left here.
            if *patterns {
                AssignmentCommitter::new(stores, diagnostic_effects).try_unscoped(
                    None,
                    |stores| {
                        crate::paragraph_end::apply_scanned_patterns(
                            stores,
                            std::mem::take(pattern_specs),
                        )
                    },
                )?;
            } else {
                AssignmentCommitter::new(stores, diagnostic_effects).unscoped(
                    None,
                    |stores| {
                        crate::paragraph_end::apply_scanned_hyphenation_exceptions(
                            stores,
                            std::mem::take(words),
                        );
                    },
                );
            }
            Ok(ReplayStep::Continue)
        }
        ColdOperation::AfterGroup(token) => {
            match self.command.save_aftergroup(stores, *token) {
                // TeX82 §280's `save_for_after` consumes the operand at every
                // level, but creates an `insert_token` save word only when
                // `cur_level > level_one`. `NoOpenGroup` is therefore the
                // canonical outer-level no-op; every synchronization failure
                // remains an invariant violation.
                Ok(()) | Err(tex_command::CommandGroupError::NoOpenGroup) => {}
                Err(error) => panic!(
                    "aftergroup is admitted only for the synchronized group stack: {error:?}"
                ),
            }
            Ok(ReplayStep::Continue)
        }
        ColdOperation::AfterAssignment(token) => {
            self.command
                .set_afterassignment(stores, *token)
                .expect("afterassignment uses the synchronized command generation");
            Ok(ReplayStep::Continue)
        }
        ColdOperation::Rule {
            width,
            height,
            depth,
            horizontal,
        } => self.apply_scanned_rule(stores, diagnostic_effects, *width, *height, *depth, *horizontal),
        ColdOperation::HRuleHereExceptLeaders => {
            let context = self.command.output_open_context(stores);
            report_escaped_error(
                stores,
                diagnostic_effects,
                "You can't use `",
                "hrule",
                "' here except with leaders",
                &[
                    "To put a horizontal rule in an hbox or an alignment,",
                    "you should use \\leaders or \\hrulefill (see The TeXbook).",
                ],
                context,
            )?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::Message { tokens, error } => {
            let text = message_tokens_text(stores, tokens);
            if self.observes_mutations() {
                self.observe_committed([CommandObservation::Effect(EffectRecord {
                    kind: ObservationEffectKind::Message,
                    channel: "terminal".into(),
                    value: ObservationValue::Bytes(text.as_bytes().to_vec()),
                    source: None,
                })]);
            }
            if *error {
                let context = self.command.output_open_context(stores);
                issue_error_message(stores, diagnostic_effects, &text, context)?;
            } else {
                issue_terminal_message(stores, &text);
            }
            Ok(ReplayStep::Continue)
        }
        ColdOperation::DisplayDiagnostic(diagnostic) => {
            let context = self.command.output_open_context(stores);
            print_display_content(stores, diagnostic_effects, &diagnostic.content);
            self.complete_show_now(stores, diagnostic_effects, false, context)?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::ShowBox { index } => {
            let context = self.command.output_open_context(stores);
            crate::diagnostics::execute_showbox(
                stores,
                diagnostic_effects,
                *index,
                self.command.profile(),
            );
            self.complete_show_now(stores, diagnostic_effects, true, context)?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::ShowLists => {
            crate::box_runtime::flush_pending_hchars(
                &mut self.modes,
                stores,
                diagnostic_effects,
                self.fuel.fuel_mut(),
            )?;
            let context = self.command.output_open_context(stores);
            crate::diagnostics::execute_showlists(
                stores,
                diagnostic_effects,
                &self.modes,
                self.command.profile(),
            )?;
            self.complete_show_now(stores, diagnostic_effects, true, context)?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::ShowTokens { tokens } => {
            if self.observes_mutations() {
                let observed = tokens
                    .iter()
                    .map(|word| observed_macro_token(word.semantic_token(), stores))
                    .collect();
                self.observe_committed([CommandObservation::Effect(EffectRecord {
                    kind: ObservationEffectKind::ShowTokens,
                    channel: "showtokens".into(),
                    value: ObservationValue::Tokens(observed),
                    source: None,
                })]);
            }
            let context = self.command.output_open_context(stores);
            let text = show_tokens_tokens_text(stores, tokens);
            let mut diagnostic = stores.begin_online_diagnostic(diagnostic_effects);
            diagnostic.print_nl("> ").print_rendered(&text);
            diagnostic.end_open();
            self.complete_show_now(stores, diagnostic_effects, false, context)?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::ShowIfs { conditions } => {
            let rendered = render_showifs(conditions);
            if self.observes_mutations() {
                self.observe_committed([CommandObservation::Effect(EffectRecord {
                    kind: ObservationEffectKind::ShowIfs,
                    channel: "showifs".into(),
                    value: ObservationValue::Name(rendered.clone()),
                    source: None,
                })]);
            }
            let context = self.command.output_open_context(stores);
            let mut diagnostic = stores.begin_diagnostic(diagnostic_effects);
            diagnostic.print_nl("").print_ln();
            diagnostic.print_rendered(&rendered);
            diagnostic.end(true);
            self.complete_show_now(stores, diagnostic_effects, true, context)?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::ShowGroups => {
            let diagnostic = detached_showgroups(
                stores,
                &self.active_alignment,
                &self.boxes,
                &self.active_discretionaries,
                &self.active_math_choices,
                &self.active_math_left_boundaries,
                &self.active_math_shifts,
            );
            if self.observes_mutations() {
                self.observe_committed([CommandObservation::Effect(EffectRecord {
                    kind: ObservationEffectKind::ShowGroups,
                    channel: "showgroups".into(),
                    value: ObservationValue::Name(crate::diagnostics::render_showgroups(
                        &diagnostic,
                    )),
                    source: None,
                })]);
            }
            let context = self.command.output_open_context(stores);
            crate::diagnostics::execute_showgroups(stores, diagnostic_effects, &diagnostic);
            self.complete_show_now(stores, diagnostic_effects, true, context)?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::ImmediateExtension(extension) => {
            match extension {
                tex_command::ImmediateExtension::Continue => {}
                tex_command::ImmediateExtension::PdfExtensionInDviMode(primitive) => {
                    let name = match primitive {
                        UnexpandablePrimitive::PdfObject => "pdfobj",
                        UnexpandablePrimitive::PdfXForm => "pdfxform",
                        UnexpandablePrimitive::PdfXImage => "pdfximage",
                        _ => unreachable!("only immediate PDF extensions reach this result"),
                    };
                    return Err(ExecError::PdfExtensionInDviMode(name));
                }
                tex_command::ImmediateExtension::OpenOut { stream, file_name } => {
                    let target = replay_openout_target(file_name.packed());
                    stores.open_output_stream(StreamSlot::new(*stream), target.clone().into());
                    self.capabilities
                        .invalidate_input_unavailability_for_output(&target);
                    self.capabilities
                        .invalidate_font_unavailability_for_output(std::path::Path::new(&target));
                    self.capabilities
                        .invalidate_pdf_images_for_output(std::path::Path::new(&target));
                    if self.command.engine_semantics().supports_pdftex() {
                        let tracing_online = stores.int_param(IntParam::TRACING_ONLINE);
                        let (terminal_line_is_open, log_line_is_open) = {
                            let printer = stores.printer();
                            (printer.terminal_offset() > 0, printer.log_offset() > 0)
                        };
                        let (sink, text) = crate::diagnostics::report_openout(
                            tracing_online,
                            terminal_line_is_open,
                            log_line_is_open,
                            *stream,
                            &target,
                        );
                        super::support::write_preframed_immediate_text(
                            stores,
                            diagnostic_effects,
                            sink,
                            text,
                        );
                    }
                }
                tex_command::ImmediateExtension::Write { stream, tokens } => {
                    if self.observes_mutations() {
                        let observed = tokens
                            .iter()
                            .map(|word| observed_macro_token(word.semantic_token(), stores))
                            .collect();
                        self.observe_committed([CommandObservation::Effect(EffectRecord {
                            kind: ObservationEffectKind::Write,
                            channel: format!("stream:{}", stream.normalized_number()),
                            value: ObservationValue::Tokens(observed),
                            source: None,
                        })]);
                    }
                    let text = write_text(tokens, stores);
                    let bytes = self
                        .command
                        .profile()
                        .encode_output_text(&text)
                        .expect("write text belongs to the active command character domain");
                    if let Some(sink) = immediate_write_sink(*stream, stores) {
                        write_immediate_encoded_text(stores, diagnostic_effects, sink, text, bytes);
                    }
                }
                tex_command::ImmediateExtension::CloseOut { stream } => {
                    if let Some(stream) = stream.stream_slot() {
                        stores.close_output_stream(stream);
                    }
                }
                tex_command::ImmediateExtension::PdfObject(request) => {
                    if matches!(request, tex_command::PdfObjectRequest::Reserve) {
                        return Err(ExecError::PdfImmediateReservedObject);
                    }
                    apply_pdf_object_request(request, stores, true)?;
                }
                tex_command::ImmediateExtension::PdfForm(request) => {
                    let form = self
                        .apply_pdf_form_request(request, stores, diagnostic_effects, true)?
                        .expect("immediate form creation returns a publication record");
                    self.publish_immediate_pdf_form(
                        form,
                        stores,
                        diagnostic_effects,
                        resource_provider,
                    )?;
                }
                tex_command::ImmediateExtension::PdfImage(_) => {
                    unreachable!("immediate image requests are normalized before resolution")
                }
            }
            Ok(ReplayStep::Continue)
        }
        ColdOperation::SetBox { target, path } => {
            // §1214's `<Adjust for the setting of \globaldefs>` runs inside
            // `prefixed_command`, before §1241 scans the box, so `global` in
            // §1241's `if global then n:=256+cur_val` is the *effective*
            // scope. Resolving it at `box_end` instead would read
            // `\globaldefs` as the box body left it.
            // TeX82 §§1074 and 1077 remove `\lastbox` from the current
            // list before storing that box in the destination register. Keep
            // the same ownership boundary: the source-list rewrite must
            // settle before the destination construction suffix opens, or
            // sealing that suffix would transfer the live source descriptor
            // into durable box ownership along with the selected box.
            if let ScannedSetBoxPath::Payload(ScannedBoxShiftPayload::LastBox { error_context }) =
                path
            {
                let state = &self.command;
                let node = crate::box_runtime::take_last_box(
                    &mut self.modes,
                    stores,
                    diagnostic_effects,
                    self.fuel.fuel_mut(),
                    |stores| render_diagnostic_context(state, stores, **error_context),
                )?;
                self.boxes.pending_setbox = Some(PendingSetBox { target: *target });
                let context = self.boxes.take_box_context(false);
                self.box_end(context, node, stores, diagnostic_effects, resource_provider)?;
                return Ok(ReplayStep::Continue);
            }

            self.boxes.pending_setbox = Some(PendingSetBox { target: *target });
            match path {
                ScannedSetBoxPath::Forbidden { error_context } => {
                    let _ = self.boxes.take_box_context(false);
                    report_improper_setbox(
                        std::mem::take(error_context),
                        stores,
                        diagnostic_effects,
                    )?;
                }
                ScannedSetBoxPath::Payload(payload) => match payload {
                    ScannedBoxShiftPayload::Missing => {
                        let _ = self.boxes.take_box_context(false);
                        let context = self.command.output_open_context(stores);
                        report_improper_setbox(context, stores, diagnostic_effects)?;
                    }
                    ScannedBoxShiftPayload::BoxRegister { index, copy } => {
                        let id = read_box_register(*index, *copy, stores);
                        let node = crate::box_runtime::first_box_node(stores, id);
                        let context = self.boxes.take_box_context(false);
                        self.box_end(context, node, stores, diagnostic_effects, resource_provider)?;
                    }
                    ScannedBoxShiftPayload::LastBox { .. } => {
                        unreachable!("setbox lastbox is ordered before its destination suffix")
                    }
                    ScannedBoxShiftPayload::VSplit(split) => {
                        if let Some(context) = &split.missing_to_context {
                            report_missing_vsplit_to(context, diagnostic_effects, stores)?;
                        }
                        let diagnostic_context = command_diagnostic_context(
                            &self.command,
                            self.boxes.output_routine_active,
                        );
                        let mut geometry = pack_geometry_sink(&self.command, &mut self.operation_observations);
                        let node = crate::box_runtime::split_vbox_register(
                            stores,
                            diagnostic_effects,
                            &mut geometry,
                            &diagnostic_context,
                            split.index,
                            split.height,
                            &split.split_context,
                        )?;
                        let context = self.boxes.take_box_context(false);
                        self.box_end(context, node, stores, diagnostic_effects, resource_provider)?;
                    }
                    ScannedBoxShiftPayload::Construction(construction) => {
                        let pending = self.boxes.pending_setbox.take();
                        self.begin_replay_box(*construction, pending, false, stores, diagnostic_effects)?;
                    }
                },
            }
            Ok(ReplayStep::Continue)
        }
        ColdOperation::VSplit(split) => {
            if let Some(context) = &split.missing_to_context {
                report_missing_vsplit_to(context, diagnostic_effects, stores)?;
            }
            let diagnostic_context =
                command_diagnostic_context(&self.command, self.boxes.output_routine_active);
            let mut geometry = pack_geometry_sink(&self.command, &mut self.operation_observations);
            let node = crate::box_runtime::split_vbox_register(
                stores,
                diagnostic_effects,
                &mut geometry,
                &diagnostic_context,
                split.index,
                split.height,
                &split.split_context,
            )?;
            let context = self.boxes.take_box_context(false);
            self.box_end(context, node, stores, diagnostic_effects, resource_provider)?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::BoxRegister {
            index,
            copy,
            ships_out,
        } => {
            // `\shipout\copy` reads the register in place: shipout only
            // expands deferred token lists, so the register cannot change
            // before the staged page is released.
            let pinned = (*ships_out && *copy)
                .then(|| stores.pin_box_for_shipout(*index))
                .flatten();
            let node = match pinned {
                Some(node) => Some(node),
                None => {
                    let id = read_box_register(*index, *copy, stores);
                    crate::box_runtime::first_box_node(stores, id)
                }
            };
            let context = self.boxes.take_box_context(*ships_out);
            self.box_end(context, node, stores, diagnostic_effects, resource_provider)?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::Unbox {
            primitive,
            index,
            error_context,
        } => {
            let state = &self.command;
            crate::box_runtime::execute_scanned_unbox_with_error_context(
                *primitive,
                *index,
                &mut self.modes,
                stores,
                diagnostic_effects,
                self.fuel.fuel_mut(),
                |stores| {
                    state
                        .render_diagnostic_context(*error_context, stores)
                        .map_err(|_| ExecError::Command(tex_command::CommandError::StaleDelivery))
                },
            )?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::SavedVerticalDiscards(primitive) => {
            crate::box_runtime::execute_scanned_saved_vertical_discards(
                *primitive,
                &mut self.modes,
                stores,
                diagnostic_effects,
                self.fuel.fuel_mut(),
            )?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::LastBox { error_context } => {
            let state = &self.command;
            let node = crate::box_runtime::take_last_box(
                &mut self.modes,
                stores,
                diagnostic_effects,
                self.fuel.fuel_mut(),
                |stores| {
                    state
                        .render_diagnostic_context(*error_context, stores)
                        .map_err(|_| ExecError::Command(tex_command::CommandError::StaleDelivery))
                },
            )?;
            let context = self.boxes.take_box_context(false);
            self.box_end(context, node, stores, diagnostic_effects, resource_provider)?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::Leaders {
            kind,
            payload,
            glue,
            shared_zero_glue,
        } => {
            self.boxes.pending_leader = None;
            crate::box_runtime::append_leader_contribution(
                &mut self.modes,
                stores,
                diagnostic_effects,
                *kind,
                payload.clone(),
                *glue,
                if *shared_zero_glue {
                    tex_state::node::GlueSpecOrigin::SharedZero
                } else {
                    tex_state::node::GlueSpecOrigin::Owned
                },
                self.fuel.fuel_mut(),
            )?;
            crate::vertical::build_page_if_outer_vertical(
                &self.modes,
                stores,
                diagnostic_effects,
                &mut self.command,
            )?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::LeaderRegister {
            kind,
            index,
            copy,
            glue,
            shared_zero_glue,
        } => {
            if let Some(payload) = crate::box_runtime::take_register_payload(stores, *index, *copy)
            {
                crate::box_runtime::append_leader_contribution(
                    &mut self.modes,
                    stores,
                    diagnostic_effects,
                    *kind,
                    payload,
                    *glue,
                    if *shared_zero_glue {
                        tex_state::node::GlueSpecOrigin::SharedZero
                    } else {
                        tex_state::node::GlueSpecOrigin::Owned
                    },
                    self.fuel.fuel_mut(),
                )?;
                crate::vertical::build_page_if_outer_vertical(
                    &self.modes,
                    stores,
                    diagnostic_effects,
                    &mut self.command,
                )?;
            }
            Ok(ReplayStep::Continue)
        }
        ColdOperation::MissingLeaderPayload => {
            // A leader payload is scanned by §1084's `scan_box` like any
            // other box context, so a non-box command there gets §1084's own
            // report, not a leader-specific one.
            report_missing_box(&mut self.command, diagnostic_effects, stores)?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::LeadersNotFollowedByGlue => {
            self.boxes.pending_leader = None;
            // TeX82 §1078's `back_error`; `scan_leader_glue_command` has
            // already put the command that was not glue back.
            let context = self.command.output_open_context(stores);
            crate::error_report::report_error(
                stores,
                diagnostic_effects,
                "Leaders not followed by proper glue",
                &[
                    "You should say `\\leaders <box or rule><hskip or vskip>'.",
                    "I found the <box or rule>, but there's no suitable",
                    "<hskip or vskip>, so I'm ignoring these leaders.",
                ],
                context,
            )?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::BeginShipout => {
            self.boxes.pending_shipout = true;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::BeginBox(construction) => {
            let target = self.boxes.pending_setbox.take();
            let ships_out = std::mem::take(&mut self.boxes.pending_shipout);
            self.begin_replay_box(*construction, target, ships_out, stores, diagnostic_effects)?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::BeginInsert(construction) => {
            // TeX82 §1099's `begin_insert_or_adjust`: `scan_eight_bit_int`
            // has already applied its range clamp and queued the canonical
            // "Bad register code" report. The additional `\insert255`
            // rejection ("box 255 is special") runs here. `\vadjust` set
            // `class:=255` directly
            // (`is_vadjust`), without ever calling `scan_eight_bit_int`, so
            // neither diagnostic applies to it -- 255 is its correct,
            // already-valid sentinel class, not a user-typed `\insert255`.
            let mut class = construction.class;
            if !construction.is_vadjust && class == 255 {
                let mut report = stores.print_err("You can't ");
                report
                    .print_esc("insert")
                    .print_int(255)
                    .help(&["I'm changing to \\insert0; box 255 is special."]);
                if let Some(context) = construction.reserved_class_context.take() {
                    report.context(context);
                }
                report.error().defer_recovery(diagnostic_effects)?;
                class = 0;
            }
            let class = class as u16;
            enter_group(
                stores,
                &mut self.command,
                diagnostic_effects,
                GroupKind::Insert,
            );
            self.modes.push_at_line(
                Mode::InternalVertical,
                i32::try_from(self.command.current_file_line_number()).unwrap_or(i32::MAX),
            )?;
            // §1099: `normal_paragraph` resets \parshape/\looseness/\hangindent/
            // \hangafter local to the just-opened insert group, exactly like
            // `begin_box` does for `\vbox`/`\vtop` (§1051-2).
            crate::paragraph_end::normal_paragraph(&mut self.modes, stores, diagnostic_effects);
            self.boxes.active_boxes.push(ActiveReplayBox {
                target: None,
                ships_out: false,
                kind: ReplayBoxKind::Insert(class, construction.pre),
                group_kind: GroupKind::Insert,
                packing: PackSpec::Natural,
                leader_kind: None,
                shift: None,
            });
            // Unlike `\hbox`/`\vbox`/`\vtop`, §1099 never begins the
            // `\everyhbox`/`\everyvbox` token list for an insertion body.
            Ok(ReplayStep::Continue)
        }
        ColdOperation::IllegalInsertOrAdjust { token } => {
            let context = self.command.output_open_context(stores);
            crate::diagnostics::report_illegal_case_with_context(
                stores,
                diagnostic_effects,
                *token,
                self.modes.current_mode(),
                Some(context),
            )?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::IllegalEqNo { token } => {
            let context = self.command.output_open_context(stores);
            crate::diagnostics::report_illegal_case_with_context(
                stores,
                diagnostic_effects,
                *token,
                self.modes.current_mode(),
                Some(context),
            )?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::IllegalHAlign { token } => {
            let context = self.command.output_open_context(stores);
            crate::diagnostics::report_illegal_case_with_context(
                stores,
                diagnostic_effects,
                *token,
                self.modes.current_mode(),
                Some(context),
            )?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::IllegalLastItem {
            token,
            context,
            site,
        } => {
            crate::diagnostics::report_illegal_case_with_site(
                stores,
                diagnostic_effects,
                *token,
                self.modes.current_mode(),
                Some(std::mem::take(context)),
                Some(site.clone()),
            )?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::MisplacedAlignmentDelimiter { token, context } => {
            let context = render_diagnostic_context(&self.command, stores, *context)?;
            crate::diagnostics::report_misplaced_alignment_delimiter(
                stores,
                diagnostic_effects,
                *token,
                Some(context),
            )?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::MisplacedAlignmentCommand { omit } => {
            let context = self.command.output_open_context(stores);
            let (name, help) = if *omit {
                (
                    "omit",
                    [
                        "I expect to see \\omit only after tab marks or the \\cr of",
                        "an alignment. Proceed, and I'll ignore this case.",
                    ],
                )
            } else {
                (
                    "noalign",
                    [
                        "I expect to see \\noalign only after the \\cr of",
                        "an alignment. Proceed, and I'll ignore this case.",
                    ],
                )
            };
            crate::diagnostics::report_misplaced_alignment_command(
                stores,
                diagnostic_effects,
                name,
                &help,
                Some(context),
            )?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::Mark { class, tokens } => {
            // No `build_page` call afterward (unlike `\penalty`/`\insert`):
            // TeX82 §1101 and e-TeX 2.6 [26.424]'s `make_mark` append the
            // node in every mode and leave page building to a later trigger.
            crate::box_runtime::flush_pending_hchars_with_fuel(
                &mut self.modes,
                stores,
                diagnostic_effects,
                self.fuel.fuel_mut(),
            )?;
            let tokens =
                stores
                    .allocate_node_token_list(tokens)
                    .map_err(|_| ExecError::MissingToken {
                        context: "mark token list",
                    })?;
            crate::vertical::append_vertical_contribution(
                &mut self.modes,
                stores,
                Node::Mark {
                    class: *class,
                    tokens,
                },
            );
            Ok(ReplayStep::Continue)
        }
        ColdOperation::BeginLeaderBox {
            construction,
            kind: leader_kind,
        } => {
            let kind = ReplayBoxKind::from_scanned(construction.kind);
            let packing = match construction.packing {
                ScannedPackingSpec::Natural => PackSpec::Natural,
                ScannedPackingSpec::Exactly(size) => PackSpec::Exactly(size),
                ScannedPackingSpec::Spread(size) => PackSpec::Spread(size),
            };
            enter_group(
                stores,
                &mut self.command,
                diagnostic_effects,
                kind.group_kind(),
            );
            self.modes.push_at_line(
                if kind.horizontal() {
                    Mode::RestrictedHorizontal
                } else {
                    Mode::InternalVertical
                },
                i32::try_from(self.command.current_file_line_number()).unwrap_or(i32::MAX),
            )?;
            if !kind.horizontal() {
                self.commit_box_normal_paragraph(stores, diagnostic_effects);
            }
            self.boxes.active_boxes.push(ActiveReplayBox {
                target: None,
                ships_out: false,
                kind,
                group_kind: kind.group_kind(),
                packing,
                leader_kind: Some(*leader_kind),
                shift: None,
            });
            schedule_everybox(&mut self.command, stores, kind.horizontal());
            Ok(ReplayStep::Continue)
        }
        ColdOperation::BoxShift(shift) => self.apply_box_shift(shift, stores, diagnostic_effects),
        ColdOperation::IllegalBoxShift { token } => {
            let context = self.command.output_open_context(stores);
            crate::diagnostics::report_illegal_case_with_context(
                stores,
                diagnostic_effects,
                *token,
                self.modes.current_mode(),
                Some(context),
            )?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::BeginSimpleGroup => {
            enter_group(
                stores,
                &mut self.command,
                diagnostic_effects,
                GroupKind::Simple,
            );
            self.boxes.recovery_simple_group_pending = false;
            self.boxes.recovery_simple_group_open = true;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::EndSimpleGroup => {
            let aftergroup = leave_group_payloads(
                stores,
                &mut self.command,
                diagnostic_effects,
                GroupKind::Simple,
            )
            .map_err(|_| ExecError::MissingToken {
                context: "simple recovery group",
            })?;
            self.schedule_aftergroup_tokens(stores, diagnostic_effects, aftergroup)?;
            self.boxes.recovery_simple_group_open = false;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::OutputRoutineOpeningBrace => {
            // TeX82 §1026 runs `normal_paragraph` after the output token list
            // and output save level have both been opened, as part of
            // `scan_left_brace`. Keep the reset at this consumed-opening-brace
            // boundary: doing it in the deferred page-fire tail runs before
            // command control has established the routine's body boundary.
            crate::paragraph_end::normal_paragraph(&mut self.modes, stores, diagnostic_effects);
            self.boxes.output_routine_opening_pending = false;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::EndOutputRoutine => {
            let output_context = self.command.output_open_context(stores);
            let unbalanced = self.with_live_processor(
                stores,
                diagnostic_effects,
                resource_provider,
                |processor| {
                    processor
                        .finish_selected_output_routine()
                        .map_err(command_error)
                },
            )?;
            if unbalanced {
                crate::error_report::report_error(
                    stores,
                    diagnostic_effects,
                    "Unbalanced output routine",
                    &[
                        "Your sneaky output routine has problematic {'s and/or }'s.",
                        "I can't handle that very well; good luck.",
                    ],
                    output_context,
                )?;
            }
            // TeX82 §1026 has now semantically ended the output token list.
            // Section 1028's subsequent error therefore sees the source
            // level below every retained depleted `<output>` replay.
            let context = self.command.output_close_context(stores);
            // TeX82 §1026 retires the output token list, then runs §1096's
            // `end_graf` before it unsaves the output group. A non-null
            // paragraph left open by \output must be line-broken into this
            // internal vertical list; merely popping it discards the paragraph.
            // `end_paragraph` is the shared spelling of §1096: it ignores
            // non-horizontal self.modes and pops a null paragraph without a line.
            let diagnostic_context =
                command_diagnostic_context(&self.command, self.boxes.output_routine_active);
            let mut geometry = pack_geometry_sink(&self.command, &mut self.operation_observations);
            crate::paragraph_end::end_paragraph_with_fuel(
                &mut self.modes,
                stores,
                diagnostic_effects,
                &mut geometry,
                diagnostic_context,
                self.fuel.fuel_mut(),
            )?;
            let mut output_level = crate::box_runtime::commit_current_list(
                &mut self.modes,
                stores,
                diagnostic_effects,
                self.fuel.fuel_mut(),
            )?;
            let aftergroup = leave_group_payloads(
                stores,
                &mut self.command,
                diagnostic_effects,
                GroupKind::Output,
            )
            .map_err(|_| ExecError::MissingToken {
                context: "output routine group",
            })?;
            // TeX82 §1026 closes `output_group` with §282's `unsave`
            // before resuming `build_page`. `unsave` backs every saved
            // `insert_token` into input, including `\aftergroup` material.
            self.schedule_aftergroup_tokens(stores, diagnostic_effects, aftergroup)?;
            self.boxes.output_routine_active = false;
            crate::page_output::resume_page_builder_after_output(
                stores,
                diagnostic_effects,
                output_level.list_mutation().take_nodes(),
                crate::diagnostics::ExecutionDiagnosticContext::source_free(context),
            )?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::EjectResidualPage => {
            // TeX82 §1054's `its_all_over` false branch. The stop is already
            // backed up; appending the end-job trio and running §994's
            // `build_page` is all the ejection this step performs. §1005's
            // `@<Check if node p is a new champion breakpoint...@>` decides
            // whether the `-'10000000000` penalty fires §1012's `fire_up`,
            // and §1025 alone ever starts `\output`.
            // Each canonical retry appends a fresh trio. The page builder owns
            // the retry fence because only its journaled transition position
            // can distinguish a legitimate retry after default output, an
            // explicit routine, insertion heldovers, or a dead cycle from an
            // identical-state replay. The old executor boolean stayed set
            // after a prior trio had been consumed and could therefore leave
            // a terminal kern alone forever.
            let progress = stores
                .begin_end_job_ejection()
                .map_err(|_| ExecError::Fatal(FatalError::confusion("end job page progress")))?;
            crate::page_output::append_end_job_contributions(stores);
            crate::page_builder::build_page(stores, diagnostic_effects, &mut self.command)?;
            if !stores.complete_end_job_ejection(progress) {
                return Err(ExecError::Fatal(FatalError::confusion(
                    "end job page progress",
                )));
            }
            Ok(ReplayStep::Continue)
        }
        ColdOperation::IllegalStop { token } => {
            // TeX82 §1051's `privileged`: `\end`/`\dump` below outer
            // vertical mode reports and is discarded, exactly like the other
            // Forbidden cases.
            let context = self.command.output_open_context(stores);
            crate::diagnostics::report_illegal_case_with_context(
                stores,
                diagnostic_effects,
                *token,
                self.modes.current_mode(),
                Some(context),
            )?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::ExtraRightBrace { forgotten: None } => {
            // TeX82 §1068's `bottom_level` arm of `handle_right_brace`.
            let context = self.command.output_open_context(stores);
            crate::error_report::report_error(
                stores,
                diagnostic_effects,
                "Too many }'s",
                &[
                    "You've closed more groups than you opened.",
                    "Such booboos are generally harmless, so keep going.",
                ],
                context,
            )?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::ExtraRightBrace {
            forgotten: Some(forgotten),
        } => {
            // TeX82 §1069's `extra_right_brace` reports and discards the
            // mismatched brace. It does not `unsave` the group it names.
            let context = self.command.output_open_context(stores);
            let mut report = stores.print_err("Extra }, or forgotten ");
            forgotten.print(&mut report);
            report.help(&[
                "I've deleted a group-closing symbol because it seems to be",
                "spurious, as in `$x}$'. But perhaps the } is legitimate and",
                "you forgot something else, as in `\\hbox{$x}'. In such cases",
                "the way to recover is to insert both the forgotten and the",
                "deleted material, e.g., by typing `I$}'.",
            ]);
            report.context(context);
            report.error().defer_recovery(diagnostic_effects)?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::OffSave(closer) => {
            // `scan_off_save` already ran the input recovery (backing up the
            // command behind its chosen closer); this only prints TeX82
            // §1064's report naming what §1065 inserted.
            let context = self.command.output_open_context(stores);
            let mut report = stores.print_err("Missing ");
            closer.print(&mut report);
            report
                .print(" inserted")
                .help(&OFF_SAVE_HELP)
                .context(context);
            report.error().defer_recovery(diagnostic_effects)?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::OffSaveBottomDrop { token } => {
            // TeX82 §1066: "print_err("Extra "); print_cmd_chr(cur_cmd,
            // cur_chr)". `scan_off_save` already dropped the command itself
            // (no backup, nothing to replay); this only names it.
            let name = tex_command::command_token_text(stores, *token);
            let context = self.command.output_open_context(stores);
            crate::error_report::report_error(
                stores,
                diagnostic_effects,
                &format!("Extra {name}"),
                &["Things are pretty mixed up, but I think the worst is over."],
                context,
            )?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::EndMathGroup(kind) => {
            // TeX82 §1186 and §1174's `build_choices` both open with
            // `unsave`. Everything after it -- popping `saved`, `fin_mlist`,
            // and storing the result in the field or branch -- belongs to the
            // scanner that opened the group, so `execute_live_math_group`
            // performs it once its level is gone.
            let aftergroup =
                leave_group_payloads(stores, &mut self.command, diagnostic_effects, *kind)
                    .map_err(|_| ExecError::MissingToken {
                        context: "math group",
                    })?;
            self.schedule_aftergroup_tokens(stores, diagnostic_effects, aftergroup)?;
            if *kind == GroupKind::Math {
                // TeX82 §1186 runs `fin_mlist` in the right-brace command
                // itself, then writes the result through §1153's saved field
                // pointer. This is the ordinary main-control closer for the
                // live group, not a return into a nested executor loop.
                let target = *self.active_math_fields.last().ok_or(ExecError::MissingToken {
                    context: "active math field",
                })?;
                let mut level = crate::box_runtime::commit_current_list(
                    &mut self.modes,
                    stores,
                    diagnostic_effects,
                    self.fuel.fuel_mut(),
                )?;
                let (nodes, incomplete) = {
                    let mut list = level.list_mutation();
                    (list.take_nodes(), list.take_incomplete_fraction())
                };
                let list = finish_math_list(nodes, incomplete, stores)?;
                let field = collapse_singleton_math_group(stores, list);
                fill_math_field_target(&mut self.modes, stores, target, field);
                self.active_math_fields.pop();
            }
            Ok(ReplayStep::Continue)
        }
        ColdOperation::AlignmentRecovery { brace } => {
            let (message, opens_simple_group) = match brace {
                Catcode::BeginGroup => ("Missing { inserted", true),
                Catcode::EndGroup => ("Missing } inserted", false),
                _ => {
                    return Err(ExecError::MissingToken {
                        context: "align_error balancing brace",
                    });
                }
            };
            let context = self.command.output_open_context(stores);
            crate::error_report::report_error(
                stores,
                diagnostic_effects,
                message,
                &[
                    "I've put in what seems to be necessary to fix",
                    "the current column of the current alignment.",
                    "Try to go on, since this might almost work.",
                ],
                context,
            )?;
            self.boxes.recovery_simple_group_pending = opens_simple_group;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::BoxEndGroup {
            ships_out,
            current_line,
        } => {
            // `active_boxes` is the move-only counterpart of TeX82 §1086's
            // saved box context. Keep it resident until every fallible part of
            // `package` has committed: resource suspension rolls back the
            // universe and mode nest, but this replay sidecar intentionally
            // lives outside those transactional roots. Popping it before a
            // pending character run requests its first format-restored font
            // would make the retained `BoxEndGroup` retry consume the next
            // enclosing box and eventually classify the original `}` as an
            // extra right brace.
            let (box_kind, group_kind, packing, leader_kind, shift, has_target) = self.boxes
                .active_boxes
                .last()
                .map(|box_state| {
                    (
                        box_state.kind,
                        box_state.group_kind,
                        box_state.packing,
                        box_state.leader_kind,
                        box_state.shift,
                        box_state.target.is_some(),
                    )
                })
                .ok_or(ExecError::MissingToken {
                    context: "box group",
                })?;
            if let ReplayBoxKind::Insert(class, pre) = box_kind {
                let step = self.finish_insert_or_adjust_group(class, pre, stores, diagnostic_effects)?;
                self.boxes
                    .active_boxes
                    .pop()
                    .expect("successful insert completion retains its active owner");
                return Ok(step);
            }
            // TeX82 §1085's `handle_right_brace` runs `end_graf` (§1096) for
            // `vbox_group` and `vtop_group` -- and only for those two -- before
            // `package`: `hbox_group` and `adjusted_hbox_group` package
            // immediately. A vertical box whose body still has a paragraph open
            // when its closing brace arrives must therefore line-break that
            // paragraph into the box's own vertical list first. Without this,
            // `self.modes.pop()` below took the still-open *horizontal* level for the
            // box body and packaged its hlist material directly, so
            // `\vbox{\noindent A}` produced `\vbox(0.0+0.0)x0.0` holding a bare
            // char node -- and left the box's real internal-vertical level open
            // on the mode nest (`umber2-johp.232`).
            if !box_kind.horizontal() {
                let mut diagnostic_context =
                    command_diagnostic_context(&self.command, self.boxes.output_routine_active);
                // The closing brace can exhaust and retire its source before
                // this cold operation is applied. TeX82 §661 nevertheless
                // uses the brace's live `line` as the ending line of every
                // paragraph pack report, so retain that delivered scalar in
                // `BoxEndGroup` instead of re-reading a now-empty input stack.
                diagnostic_context.current_line = *current_line;
                let mut geometry = pack_geometry_sink(&self.command, &mut self.operation_observations);
                crate::paragraph_end::end_paragraph_with_fuel(
                    &mut self.modes,
                    stores,
                    diagnostic_effects,
                    &mut geometry,
                    diagnostic_context,
                    self.fuel.fuel_mut(),
                )?;
            }
            // TeX82's main-control loop appends every character (and its
            // resolved ligature/kern chain) to the current list synchronously
            // as it is scanned, so by the time `handle_right_brace` reaches
            // `package` (§1086) to `hpack`/`vpack` a finished box, the list
            // is already complete. Umber batches a run of pending horizontal
            // characters (for ligature/kerning/shaping) in
            // `ModeList::pending_hchars` rather than materializing nodes
            // immediately, so any box-body list a `}` is about to freeze must
            // first flush that batch -- exactly like every other site that
            // treats a list as finished (`execute_discretionary_part`,
            // `capture_replay_alignment_cell`, `finish_replay_alignment_row`).
            // Without this, a box whose body ends in a bare character run
            // with no trailing glue/kern/space to force an earlier flush
            // (e.g. `\hbox{c}`, or plain.tex's `\setbox\z@\hbox{#1}` inside
            // `\c`) silently packages an empty list: the pending characters
            // are dropped along with the popped mode level instead of ever
            // becoming node.

            let mut level = crate::box_runtime::commit_current_list(
                &mut self.modes,
                stores,
                diagnostic_effects,
                self.fuel.fuel_mut(),
            )?;
            let children = level.list_mutation().take_nodes();
            // TeX82 §1086 snapshots `d:=box_max_depth` before `unsave`.
            // The box body may assign a local, signed `\boxmaxdepth`; that
            // value governs this package operation even though the assignment
            // is restored before `vpackage` runs.
            let box_max_depth = stores.dimen_param(DimenParam::BOX_MAX_DEPTH);
            // e-TeX 2.6 [23.328]'s `group_warning` runs immediately before
            // every `unsave`, including §1086's hbox/vbox packaging path.
            // Keeping the hook here preserves save-stack order when one
            // nested source closes both a box group and a conditional.
            self.warn_cross_file_group_close(stores, diagnostic_effects);
            let aftergroup = leave_group_payloads(
                stores,
                &mut self.command,
                diagnostic_effects,
                group_kind,
            )
            .map_err(|_| ExecError::MissingToken {
                context: "box group",
            })?;
            self.schedule_aftergroup_tokens(stores, diagnostic_effects, aftergroup)?;
            // TeX82 §1086 restores the box group before it calls `hpack` or
            // `vpack`. Besides putting §283's tracing-restores lines ahead of
            // §660/§674 diagnostics, this makes the enclosing h/v badness,
            // fuzz, and overfull-rule parameters authoritative. Max depth is
            // the exception: `package` saved it above before `unsave`.
            let node = if box_kind.horizontal() {
                let diagnostic_context = self.pack_context();
                let mut geometry = pack_geometry_sink(&self.command, &mut self.operation_observations);
                Node::HList(crate::box_runtime::hpack_with_overfull_rule(
                    stores,
                    diagnostic_effects,
                    &mut geometry,
                    &diagnostic_context,
                    children,
                    packing,
                ))
            } else {
                Node::VList(match box_kind {
                    ReplayBoxKind::VBox | ReplayBoxKind::VCenter => {
                        let diagnostic_context = self.pack_context();
                        let mut params = crate::packing_params::vpack_params(stores);
                        params.box_max_depth = box_max_depth;
                        let mut geometry = pack_geometry_sink(&self.command, &mut self.operation_observations);
                        crate::packing_params::vpack(
                            stores,
                            diagnostic_effects,
                            &mut geometry,
                            &diagnostic_context,
                            children,
                            packing,
                            params,
                        )
                        .node
                    }
                    ReplayBoxKind::VTop => {
                        let diagnostic_context = self.pack_context();
                        let mut params = crate::packing_params::vpack_params(stores);
                        params.box_max_depth = box_max_depth;
                        let mut geometry = pack_geometry_sink(&self.command, &mut self.operation_observations);
                        crate::packing_params::vtop(
                            stores,
                            diagnostic_effects,
                            &mut geometry,
                            &diagnostic_context,
                            children,
                            packing,
                            params,
                        )
                        .node
                    }
                    ReplayBoxKind::HBox => unreachable!("horizontal box was handled above"),
                    ReplayBoxKind::Insert(_, _) => unreachable!(
                        "insert/adjust bodies return through finish_insert_or_adjust_group above"
                    ),
                })
            };
            // TeX82 §1168's `vcenter_group` case of `handle_right_brace`:
            //
            //     vcenter_group: begin end_graf; unsave; save_ptr:=save_ptr-2;
            //       p:=vpack(link(head),saved(1),saved(0)); pop_nest;
            //       tail_append(new_noad); type(tail):=vcenter_noad;
            //       math_type(nucleus(tail)):=sub_box; info(nucleus(tail)):=p;
            //       end;
            //
            // The packaged box becomes a `vcenter_noad` nucleus on the
            // enclosing mlist. It never reaches §1075's `box_end`: §1073's
            // `scan_box` admits only `cur_cmd=make_box`, so a `\vcenter` can
            // be neither a `\setbox` target, a `\shipout` operand, a leader
            // payload, nor a `\raise`/`\lower` operand, and the whole box
            // context every other branch below classifies is inapplicable.
            if box_kind == ReplayBoxKind::VCenter {
                let boxed = stores.publish_page_nodes(vec![node]);
                self.modes.current_list_mutation().push(
                    stores,
                    Node::MathNoad(MathNoad::new(NoadKind::VCenter, MathField::SubBox(boxed))),
                );
                self.boxes
                    .active_boxes
                    .pop()
                    .expect("successful vcenter completion retains its active owner");
                return Ok(ReplayStep::Continue);
            }
            if let Some(kind) = leader_kind {
                let payload =
                    crate::box_runtime::payload_from_node(node).ok_or(ExecError::MissingToken {
                        context: "leader box payload",
                    })?;
                self.boxes.pending_leader = Some((kind, payload));
                self.boxes
                    .active_boxes
                    .pop()
                    .expect("successful leader completion retains its active owner");
            } else if *ships_out {
                self.boxes
                    .active_boxes
                    .pop()
                    .expect("successful shipout packaging retains its active owner");
                self.shipout_node_now(node, stores, diagnostic_effects, resource_provider)?;
            } else if has_target {
                let target = self.boxes
                    .active_boxes
                    .pop()
                    .expect("successful setbox packaging retains its active owner")
                    .target
                    .expect("setbox completion retains its target");
                let boxed = stores.publish_page_nodes(vec![node]);
                self.commit_set_box_target(target, Some(boxed), stores, diagnostic_effects);
            } else {
                // TeX82 §1076's `box_end` branch for an ordinary
                // (non-register, non-shipout, non-leader) box appends the
                // freshly built box to whatever list is currently open,
                // exactly like `\box<n>` (`box_end`'s `BoxContext::Append`
                // above): baseline-skip insertion, migration extraction, and
                // (in outer vertical mode) page-builder contribution all
                // apply. A bare `self.modes.current_list_mutation().push(node)` here
                // bypassed all of that, silently dropping every standalone
                // `\hbox`/`\vbox`/`\vtop` (and macros built on them, such as
                // plain.tex's `\centerline`) appended directly in vertical
                // mode: the node landed in the mode-nest list rather than the
                // page contribution list the page builder actually drains.
                //
                // TeX82 §1073's box-shift prefixes (`\raise`/`\lower`/
                // `\moveleft`/`\moveright`) reach exactly this branch: their
                // wrapped `\hbox`/`\vbox`/`\vtop` can never itself be a
                // `\setbox` target, a `\shipout` operand, or a leader payload
                // (`scan_box`'s `cur_cmd=make_box` requirement excludes
                // `vmove`/`hmove`), so `box_state.shift` is only ever set
                // here.
                let mut node = node;
                if let Some(shift) = shift {
                    crate::box_runtime::apply_box_shift_delta(&mut node, shift.delta)?;
                }
                self.boxes
                    .active_boxes
                    .pop()
                    .expect("successful box append retains its active owner");
                crate::box_runtime::append_box_node_to_current_list(
                    &mut self.modes,
                    stores,
                    diagnostic_effects,
                    node,
                    self.fuel.fuel_mut(),
                )?;
                crate::vertical::build_page_if_outer_vertical(
                    &self.modes,
                    stores,
                    diagnostic_effects,
                    &mut self.command,
                )?;
            }
            Ok(ReplayStep::Continue)
        }
        ColdOperation::BeginAlignment { vertical, owner } => {
            // TeX82 §774's display-math entry accepts an alignment only when
            // the current formula is empty. `flush_math` owns both the
            // material and an incomplete fraction before `push_nest` opens
            // the alignment list; retaining either here makes §812's display
            // alignment handoff collide with pre-alignment math material.
            if self.modes.current_mode() == Mode::DisplayMath {
                let has_formula = !self.modes.current_list().nodes(stores).is_empty()
                    || self.modes.current_list().incomplete_fraction().is_some();
                if has_formula {
                    let primitive = if *vertical { "\\valign" } else { "\\halign" };
                    let context = self.command.output_open_context(stores);
                    let mut report = stores.print_err(&format!("Improper {primitive} inside $$'s"));
                    report.help(&[
                        "Displays can use special alignments (like \\eqalignno)",
                        "only if nothing but the alignment itself is between $$'s.",
                        "So I've deleted the formulas that preceded this alignment.",
                    ]);
                    report.context(context);
                    report.error().defer_recovery(diagnostic_effects)?;
                    let mut list = self.modes.current_list_mutation();
                    list.take_nodes();
                    list.take_incomplete_fraction();
                }
            }
            if let Some(outer) = self.active_alignment.take() {
                self.command
                    .apply_alignment_request(stores, AlignmentRequest::Suspend(outer.identity))
                    .map_err(|_| ExecError::MissingToken {
                        context: "nested alignment suspension",
                    })?;
                self.boxes.suspended_alignments.push(outer);
            }
            let identity = AlignmentIdentity::new(self.next_alignment_identity);
            self.next_alignment_identity = self.next_alignment_identity.wrapping_add(1);
            self.command
                .apply_alignment_request(stores, AlignmentRequest::Begin(identity))
                .map_err(|_| ExecError::MissingToken {
                    context: "alignment lifecycle",
                })?;
            let tabskip_id = stores.glue_param(GlueParam::TAB_SKIP);
            let default_tabskip = tex_state::node::GlueValue {
                spec: tabskip_id.map_or(GlueSpec::ZERO, |id| stores.glue(id)),
                origin: if tabskip_id.is_none() {
                    tex_state::node::GlueSpecOrigin::SharedZero
                } else {
                    tex_state::node::GlueSpecOrigin::Owned
                },
            };
            self.active_alignment = Some(ActiveReplayAlignment {
                identity,
                kind: if *vertical {
                    AlignmentKind::VAlign
                } else {
                    AlignmentKind::HAlign
                },
                owner: *owner,
                packing: AlignmentPackSpec::Natural,
                columns: Vec::new(),
                repeat_start: None,
                column: 0,
                preamble_opening_pending: true,
                preamble_start_pending: false,
                cell_opening_pending: false,
                next_cell_opening_pending: false,
                align_peek_pending: false,
                align_peek_after_noalign: false,
                noalign_open: false,
                captured_row_count: 0,
                captured_cell_count: 0,
                tabskips: vec![default_tabskip],
                default_tabskip,
                row_migrations: tex_state::page_node_arena::PageListId::empty(),
                cell_span: 1,
                row_open: false,
                cell_open: false,
            });
            // TeX82 §774's `init_align` runs `push_nest` and then only
            // *negates* an ordinary vertical mode, so the alignment's own
            // list inherits that list's `aux` (`prev_depth`). Display math is
            // the deliberate exception: its `aux` is `incompleat_noad`, so
            // §774 reaches through it to `nest[nest_ptr-2].aux_field.sc`, the
            // enclosing vertical list's `prev_depth`. Umber's independent
            // mode levels do not copy either value on push, so select the
            // canonical source explicitly before opening the alignment.
            let enclosing_prev_depth = if self.modes.current_mode() == Mode::DisplayMath {
                self.modes.enclosing_vertical_prev_depth()
            } else {
                self.modes.current_list().prev_depth()
            };
            self.modes.push_at_line(
                replay_alignment_mode(if *vertical {
                    AlignmentKind::VAlign
                } else {
                    AlignmentKind::HAlign
                }),
                i32::try_from(self.command.current_file_line_number()).unwrap_or(i32::MAX),
            )?;
            if let Some(prev_depth) = enclosing_prev_depth {
                self.modes.current_list_mutation().set_prev_depth(prev_depth);
            }
            Ok(ReplayStep::Continue)
        }
        ColdOperation::AlignmentPreambleOpening { alignment, packing } => {
            self.command
                .apply_alignment_request(stores, AlignmentRequest::Preamble(*alignment))
                .map_err(|_| ExecError::MissingToken {
                    context: "alignment preamble lifecycle",
                })?;
            if let Some(active) = self.active_alignment.as_mut()
                && active.identity == *alignment
            {
                active.packing = alignment_pack_spec(*packing);
                active.preamble_opening_pending = false;
                active.preamble_start_pending = true;
            }
            // TeX82 §774's `init_align` reaches the preamble through §645's
            // `scan_spec(align_group,false)`, whose `new_save_level(c)` opens
            // the save level that brackets the alignment as a whole. §800's
            // `fin_align` removes it with the second of its two `unsave`s.
            enter_group(
                stores,
                &mut self.command,
                diagnostic_effects,
                GroupKind::Align,
            );
            Ok(ReplayStep::Continue)
        }
        ColdOperation::AlignmentPreambleStart { alignment } => {
            // `init_row` reaches `align_peek` before `init_col` selects the
            // first cell. Keep the first pair validated here, but defer
            // `BeginCell` until that lookahead has classified the next token.
            // In particular, a recovered preamble may be followed directly
            // by `}`, which `align_peek` passes to `fin_align`.
            debug_assert!(
                self.active_alignment.as_ref().is_some_and(
                    |active| active.identity == *alignment && !active.columns.is_empty()
                )
            );
            // TeX82 §774 closes `init_align` with a second
            // `new_save_level(align_group)`, the level that brackets one
            // alignment *entry*. §791's `fin_col` replaces it at every `&`,
            // `\\span`-free column end, and `\\cr`, so an assignment made in a
            // cell -- `\\bf`, `\\tt`, a `\\fam`, any local register -- is
            // restored before the next entry begins. §800's first `unsave`
            // removes the last one.
            enter_group(
                stores,
                &mut self.command,
                diagnostic_effects,
                GroupKind::Align,
            );
            // §774 then runs
            // `if every_cr<>null then begin_token_list(every_cr,every_cr_text)`
            // before its own `align_peek`, exactly as §799 does at every later
            // row boundary. The push follows the entry save level, so the hook
            // is scoped to the entry it opens.
            schedule_everycr(&mut self.command, stores);
            Ok(ReplayStep::Continue)
        }
        ColdOperation::BeginNoAlign { alignment } => {
            let active = self.active_alignment
                .as_mut()
                .filter(|active| active.identity == *alignment)
                .ok_or(ExecError::MissingToken {
                    context: "active replay alignment",
                })?;
            active.align_peek_pending = false;
            active.noalign_open = true;
            enter_group(
                stores,
                &mut self.command,
                diagnostic_effects,
                GroupKind::NoAlign,
            );
            // TeX82 §785 leaves the alignment's own mode level in place when
            // `\noalign` opens. It calls `normal_paragraph` only for an
            // h-alignment's internal-vertical mode; a v-alignment is already
            // in restricted horizontal mode, but that level is the alignment
            // list itself, not a paragraph to pop.
            if self.modes.current_mode() == Mode::InternalVertical {
                crate::paragraph_end::normal_paragraph(&mut self.modes, stores, diagnostic_effects);
            }
            Ok(ReplayStep::Continue)
        }
        ColdOperation::AlignmentPeekCell { alignment, omit } => {
            let active = self.active_alignment
                .as_mut()
                .filter(|active| active.identity == *alignment)
                .ok_or(ExecError::MissingToken {
                    context: "active replay alignment",
                })?;
            let templates =
                active
                    .columns
                    .get(active.column)
                    .cloned()
                    .ok_or(ExecError::MissingToken {
                        context: "next alignment preamble column",
                    })?;
            self.command
                .begin_prepared_alignment_cell(*alignment, templates)
                .map_err(|_| ExecError::MissingToken {
                    context: "alignment next-row lifecycle",
                })?;
            begin_replay_alignment_cell(active, &mut self.modes, stores, diagnostic_effects)?;
            active.align_peek_pending = false;
            if *omit {
                self.command
                    .apply_alignment_request(
                        stores,
                        AlignmentRequest::PrepareCellLookahead(*alignment),
                    )
                    .map_err(|_| ExecError::MissingToken {
                        context: "alignment omit lookahead lifecycle",
                    })?;
                self.command
                    .apply_alignment_request(
                        stores,
                        AlignmentRequest::InstallOmitCellTemplate(*alignment),
                    )
                    .map_err(|_| ExecError::MissingToken {
                        context: "alignment omit-cell lifecycle",
                    })?;
            } else {
                // TeX82 §37 now calls `init_col`, which immediately pushes
                // the selected u-template above the command backed up by
                // `align_peek`. A second lookahead would re-deliver that
                // command before the template is installed.
                self.command
                    .apply_alignment_request(
                        stores,
                        AlignmentRequest::InstallCellTemplate(*alignment),
                    )
                    .map_err(|_| ExecError::MissingToken {
                        context: "alignment next-row cell-template lifecycle",
                    })?;
            }
            Ok(ReplayStep::Continue)
        }
        ColdOperation::NoAlignEndGroup { alignment } => {
            let active = self.active_alignment
                .as_mut()
                .filter(|active| active.identity == *alignment)
                .ok_or(ExecError::MissingToken {
                    context: "active replay alignment",
                })?;
            if !active.noalign_open {
                return Err(ExecError::MissingToken {
                    context: "noalign group",
                });
            }
            active.noalign_open = false;
            active.align_peek_pending = true;
            active.align_peek_after_noalign = true;
            // TeX82 §1133's whole `no_align_group` case of `handle_right_brace`
            // is `end_graf; unsave; align_peek`. A `\noalign` body is ordinary
            // internal vertical material, so anything horizontal in it (a
            // character, an `\hskip`, an `\indent`) starts a paragraph through
            // §1090 exactly as it would anywhere else in vertical mode, and the
            // closing brace is what line-breaks it back onto the alignment's own
            // vertical list. Without `end_graf` the paragraph stayed open across
            // the brace, so the following rows were built on the horizontal
            // level and `fin_align` popped that level instead of the alignment
            // (`umber2-usol`).
            let diagnostic_context =
                command_diagnostic_context(&self.command, self.boxes.output_routine_active);
            let mut geometry = pack_geometry_sink(&self.command, &mut self.operation_observations);
            crate::paragraph_end::end_paragraph_with_fuel(
                &mut self.modes,
                stores,
                diagnostic_effects,
                &mut geometry,
                diagnostic_context,
                self.fuel.fuel_mut(),
            )?;
            leave_group_payloads(
                stores,
                &mut self.command,
                diagnostic_effects,
                GroupKind::NoAlign,
            )
            .map_err(|_| ExecError::MissingToken {
                context: "noalign group",
            })?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::AlignmentCellOpening { alignment, opening } => {
            self.command
                .apply_alignment_request(
                    stores,
                    match opening {
                        AlignmentCellOpening::Template => {
                            AlignmentRequest::InstallCellTemplate(*alignment)
                        }
                        AlignmentCellOpening::Omit => {
                            AlignmentRequest::InstallOmitCellTemplate(*alignment)
                        }
                    },
                )
                .map_err(|_| ExecError::MissingToken {
                    context: "alignment cell-template lifecycle",
                })?;
            if let Some(active) = self.active_alignment.as_mut()
                && active.identity == *alignment
            {
                active.cell_opening_pending = false;
                active.next_cell_opening_pending = false;
            }
            Ok(ReplayStep::Continue)
        }
        ColdOperation::AlignmentCellFinish { alignment } => {
            if matches!(
                self.modes.current_mode(),
                Mode::Horizontal | Mode::RestrictedHorizontal
            ) {
                crate::box_runtime::flush_pending_hchars_with_fuel(
                    &mut self.modes,
                    stores,
                    diagnostic_effects,
                    self.fuel.fuel_mut(),
                )?;
            }
            let mut processor = self.processor_without_facts(stores, diagnostic_effects);
            let finished = processor
                .finish_alignment_cell(*alignment)
                .map_err(command_error);
            drop(processor);
            let finished = finished?;
            self.begin_next_replay_alignment_cell(*alignment, finished.delimiter, finished.delimiter_line, stores, diagnostic_effects)?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::AlignmentFinish {
            alignment,
            current_line,
        } => {
            if self.active_alignment.as_ref().map(|active| active.identity) != Some(*alignment) {
                return Err(ExecError::MissingToken {
                    context: "active replay alignment",
                });
            }
            // TeX82 §800's `fin_align` opens with two `unsave`s -- "that
            // |align_group| was for individual entries", then "that
            // |align_group| was for the whole alignment" -- before it
            // determines the column widths and packages the prototype box.
            let entry_aftergroup = leave_fin_align_save_level(
                &mut self.command,
                diagnostic_effects,
                stores,
                "align1",
            )?;
            let alignment_aftergroup = leave_fin_align_save_level(
                &mut self.command,
                diagnostic_effects,
                stores,
                "align0",
            )?;
            let active = self.active_alignment
                .as_mut()
                .expect("active replay alignment was checked");
            let error_context = self.command.output_open_context(stores);
            let mut geometry = pack_geometry_sink(&self.command, &mut self.operation_observations);
            finish_replay_alignment(
                active,
                &mut self.modes,
                stores,
                diagnostic_effects,
                &mut geometry,
                self.fuel.fuel_mut(),
                AlignmentFinishSite::new(&error_context, *current_line),
            )?;
            self.schedule_aftergroup_tokens(stores, diagnostic_effects, entry_aftergroup)?;
            self.schedule_aftergroup_tokens(stores, diagnostic_effects, alignment_aftergroup)?;
            self.command
                .apply_alignment_request(stores, AlignmentRequest::Finish(*alignment))
                .map_err(|_| ExecError::MissingToken {
                    context: "alignment finish lifecycle",
                })?;
            self.active_alignment = None;
            if let Some(outer) = self.boxes.suspended_alignments.pop() {
                self.command
                    .apply_alignment_request(stores, AlignmentRequest::Resume(outer.identity))
                    .map_err(|_| ExecError::MissingToken {
                        context: "nested alignment resumption",
                    })?;
                self.active_alignment = Some(outer);
            }
            Ok(ReplayStep::Continue)
        }
        ColdOperation::Paragraph { current_line } => {
            if matches!(
                self.modes.current_mode(),
                Mode::Vertical | Mode::InternalVertical
            ) {
                crate::paragraph_end::normal_paragraph(&mut self.modes, stores, diagnostic_effects);
                crate::vertical::build_page_if_outer_vertical(
                    &self.modes,
                    stores,
                    diagnostic_effects,
                    &mut self.command,
                )?;
            } else {
                let mut diagnostic_context =
                    command_diagnostic_context(&self.command, self.boxes.output_routine_active);
                diagnostic_context.current_line = *current_line;
                let mut geometry = pack_geometry_sink(&self.command, &mut self.operation_observations);
                crate::paragraph_end::end_paragraph_with_fuel(
                    &mut self.modes,
                    stores,
                    diagnostic_effects,
                    &mut geometry,
                    diagnostic_context,
                    self.fuel.fuel_mut(),
                )?;
            }
            Ok(ReplayStep::Continue)
        }
        // TeX82 §1137 and §1193 need the mode nest, the save stack, and the
        // command processor's token-list scheduling together, so
        // `MainControl::apply_host_owned_step` applies this step for
        // every delivery entry point before `apply_cold_operation` runs.
        ColdOperation::MathShift { pairing } => {
            self.apply_math_shift(*pairing, stores, diagnostic_effects, resource_provider)
        }
        ColdOperation::ParagraphStart => {
            start_paragraph(
                &mut self.command,
                &mut self.modes,
                stores,
                diagnostic_effects,
                true,
            )?;
            Ok(ReplayStep::Continue)
        }
        ColdOperation::Character {
            ch,
            cat,
            origin,
            suppress_left_boundary,
        } => {
            if matches!(self.modes.current_mode(), Mode::Math | Mode::DisplayMath) {
                if !matches!(cat, Catcode::Space) {
                    // TeX82 §1154's `mmode+letter,mmode+other_char:
                    // self.set_math_char(ho(math_code(cur_chr)))`.
                    self.set_math_char(*ch, *origin, stores, diagnostic_effects)?;
                }
                return Ok(ReplayStep::Continue);
            }
            match cat {
                // TeX82 §1045's `any_mode(relax),vmode+spacer,mmode+spacer,
                // mmode+no_boundary:do_nothing` leaves vertical mode
                // untouched by an ordinary space; only `start_par`, a
                // letter/other/char_num/char_given, or an explicit
                // box/rule/etc. triggers `new_graf` via §1090's
                // `back_input; new_graf(true)`. A space therefore never
                // itself opens a paragraph here.
                Catcode::Space => {
                    if matches!(
                        self.modes.current_mode(),
                        Mode::Horizontal | Mode::RestrictedHorizontal
                    ) {
                        crate::box_runtime::append_space_with_fuel(
                            &mut self.modes,
                            stores,
                            diagnostic_effects,
                            self.fuel.fuel_mut(),
                        )?;
                    }
                }
                Catcode::Letter | Catcode::Other => {
                    if matches!(
                        self.modes.current_mode(),
                        Mode::Vertical | Mode::InternalVertical
                    ) {
                        start_paragraph(
                            &mut self.command,
                            &mut self.modes,
                            stores,
                            diagnostic_effects,
                            true,
                        )?;
                    }
                    self.modes
                        .current_list_mutation()
                        .set_no_boundary(*suppress_left_boundary);
                    crate::box_runtime::append_character_with_fuel(
                        &mut self.modes,
                        stores,
                        diagnostic_effects,
                        *ch,
                        *origin,
                        self.command.profile() == CommandProfile::ETEX26,
                        self.fuel.fuel_mut(),
                    )?;
                }
                _ => unreachable!("canonical character scan restricts catcodes"),
            }
            Ok(ReplayStep::Continue)
        }
        // `apply_operation` consumes the command-owned episodes inside the
        // direct operation. Observed replay is not an alternate production
        // execution path, so reaching these arms is an invariant.
        ColdOperation::DiscretionaryOpening(opening) => {
            self.begin_discretionary(*opening, stores, diagnostic_effects)
        }
        ColdOperation::DiscretionaryPartEnd => {
            self.finish_discretionary_part(stores, diagnostic_effects, resource_provider)
        }
        ColdOperation::DiscretionaryHyphen { origin } => {
            self.apply_discretionary_hyphen(*origin, stores, diagnostic_effects)
        }
        ColdOperation::Accent(accent) => {
            let accent = *accent;
            self.with_transient_command_snapshot(stores, |this, stores| {
                this.apply_accent(accent, stores, diagnostic_effects, resource_provider)
            })
        }
    }
}
}
