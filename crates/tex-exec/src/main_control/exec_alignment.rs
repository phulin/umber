//! Direct scan-and-apply execution for alignment lifecycle, preamble, peek, and cell steps.

use super::*;

#[derive(Clone, Copy)]
enum AlignmentPhase {
    Opening,
    Start { owner: Option<Symbol> },
    CellOpening,
    NextCellOpening,
    AlignPeek { after_noalign: bool },
    NoAlignBody,
    CellDelivery,
}

impl MainControl {
    fn next_alignment_phase(&mut self) -> Option<(AlignmentIdentity, AlignmentPhase)> {
        let active = self.active_alignment.as_mut()?;
        if active.preamble_opening_pending {
            Some((active.identity, AlignmentPhase::Opening))
        } else if active.preamble_start_pending {
            Some((
                active.identity,
                AlignmentPhase::Start {
                    owner: active.owner,
                },
            ))
        } else if active.cell_opening_pending {
            Some((active.identity, AlignmentPhase::CellOpening))
        } else if active.next_cell_opening_pending {
            Some((active.identity, AlignmentPhase::NextCellOpening))
        } else if active.align_peek_pending {
            let after_noalign = active.align_peek_after_noalign;
            active.align_peek_after_noalign = false;
            Some((active.identity, AlignmentPhase::AlignPeek { after_noalign }))
        } else if active.noalign_open {
            Some((active.identity, AlignmentPhase::NoAlignBody))
        } else {
            Some((active.identity, AlignmentPhase::CellDelivery))
        }
    }

    /// Executes `FetchedStep::AlignmentOrDisplayTail` directly without `ColdOperation`.
    pub(super) fn execute_alignment_or_display_tail(
        &mut self,
        mut output_start: OperationOutputStart,
        stores: &mut Universe,
        diagnostic_effects: &mut DiagnosticEffects,
        resource_provider: &mut Option<&mut dyn ResourceProvider>,
    ) -> Result<ReplayStep, TypedOperationError> {
        self.ensure_primitive_handles(stores);
        if self.enter_main_control(stores) {
            publish_named_token_list_pushes(
                &mut self.command,
                stores,
                diagnostic_effects,
                &mut self.operation_observations,
            );
        }
        let mode = self.modes.current_mode();
        if mode == Mode::DisplayMath && self.modes.current_list().has_display_alignment() {
            return self.execute_display_alignment_tail(
                output_start,
                stores,
                diagnostic_effects,
                resource_provider,
            );
        }
        let (alignment, phase) = self
            .next_alignment_phase()
            .expect("alignment delivery owns an active alignment");
        let innermost_group = stores.innermost_group_kind();

        match phase {
            AlignmentPhase::Opening => {
                self.main_loop_active = false;
                let (packing, trace_printed) = self.run_alignment_scan(
                    stores,
                    diagnostic_effects,
                    resource_provider,
                    |p, shown_mode| {
                        prepare_command_trace(p, mode, shown_mode);
                        let packing = p.scan_alignment_preamble_opening().map_err(command_error)?;
                        Ok((packing, p.command_trace_printed()))
                    },
                )?;
                if trace_printed {
                    self.shown_mode = Some(mode);
                }
                self.command
                    .apply_alignment_request(stores, AlignmentRequest::Preamble(alignment))
                    .map_err(|_| {
                        TypedOperationError::Application(ExecError::MissingToken {
                            context: "alignment preamble lifecycle",
                        })
                    })?;
                if let Some(active) = self.active_alignment.as_mut()
                    && active.identity == alignment
                {
                    active.packing = alignment_pack_spec(packing);
                    active.preamble_opening_pending = false;
                    active.preamble_start_pending = true;
                }
                enter_group(
                    stores,
                    &mut self.command,
                    diagnostic_effects,
                    GroupKind::Align,
                );
                self.finish_step_outcome(
                    StepOutcome::done(),
                    output_start,
                    stores,
                    diagnostic_effects,
                )
            }
            AlignmentPhase::Start { owner } => {
                self.main_loop_active = false;
                let trace_printed = self.run_alignment_scan(
                    stores,
                    diagnostic_effects,
                    resource_provider,
                    |p, shown_mode| {
                        prepare_command_trace(p, mode, shown_mode);
                        p.begin_alignment_preamble_scan(owner)
                            .map_err(command_error)?;
                        Ok(p.command_trace_printed())
                    },
                )?;
                if trace_printed {
                    self.shown_mode = Some(mode);
                }
                let preamble = self
                    .command
                    .take_completed_alignment_preamble(alignment)
                    .map_err(|_| {
                        TypedOperationError::Resource(ExecError::MissingToken {
                            context: "completed alignment preamble",
                        })
                    })?;
                let mut columns = Vec::with_capacity(preamble.columns.len());
                for templates in preamble.columns {
                    let u_template = templates
                        .u_template
                        .as_deref()
                        .map(|words| stores.allocate_token_list(words))
                        .transpose()
                        .map_err(|_| {
                            TypedOperationError::Resource(ExecError::MissingToken {
                                context: "alignment u-template allocation",
                            })
                        })?;
                    let v_template =
                        stores
                            .allocate_token_list(&templates.v_template)
                            .map_err(|_| {
                                TypedOperationError::Resource(ExecError::MissingToken {
                                    context: "alignment v-template allocation",
                                })
                            })?;
                    columns.push(PreparedAlignmentCellTemplates {
                        u_template,
                        v_template,
                    });
                }
                if columns.is_empty() {
                    return Err(TypedOperationError::Application(ExecError::MissingToken {
                        context: "first alignment preamble column",
                    }));
                }
                let active = self
                    .active_alignment
                    .as_mut()
                    .filter(|active| active.identity == alignment)
                    .ok_or(TypedOperationError::Application(ExecError::MissingToken {
                        context: "active alignment preamble",
                    }))?;
                active.columns = columns;
                active.tabskips = preamble.tabskips;
                active.default_tabskip = preamble.default_tabskip;
                active.repeat_start = preamble.repeat_start;
                active.column = 0;
                active.preamble_start_pending = false;
                active.align_peek_pending = true;

                enter_group(
                    stores,
                    &mut self.command,
                    diagnostic_effects,
                    GroupKind::Align,
                );
                schedule_everycr(&mut self.command, stores);
                let mut outcome = StepOutcome::done();
                if let Some(obs) = self.command.alignment_cell_begin_observation() {
                    outcome
                        .extra_observations
                        .push(CommandObservation::Alignment(obs));
                }
                self.finish_step_outcome(outcome, output_start, stores, diagnostic_effects)
            }
            AlignmentPhase::CellOpening | AlignmentPhase::NextCellOpening => {
                self.main_loop_active = false;
                let next = matches!(phase, AlignmentPhase::NextCellOpening);
                let opening = self.run_alignment_scan(
                    stores,
                    diagnostic_effects,
                    resource_provider,
                    |p, _| {
                        if next {
                            p.scan_alignment_next_cell_opening().map_err(command_error)
                        } else {
                            p.scan_alignment_cell_opening().map_err(command_error)
                        }
                    },
                )?;
                self.command
                    .apply_alignment_request(
                        stores,
                        match opening {
                            AlignmentCellOpening::Template => {
                                AlignmentRequest::InstallCellTemplate(alignment)
                            }
                            AlignmentCellOpening::Omit => {
                                AlignmentRequest::InstallOmitCellTemplate(alignment)
                            }
                        },
                    )
                    .map_err(|_| {
                        TypedOperationError::Application(ExecError::MissingToken {
                            context: "alignment cell-template lifecycle",
                        })
                    })?;
                if let Some(active) = self.active_alignment.as_mut()
                    && active.identity == alignment
                {
                    active.cell_opening_pending = false;
                    active.next_cell_opening_pending = false;
                }
                let mut outcome = StepOutcome::done();
                self.push_cell_template_observations(
                    alignment,
                    matches!(opening, AlignmentCellOpening::Omit),
                    &mut outcome.extra_observations,
                );
                self.finish_step_outcome(outcome, output_start, stores, diagnostic_effects)
            }
            AlignmentPhase::AlignPeek { after_noalign } => {
                self.main_loop_active = false;
                enum PeekResult {
                    BeginNoAlign,
                    Restart,
                    Finish(u32),
                    Cell { omit: bool },
                }
                let peek = self.run_alignment_scan(
                    stores,
                    diagnostic_effects,
                    resource_provider,
                    |p, _| {
                        p.begin_alignment_peek(after_noalign)
                            .map_err(command_error)?;
                        let lookahead = p
                            .next_alignment_lookahead()
                            .map_err(command_error)?
                            .ok_or(ExecError::MissingToken {
                                context: "alignment lookahead",
                            })?;
                        match lookahead.command().meaning() {
                            ResolvedMeaning::Static(Meaning::UnexpandablePrimitive(
                                UnexpandablePrimitive::NoAlign,
                            )) => {
                                let _ = p.commit_alignment_lookahead_delivery(lookahead);
                                p.scan_alignment_noalign_opening().map_err(command_error)?;
                                Ok(PeekResult::BeginNoAlign)
                            }
                            ResolvedMeaning::Static(Meaning::UnexpandablePrimitive(
                                UnexpandablePrimitive::CrCr,
                            )) => {
                                let _ = p.commit_alignment_lookahead_delivery(lookahead);
                                Ok(PeekResult::Restart)
                            }
                            ResolvedMeaning::Static(Meaning::CharToken {
                                cat: Catcode::EndGroup,
                                ..
                            }) => {
                                let cmd = p.commit_alignment_lookahead_delivery(lookahead);
                                let current_line = cmd
                                    .direct_source_line_number()
                                    .unwrap_or_else(|| p.current_file_line_number());
                                Ok(PeekResult::Finish(current_line))
                            }
                            ResolvedMeaning::Static(Meaning::UnexpandablePrimitive(
                                UnexpandablePrimitive::Omit,
                            )) => {
                                let _ = p.commit_alignment_lookahead_delivery(lookahead);
                                Ok(PeekResult::Cell { omit: true })
                            }
                            _ => {
                                p.back_alignment_lookahead(lookahead)
                                    .map_err(command_error)?;
                                Ok(PeekResult::Cell { omit: false })
                            }
                        }
                    },
                )?;
                let outcome = match peek {
                    PeekResult::BeginNoAlign => {
                        let active = self
                            .active_alignment
                            .as_mut()
                            .filter(|active| active.identity == alignment)
                            .ok_or(TypedOperationError::Application(ExecError::MissingToken {
                                context: "active replay alignment",
                            }))?;
                        active.align_peek_pending = false;
                        active.noalign_open = true;
                        enter_group(
                            stores,
                            &mut self.command,
                            diagnostic_effects,
                            GroupKind::NoAlign,
                        );
                        if self.modes.current_mode() == Mode::InternalVertical {
                            crate::paragraph_end::normal_paragraph(
                                &mut self.modes,
                                stores,
                                diagnostic_effects,
                            );
                        }
                        StepOutcome::done()
                    }
                    PeekResult::Restart => {
                        let active = self
                            .active_alignment
                            .as_mut()
                            .filter(|active| active.identity == alignment)
                            .ok_or(TypedOperationError::Application(ExecError::MissingToken {
                                context: "alignment restart lookahead",
                            }))?;
                        active.align_peek_pending = true;
                        active.align_peek_after_noalign = true;
                        StepOutcome::done()
                    }
                    PeekResult::Finish(current_line) => self.apply_alignment_finish(
                        alignment,
                        current_line,
                        stores,
                        diagnostic_effects,
                    )?,
                    PeekResult::Cell { omit } => {
                        let active = self
                            .active_alignment
                            .as_mut()
                            .filter(|active| active.identity == alignment)
                            .ok_or(TypedOperationError::Application(ExecError::MissingToken {
                                context: "active replay alignment",
                            }))?;
                        let templates = active.columns.get(active.column).cloned().ok_or(
                            TypedOperationError::Application(ExecError::MissingToken {
                                context: "next alignment preamble column",
                            }),
                        )?;
                        self.command
                            .begin_prepared_alignment_cell(alignment, templates)
                            .map_err(|_| {
                                TypedOperationError::Application(ExecError::MissingToken {
                                    context: "alignment next-row lifecycle",
                                })
                            })?;
                        begin_replay_alignment_cell(
                            active,
                            &mut self.modes,
                            stores,
                            diagnostic_effects,
                        )
                        .map_err(TypedOperationError::Application)?;
                        active.align_peek_pending = false;
                        if omit {
                            self.command
                                .apply_alignment_request(
                                    stores,
                                    AlignmentRequest::PrepareCellLookahead(alignment),
                                )
                                .map_err(|_| {
                                    TypedOperationError::Application(ExecError::MissingToken {
                                        context: "alignment omit lookahead lifecycle",
                                    })
                                })?;
                            self.command
                                .apply_alignment_request(
                                    stores,
                                    AlignmentRequest::InstallOmitCellTemplate(alignment),
                                )
                                .map_err(|_| {
                                    TypedOperationError::Application(ExecError::MissingToken {
                                        context: "alignment omit-cell lifecycle",
                                    })
                                })?;
                        } else {
                            self.command
                                .apply_alignment_request(
                                    stores,
                                    AlignmentRequest::InstallCellTemplate(alignment),
                                )
                                .map_err(|_| {
                                    TypedOperationError::Application(ExecError::MissingToken {
                                        context: "alignment next-row cell-template lifecycle",
                                    })
                                })?;
                        }
                        let mut outcome = StepOutcome::done();
                        self.push_cell_template_observations(
                            alignment,
                            omit,
                            &mut outcome.extra_observations,
                        );
                        outcome
                    }
                };
                self.finish_step_outcome(outcome, output_start, stores, diagnostic_effects)
            }
            AlignmentPhase::NoAlignBody => {
                enum NoAlignFetch {
                    EndOfInput,
                    Continue,
                    EndGroup,
                    Command(tex_command::CurrentCommand),
                }
                let cursor;
                let mut diagnostics = Vec::new();
                let fetched = {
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
                    let result = (|| -> Result<NoAlignFetch, ExecError> {
                        prepare_command_trace(&mut processor, mode, self.shown_mode);
                        let mut destination = None;
                        if processor
                            .get_x_token_into(&mut destination)
                            .map_err(command_error)?
                            != tex_command::DeliveryStatus::Command
                        {
                            return Ok(NoAlignFetch::EndOfInput);
                        }
                        let command = destination
                            .take()
                            .expect("command status initializes destination");
                        report_main_control_command_trace(
                            &mut processor,
                            mode,
                            &command,
                            &self.boxes,
                            &mut self.shown_mode,
                        );
                        match command.meaning() {
                            ResolvedMeaning::Static(Meaning::CharToken {
                                cat: Catcode::EndGroup,
                                ..
                            }) if innermost_group == Some(GroupKind::NoAlign) => {
                                if partoken_context_replays(&mut processor, mode, 2) {
                                    processor
                                        .insert_partoken_before(command)
                                        .map_err(command_error)?;
                                    return Ok(NoAlignFetch::Continue);
                                }
                                Ok(NoAlignFetch::EndGroup)
                            }
                            _ => Ok(NoAlignFetch::Command(command)),
                        }
                    })();
                    cursor = Some(processor.delivery_cursor());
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
                let fetched = fetched.map_err(TypedOperationError::Scan)?;
                report_pending_diagnostics(stores, diagnostic_effects, diagnostics)
                    .map_err(TypedOperationError::Scan)?;
                match fetched {
                    NoAlignFetch::Command(command) => {
                        output_start.source_role = command.active_source_role();
                        self.execute_command_step(
                            command,
                            cursor,
                            None,
                            true,
                            false,
                            output_start,
                            stores,
                            diagnostic_effects,
                            resource_provider,
                        )
                    }
                    NoAlignFetch::EndOfInput => {
                        self.main_loop_active = false;
                        self.finish_end_of_input(output_start, stores, diagnostic_effects)
                    }
                    NoAlignFetch::Continue => {
                        self.main_loop_active = false;
                        self.finish_step_outcome(
                            StepOutcome::done(),
                            output_start,
                            stores,
                            diagnostic_effects,
                        )
                    }
                    NoAlignFetch::EndGroup => {
                        self.main_loop_active = false;
                        let active = self
                            .active_alignment
                            .as_mut()
                            .filter(|active| active.identity == alignment)
                            .ok_or(TypedOperationError::Application(ExecError::MissingToken {
                                context: "active replay alignment",
                            }))?;
                        if !active.noalign_open {
                            return Err(TypedOperationError::Application(
                                ExecError::MissingToken {
                                    context: "noalign group",
                                },
                            ));
                        }
                        active.noalign_open = false;
                        active.align_peek_pending = true;
                        active.align_peek_after_noalign = true;
                        let diagnostic_context = command_diagnostic_context(
                            &self.command,
                            self.boxes.output_routine_active,
                        );
                        let mut geometry =
                            pack_geometry_sink(&self.command, &mut self.operation_observations);
                        crate::paragraph_end::end_paragraph_with_fuel(
                            &mut self.modes,
                            stores,
                            diagnostic_effects,
                            &mut geometry,
                            diagnostic_context,
                            self.fuel.fuel_mut(),
                        )
                        .map_err(TypedOperationError::Application)?;
                        leave_group_payloads(
                            stores,
                            &mut self.command,
                            diagnostic_effects,
                            GroupKind::NoAlign,
                        )
                        .map_err(|_| {
                            TypedOperationError::Application(ExecError::MissingToken {
                                context: "noalign group",
                            })
                        })?;
                        self.finish_step_outcome(
                            StepOutcome::done(),
                            output_start,
                            stores,
                            diagnostic_effects,
                        )
                    }
                }
            }
            AlignmentPhase::CellDelivery => {
                enum CellFetch {
                    EndOfInput,
                    ReplayCompleted(tex_command::CommandReplayEpisode),
                    MissingAlignmentCr,
                    MissingMathShift,
                    Continue,
                    OffSave(tex_command::CurrentCommand),
                    CellFinish,
                    TemplateEntered,
                    Command(tex_command::CurrentCommand),
                }
                let cursor;
                let mut diagnostics = Vec::new();
                let fetched = {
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
                    let result = (|| -> Result<CellFetch, ExecError> {
                        prepare_command_trace(&mut processor, mode, self.shown_mode);
                        let mut destination = None;
                        let delivery = processor
                            .get_x_alignment_delivery_into(self.main_loop_active, &mut destination)
                            .map_err(command_error)?;
                        match delivery {
                            tex_command::DeliveryStatus::End => Ok(CellFetch::EndOfInput),
                            tex_command::DeliveryStatus::ReplayCompleted(episode) => {
                                Ok(CellFetch::ReplayCompleted(episode))
                            }
                            tex_command::DeliveryStatus::Command => {
                                let command =
                                    destination.expect("command status initializes destination");
                                if !command_continues_main_loop(self.main_loop_active, &command) {
                                    report_main_control_command_trace(
                                        &mut processor,
                                        mode,
                                        &command,
                                        &self.boxes,
                                        &mut self.shown_mode,
                                    );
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
                                            tex_command::AlignmentDeliveryEvent::ClosingBrace(
                                                command,
                                            ),
                                        )
                                        .map_err(command_error)?;
                                    return Ok(CellFetch::MissingAlignmentCr);
                                }
                                if matches!(
                                    command.meaning(),
                                    ResolvedMeaning::Static(Meaning::EndV)
                                ) {
                                    if matches!(mode, Mode::Math | Mode::DisplayMath) {
                                        processor
                                            .recover_missing_math_shift(command)
                                            .map_err(command_error)?;
                                        return Ok(CellFetch::MissingMathShift);
                                    }
                                    if partoken_context_replays(&mut processor, mode, 2) {
                                        processor
                                            .insert_partoken_before(command)
                                            .map_err(command_error)?;
                                        return Ok(CellFetch::Continue);
                                    }
                                    if self.boxes.recovery_simple_group_open
                                        || innermost_group == Some(GroupKind::SemiSimple)
                                    {
                                        return Ok(CellFetch::OffSave(command));
                                    }
                                    return Ok(CellFetch::CellFinish);
                                }
                                Ok(CellFetch::Command(command))
                            }
                            tex_command::DeliveryStatus::AlignmentEndTemplate => {
                                let event = tex_command::AlignmentDeliveryEvent::EndTemplate(
                                    destination.expect("alignment status initializes destination"),
                                );
                                processor
                                    .begin_alignment_v_template(alignment, event)
                                    .map_err(command_error)?;
                                Ok(CellFetch::TemplateEntered)
                            }
                            tex_command::DeliveryStatus::AlignmentClosingBrace => {
                                let event = tex_command::AlignmentDeliveryEvent::ClosingBrace(
                                    destination.expect("alignment status initializes destination"),
                                );
                                processor
                                    .recover_alignment_closing_brace(event)
                                    .map_err(command_error)?;
                                Ok(CellFetch::MissingAlignmentCr)
                            }
                            tex_command::DeliveryStatus::PendingExpanded => {
                                unreachable!("alignment delivery commits terminal observations")
                            }
                        }
                    })();
                    cursor = Some(processor.delivery_cursor());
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
                let fetched = fetched.map_err(TypedOperationError::Scan)?;
                report_pending_diagnostics(stores, diagnostic_effects, diagnostics)
                    .map_err(TypedOperationError::Scan)?;
                match fetched {
                    CellFetch::Command(command) => {
                        output_start.source_role = command.active_source_role();
                        self.execute_command_step(
                            command,
                            cursor,
                            Some(alignment),
                            true,
                            false,
                            output_start,
                            stores,
                            diagnostic_effects,
                            resource_provider,
                        )
                    }
                    CellFetch::EndOfInput => {
                        self.main_loop_active = false;
                        self.finish_end_of_input(output_start, stores, diagnostic_effects)
                    }
                    CellFetch::ReplayCompleted(episode) => {
                        self.main_loop_active = false;
                        self.completed_replay_episode = Some(episode);
                        self.finish_step_outcome(
                            StepOutcome::done(),
                            output_start,
                            stores,
                            diagnostic_effects,
                        )
                    }
                    CellFetch::MissingAlignmentCr => {
                        self.main_loop_active = false;
                        self.report_missing_alignment_cr_now(stores, diagnostic_effects)?;
                        self.finish_step_outcome(
                            StepOutcome::done(),
                            output_start,
                            stores,
                            diagnostic_effects,
                        )
                    }
                    CellFetch::MissingMathShift => {
                        self.main_loop_active = false;
                        self.report_missing_math_shift_now(stores, diagnostic_effects)?;
                        self.finish_step_outcome(
                            StepOutcome::done(),
                            output_start,
                            stores,
                            diagnostic_effects,
                        )
                    }
                    CellFetch::Continue => {
                        self.main_loop_active = false;
                        self.finish_step_outcome(
                            StepOutcome::done(),
                            output_start,
                            stores,
                            diagnostic_effects,
                        )
                    }
                    CellFetch::OffSave(command) => {
                        self.main_loop_active = false;
                        let origin = command.origin();
                        let mut env = StepEnv {
                            stores,
                            diagnostic_effects,
                            resource_provider,
                            cursor,
                        };
                        let outcome =
                            self.execute_off_save(command, innermost_group, origin, &mut env)?;
                        self.finish_step_outcome(outcome, output_start, stores, diagnostic_effects)
                    }
                    CellFetch::TemplateEntered => {
                        let _active = self.active_alignment.as_mut().ok_or(
                            TypedOperationError::Application(ExecError::MissingToken {
                                context: "active replay alignment",
                            }),
                        )?;
                        self.finish_step_outcome(
                            StepOutcome::preserve_parking(),
                            output_start,
                            stores,
                            diagnostic_effects,
                        )
                    }
                    CellFetch::CellFinish => {
                        self.main_loop_active = false;
                        let finish_obs = self.command.alignment_cell_finish_observation(alignment);
                        if matches!(
                            self.modes.current_mode(),
                            Mode::Horizontal | Mode::RestrictedHorizontal
                        ) {
                            crate::box_runtime::flush_pending_hchars_with_fuel(
                                &mut self.modes,
                                stores,
                                diagnostic_effects,
                                self.fuel.fuel_mut(),
                            )
                            .map_err(TypedOperationError::Application)?;
                        }
                        let mut processor =
                            self.processor_without_facts(stores, diagnostic_effects);
                        let finished = processor
                            .finish_alignment_cell(alignment)
                            .map_err(command_error);
                        drop(processor);
                        let finished = finished.map_err(TypedOperationError::Application)?;
                        self.begin_next_replay_alignment_cell(
                            alignment,
                            finished.delimiter,
                            finished.delimiter_line,
                            stores,
                            diagnostic_effects,
                        )
                        .map_err(TypedOperationError::Application)?;
                        let mut outcome = StepOutcome::done();
                        if let Some(recovery) =
                            self.command.take_alignment_extra_tab_recovery_observation()
                        {
                            outcome
                                .extra_observations
                                .push(CommandObservation::Alignment(recovery));
                        }
                        if let Some(finish) = finish_obs {
                            outcome
                                .extra_observations
                                .push(CommandObservation::Alignment(finish));
                        }
                        self.finish_step_outcome(outcome, output_start, stores, diagnostic_effects)
                    }
                }
            }
        }
    }

    fn execute_display_alignment_tail(
        &mut self,
        mut output_start: OperationOutputStart,
        stores: &mut Universe,
        diagnostic_effects: &mut DiagnosticEffects,
        resource_provider: &mut Option<&mut dyn ResourceProvider>,
    ) -> Result<ReplayStep, TypedOperationError> {
        enum TailFetch {
            Command(tex_command::CurrentCommand),
            Recovery,
            EndOfInput,
        }
        let mut cursor = None;
        let fetched = self.run_command_scan(
            stores,
            diagnostic_effects,
            resource_provider,
            &mut cursor,
            None,
            None,
            |processor| match processor
                .next_do_assignments_command()
                .map_err(command_error)?
            {
                Some(command) => match command.meaning() {
                    meaning
                        if tex_command::exceeds_max_non_prefixed_command(static_meaning(
                            meaning,
                        )) || matches!(
                            meaning,
                            ResolvedMeaning::Static(Meaning::CharToken {
                                cat: Catcode::MathShift,
                                ..
                            })
                        ) =>
                    {
                        Ok(TailFetch::Command(command))
                    }
                    _ => {
                        processor.back_input(command).map_err(command_error)?;
                        Ok(TailFetch::Recovery)
                    }
                },
                None => Ok(TailFetch::EndOfInput),
            },
        )?;
        match fetched {
            TailFetch::Command(command) => {
                output_start.source_role = command.active_source_role();
                self.execute_command_step(
                    command,
                    cursor,
                    None,
                    false,
                    false,
                    output_start,
                    stores,
                    diagnostic_effects,
                    resource_provider,
                )
            }
            TailFetch::Recovery => {
                self.main_loop_active = false;
                let step = self
                    .recover_display_alignment_closer(stores, diagnostic_effects, resource_provider)
                    .map_err(TypedOperationError::Application)?;
                self.finish_step_outcome(
                    StepOutcome::step(step),
                    output_start,
                    stores,
                    diagnostic_effects,
                )
            }
            TailFetch::EndOfInput => {
                self.main_loop_active = false;
                self.finish_end_of_input(output_start, stores, diagnostic_effects)
            }
        }
    }

    pub(super) fn is_alignment_command(meaning: ResolvedMeaning) -> bool {
        matches!(
            meaning,
            ResolvedMeaning::Static(Meaning::UnexpandablePrimitive(
                UnexpandablePrimitive::HAlign | UnexpandablePrimitive::VAlign
            ))
        )
    }

    pub(super) fn execute_alignment_command(
        &mut self,
        command: tex_command::CurrentCommand,
        env: &mut StepEnv<'_, '_>,
        origin: OriginId,
        mode: Mode,
        innermost_group: Option<GroupKind>,
    ) -> Result<StepOutcome, TypedOperationError> {
        let ResolvedMeaning::Static(Meaning::UnexpandablePrimitive(primitive)) = command.meaning()
        else {
            unreachable!("caller verified alignment primitive")
        };
        match primitive {
            UnexpandablePrimitive::HAlign if mode == Mode::Horizontal => {
                self.scan_consuming(env, command, origin, |p, cmd| {
                    p.recover_stop_for_vertical_mode(cmd).map_err(command_error)
                })?;
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::HAlign if mode == Mode::RestrictedHorizontal => {
                self.execute_off_save(command, innermost_group, origin, env)
            }
            UnexpandablePrimitive::HAlign if mode == Mode::Math => {
                self.report_illegal_case_now(command.spelling().semantic_token(), env)
            }
            UnexpandablePrimitive::HAlign
                if mode == Mode::DisplayMath && innermost_group != Some(GroupKind::MathShift) =>
            {
                self.execute_off_save(command, innermost_group, origin, env)
            }
            UnexpandablePrimitive::HAlign => {
                self.apply_begin_alignment(false, command.control_sequence(), env)
            }
            UnexpandablePrimitive::VAlign
                if matches!(mode, Mode::Math | Mode::DisplayMath)
                    && innermost_group != Some(GroupKind::MathShift) =>
            {
                self.execute_off_save(command, innermost_group, origin, env)
            }
            UnexpandablePrimitive::VAlign => {
                self.apply_begin_alignment(true, command.control_sequence(), env)
            }
            _ => unreachable!("caller verified alignment primitive"),
        }
    }

    fn apply_begin_alignment(
        &mut self,
        vertical: bool,
        owner: Option<Symbol>,
        env: &mut StepEnv<'_, '_>,
    ) -> Result<StepOutcome, TypedOperationError> {
        if self.modes.current_mode() == Mode::DisplayMath {
            let has_formula = !self.modes.current_list().nodes(env.stores).is_empty()
                || self.modes.current_list().incomplete_fraction().is_some();
            if has_formula {
                let primitive = if vertical { "\\valign" } else { "\\halign" };
                let context = self.command.output_open_context(env.stores);
                let mut report = env
                    .stores
                    .print_err(&format!("Improper {primitive} inside $$'s"));
                report.help(&[
                    "Displays can use special alignments (like \\eqalignno)",
                    "only if nothing but the alignment itself is between $$'s.",
                    "So I've deleted the formulas that preceded this alignment.",
                ]);
                report.context(context);
                report
                    .error()
                    .defer_recovery(env.diagnostic_effects)
                    .map_err(|e| TypedOperationError::Application(e.into()))?;
                let mut list = self.modes.current_list_mutation();
                list.take_nodes();
                list.take_incomplete_fraction();
            }
        }
        let suspended_outer = self.active_alignment.is_some();
        if let Some(outer) = self.active_alignment.take() {
            self.command
                .apply_alignment_request(env.stores, AlignmentRequest::Suspend(outer.identity))
                .map_err(|_| {
                    TypedOperationError::Application(ExecError::MissingToken {
                        context: "nested alignment suspension",
                    })
                })?;
            self.boxes.suspended_alignments.push(outer);
        }
        let identity = AlignmentIdentity::new(self.next_alignment_identity);
        self.next_alignment_identity = self.next_alignment_identity.wrapping_add(1);
        self.command
            .apply_alignment_request(env.stores, AlignmentRequest::Begin(identity))
            .map_err(|_| {
                TypedOperationError::Application(ExecError::MissingToken {
                    context: "alignment lifecycle",
                })
            })?;
        let tabskip_id = env.stores.glue_param(GlueParam::TAB_SKIP);
        let default_tabskip = tex_state::node::GlueValue {
            spec: tabskip_id.map_or(GlueSpec::ZERO, |id| env.stores.glue(id)),
            origin: if tabskip_id.is_none() {
                tex_state::node::GlueSpecOrigin::SharedZero
            } else {
                tex_state::node::GlueSpecOrigin::Owned
            },
        };
        let kind = if vertical {
            AlignmentKind::VAlign
        } else {
            AlignmentKind::HAlign
        };
        self.active_alignment = Some(ActiveReplayAlignment {
            identity,
            kind,
            owner,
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
        let enclosing_prev_depth = if self.modes.current_mode() == Mode::DisplayMath {
            self.modes.enclosing_vertical_prev_depth()
        } else {
            self.modes.current_list().prev_depth()
        };
        self.modes
            .push_at_line(
                replay_alignment_mode(kind),
                i32::try_from(self.command.current_file_line_number()).unwrap_or(i32::MAX),
            )
            .map_err(TypedOperationError::Application)?;
        if let Some(prev_depth) = enclosing_prev_depth {
            self.modes
                .current_list_mutation()
                .set_prev_depth(prev_depth);
        }
        let mut outcome = StepOutcome::done();
        if suspended_outer && let Some(obs) = self.command.alignment_suspend_observation() {
            outcome
                .extra_observations
                .push(CommandObservation::Alignment(obs));
        }
        if let Some(obs) = self.command.alignment_begin_observation() {
            outcome
                .extra_observations
                .push(CommandObservation::Alignment(obs));
        }
        Ok(outcome)
    }

    fn apply_alignment_finish(
        &mut self,
        alignment: AlignmentIdentity,
        current_line: u32,
        stores: &mut Universe,
        diagnostic_effects: &mut DiagnosticEffects,
    ) -> Result<StepOutcome, TypedOperationError> {
        let finish_obs = self.command.alignment_finish_observation(alignment);
        if self.active_alignment.as_ref().map(|active| active.identity) != Some(alignment) {
            return Err(TypedOperationError::Application(ExecError::MissingToken {
                context: "active replay alignment",
            }));
        }
        let entry_aftergroup =
            leave_fin_align_save_level(&mut self.command, diagnostic_effects, stores, "align1")
                .map_err(TypedOperationError::Application)?;
        let alignment_aftergroup =
            leave_fin_align_save_level(&mut self.command, diagnostic_effects, stores, "align0")
                .map_err(TypedOperationError::Application)?;
        let active = self
            .active_alignment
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
            AlignmentFinishSite::new(&error_context, current_line),
        )
        .map_err(TypedOperationError::Application)?;
        self.schedule_aftergroup_tokens(stores, diagnostic_effects, entry_aftergroup)
            .map_err(TypedOperationError::Application)?;
        self.schedule_aftergroup_tokens(stores, diagnostic_effects, alignment_aftergroup)
            .map_err(TypedOperationError::Application)?;
        self.command
            .apply_alignment_request(stores, AlignmentRequest::Finish(alignment))
            .map_err(|_| {
                TypedOperationError::Application(ExecError::MissingToken {
                    context: "alignment finish lifecycle",
                })
            })?;
        self.active_alignment = None;
        if let Some(outer) = self.boxes.suspended_alignments.pop() {
            self.command
                .apply_alignment_request(stores, AlignmentRequest::Resume(outer.identity))
                .map_err(|_| {
                    TypedOperationError::Application(ExecError::MissingToken {
                        context: "nested alignment resumption",
                    })
                })?;
            self.active_alignment = Some(outer);
        }
        let mut outcome = StepOutcome::done();
        if let Some(finish) = finish_obs {
            outcome
                .extra_observations
                .push(CommandObservation::Alignment(finish));
            if let Some(resume) = self.command.alignment_resume_observation() {
                outcome
                    .extra_observations
                    .push(CommandObservation::Alignment(resume));
            }
        }
        Ok(outcome)
    }

    fn push_cell_template_observations(
        &self,
        alignment: AlignmentIdentity,
        omit: bool,
        observations: &mut Vec<CommandObservation>,
    ) {
        if omit {
            if let Some(omit_obs) = self.command.alignment_omit_cell_observation(alignment) {
                observations.push(CommandObservation::Alignment(omit_obs));
            }
        } else if let Some(input) = self
            .command
            .alignment_u_template_push_observation(alignment)
        {
            observations.push(CommandObservation::Input(input));
            if let Some(template) = self
                .command
                .alignment_u_template_push_alignment_observation(alignment)
            {
                observations.push(CommandObservation::Alignment(template));
            }
        }
    }

    fn run_alignment_scan<R>(
        &mut self,
        stores: &mut Universe,
        diagnostic_effects: &mut DiagnosticEffects,
        resource_provider: &mut Option<&mut dyn ResourceProvider>,
        f: impl FnOnce(&mut CommandProcessor<'_>, Option<Mode>) -> Result<R, ExecError>,
    ) -> Result<R, TypedOperationError> {
        let shown_mode = self.shown_mode;
        let mut cursor = None;
        self.run_command_scan(
            stores,
            diagnostic_effects,
            resource_provider,
            &mut cursor,
            None,
            None,
            |processor| f(processor, shown_mode),
        )
    }

    pub(super) fn finish_end_of_input(
        &mut self,
        output_start: OperationOutputStart,
        stores: &mut Universe,
        diagnostic_effects: &mut DiagnosticEffects,
    ) -> Result<ReplayStep, TypedOperationError> {
        let step = if self.root_completion == RootCompletionPolicy::RequireTeXEnd {
            self.handle_root_end_of_input(stores)
        } else {
            ReplayStep::EndOfInput
        };
        self.finish_step_outcome(
            StepOutcome::step(step),
            output_start,
            stores,
            diagnostic_effects,
        )
    }
}
