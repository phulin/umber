//! Direct scan-and-apply execution for math gates, brace gates, characters,
//! glue/kern/penalty/delete-last, accents, discretionaries, paragraphs,
//! math shifts, `\end`/`\dump`, diagnostics, and exhaustive error recovery.

use super::*;

fn is_math_request_meaning(meaning: ResolvedMeaning) -> bool {
    match meaning {
        ResolvedMeaning::Static(Meaning::MathCharGiven(_)) => true,
        ResolvedMeaning::Static(Meaning::UnexpandablePrimitive(primitive)) => matches!(
            primitive,
            UnexpandablePrimitive::MathChar
                | UnexpandablePrimitive::Delimiter
                | UnexpandablePrimitive::MathOrd
                | UnexpandablePrimitive::MathOp
                | UnexpandablePrimitive::MathBin
                | UnexpandablePrimitive::MathRel
                | UnexpandablePrimitive::MathOpen
                | UnexpandablePrimitive::MathClose
                | UnexpandablePrimitive::MathPunct
                | UnexpandablePrimitive::MathInner
                | UnexpandablePrimitive::Underline
                | UnexpandablePrimitive::Overline
                | UnexpandablePrimitive::Limits
                | UnexpandablePrimitive::NoLimits
                | UnexpandablePrimitive::DisplayLimits
                | UnexpandablePrimitive::Over
                | UnexpandablePrimitive::Atop
                | UnexpandablePrimitive::Above
                | UnexpandablePrimitive::OverWithDelims
                | UnexpandablePrimitive::AtopWithDelims
                | UnexpandablePrimitive::AboveWithDelims
                | UnexpandablePrimitive::Radical
                | UnexpandablePrimitive::Accent
                | UnexpandablePrimitive::MathAccent
                | UnexpandablePrimitive::MSkip
                | UnexpandablePrimitive::MKern
                | UnexpandablePrimitive::MathChoice
                | UnexpandablePrimitive::DisplayStyle
                | UnexpandablePrimitive::TextStyle
                | UnexpandablePrimitive::ScriptStyle
                | UnexpandablePrimitive::ScriptScriptStyle
                | UnexpandablePrimitive::EqNo
                | UnexpandablePrimitive::LeftEqNo
        ),
        _ => false,
    }
}

fn unimplemented_meaning(
    command: &tex_command::CurrentCommand,
    meaning: Meaning,
    mode: Mode,
) -> ExecError {
    ExecError::UnimplementedMeaning {
        meaning,
        mode,
        origin: command.origin(),
    }
}

impl MainControl {
    fn material_origin(&self, command: &tex_command::CurrentCommand) -> OriginId {
        self.command
            .active_macro_origin()
            .unwrap_or_else(|| command.origin())
    }

    fn apply_math_request_direct(
        &mut self,
        request: MathRequest,
        env: &mut StepEnv<'_, '_>,
    ) -> Result<StepOutcome, TypedOperationError> {
        let step = if matches!(request, MathRequest::Choice) {
            self.with_transient_command_snapshot(env.stores, |this, stores| {
                this.apply_math_request(
                    request,
                    stores,
                    env.diagnostic_effects,
                    env.resource_provider,
                )
            })
        } else {
            self.apply_math_request(
                request,
                env.stores,
                env.diagnostic_effects,
                env.resource_provider,
            )
        }
        .map_err(TypedOperationError::Application)?;
        Ok(StepOutcome::step(step))
    }

    /// Dispatches math-mode early gates (`\left`/`\right`/`\middle`,
    /// `scan_math_request` vocabulary, `^`, `_`). Returns `Ok(None)` when the
    /// command is not handled by these gates (returning ownership of `command`).
    pub(super) fn try_execute_math_early_command(
        &mut self,
        command: tex_command::CurrentCommand,
        origin: OriginId,
        mode: Mode,
        env: &mut StepEnv<'_, '_>,
    ) -> Result<Result<StepOutcome, tex_command::CurrentCommand>, TypedOperationError> {
        if !matches!(mode, Mode::Math | Mode::DisplayMath) {
            return Ok(Err(command));
        }
        if let ResolvedMeaning::Static(Meaning::UnexpandablePrimitive(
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
            let boundary = self.scan_cmd(env, Some(&command), origin, |p| {
                p.scan_math_delimiter_boundary(kind)
            })?;
            let step = self
                .apply_math_delimiter(boundary, env.stores, env.diagnostic_effects)
                .map_err(TypedOperationError::Application)?;
            return Ok(Ok(StepOutcome::step(step)));
        }
        if is_math_request_meaning(command.meaning()) {
            let request = self.scan_cmd(env, Some(&command), origin, |p| {
                p.scan_math_request(&command)
            })?;
            if let Some(request) = request {
                return Ok(Ok(self.apply_math_request_direct(request, env)?));
            }
        }
        if let ResolvedMeaning::Static(Meaning::CharToken {
            cat: cat @ (Catcode::Superscript | Catcode::Subscript),
            ..
        }) = command.meaning()
        {
            let kind = if cat == Catcode::Superscript {
                MathScriptKind::Superscript
            } else {
                MathScriptKind::Subscript
            };
            return Ok(Ok(self.apply_math_request_direct(
                MathRequest::Script(tex_command::ScannedMathScript {
                    kind,
                    provenance: tex_command::StructuredProvenance {
                        primary: command.origin(),
                    },
                }),
                env,
            )?));
        }
        Ok(Err(command))
    }

    /// Dispatches context-sensitive `{`/`}` brace gates in exact TeX82 order.
    /// Returns `Ok(Err(command))` when the command should continue to normal
    /// dispatch.
    pub(super) fn try_execute_brace_command(
        &mut self,
        command: tex_command::CurrentCommand,
        origin: OriginId,
        mode: Mode,
        innermost_group: Option<GroupKind>,
        env: &mut StepEnv<'_, '_>,
    ) -> Result<Result<StepOutcome, tex_command::CurrentCommand>, TypedOperationError> {
        let ResolvedMeaning::Static(Meaning::CharToken {
            cat: cat @ (Catcode::BeginGroup | Catcode::EndGroup),
            ..
        }) = command.meaning()
        else {
            return Ok(Err(command));
        };

        if cat == Catcode::BeginGroup {
            if self.boxes.output_routine_opening_pending {
                crate::paragraph_end::normal_paragraph(
                    &mut self.modes,
                    env.stores,
                    env.diagnostic_effects,
                );
                self.boxes.output_routine_opening_pending = false;
                return Ok(Ok(StepOutcome::done()));
            }
            if self.boxes.recovery_simple_group_pending {
                enter_group(
                    env.stores,
                    &mut self.command,
                    env.diagnostic_effects,
                    GroupKind::Simple,
                );
                self.boxes.recovery_simple_group_pending = false;
                self.boxes.recovery_simple_group_open = true;
                return Ok(Ok(StepOutcome::done()));
            }
            if matches!(mode, Mode::Math | Mode::DisplayMath) {
                self.scan_consuming(env, command, origin, |p, cmd| {
                    p.back_input(cmd).map_err(command_error)
                })?;
                return Ok(Ok(self.apply_math_request_direct(
                    MathRequest::TextField(MathTextFieldKind::Ord),
                    env,
                )?));
            }
            return Ok(Err(command));
        }

        // `Catcode::EndGroup`:
        if self.boxes.recovery_simple_group_open {
            let aftergroup = leave_group_payloads(
                env.stores,
                &mut self.command,
                env.diagnostic_effects,
                GroupKind::Simple,
            )
            .map_err(|_| {
                TypedOperationError::Application(ExecError::MissingToken {
                    context: "simple recovery group",
                })
            })?;
            self.schedule_aftergroup_tokens(env.stores, env.diagnostic_effects, aftergroup)
                .map_err(TypedOperationError::Application)?;
            self.boxes.recovery_simple_group_open = false;
            return Ok(Ok(StepOutcome::done()));
        }
        if innermost_group == Some(GroupKind::Simple) {
            return Ok(Ok(self.execute_leave_group(
                GroupKind::Simple,
                "ordinary simple group",
                env,
            )?));
        }
        if let Some(kind @ (GroupKind::Math | GroupKind::MathChoice)) = innermost_group {
            let aftergroup =
                leave_group_payloads(env.stores, &mut self.command, env.diagnostic_effects, kind)
                    .map_err(|_| {
                    TypedOperationError::Application(ExecError::MissingToken {
                        context: "math group",
                    })
                })?;
            self.schedule_aftergroup_tokens(env.stores, env.diagnostic_effects, aftergroup)
                .map_err(TypedOperationError::Application)?;
            if kind == GroupKind::Math {
                let target =
                    *self
                        .active_math_fields
                        .last()
                        .ok_or(TypedOperationError::Application(ExecError::MissingToken {
                            context: "active math field",
                        }))?;
                let mut level = crate::box_runtime::commit_current_list(
                    &mut self.modes,
                    env.stores,
                    env.diagnostic_effects,
                    self.fuel.fuel_mut(),
                )
                .map_err(TypedOperationError::Application)?;
                let (nodes, incomplete) = {
                    let mut list = level.list_mutation();
                    (list.take_nodes(), list.take_incomplete_fraction())
                };
                let list = finish_math_list(nodes, incomplete, env.stores)
                    .map_err(TypedOperationError::Application)?;
                let field = collapse_singleton_math_group(env.stores, list);
                fill_math_field_target(&mut self.modes, env.stores, target, field);
                self.active_math_fields.pop();
            }
            return Ok(Ok(StepOutcome::done()));
        }
        if innermost_group == Some(GroupKind::Disc) {
            let step = self
                .finish_discretionary_part(
                    env.stores,
                    env.diagnostic_effects,
                    env.resource_provider,
                )
                .map_err(TypedOperationError::Application)?;
            return Ok(Ok(StepOutcome::step(step)));
        }
        if let Some(box_state) = self.boxes.active_boxes.last()
            && innermost_group == Some(box_state.group_kind)
        {
            let ships_out = box_state.ships_out;
            let threshold = match box_state.kind {
                ReplayBoxKind::VBox | ReplayBoxKind::VTop | ReplayBoxKind::VCenter => 1,
                ReplayBoxKind::Insert(..) => 2,
                ReplayBoxKind::HBox => 0,
            };
            if threshold != 0
                && mode == Mode::Horizontal
                && env.stores.int_param(IntParam::PAR_TOKEN_CONTEXT) >= threshold
            {
                self.scan_consuming(env, command, origin, |p, cmd| {
                    p.insert_partoken_before(cmd).map_err(command_error)
                })?;
                return Ok(Ok(StepOutcome::done()));
            }
            let current_line =
                i32::try_from(self.command.current_file_line_number()).unwrap_or(i32::MAX);
            return Ok(Ok(self.execute_box_end_group(
                ships_out,
                current_line,
                env,
            )?));
        }
        if self.boxes.output_routine_active && innermost_group == Some(GroupKind::Output) {
            if mode == Mode::Horizontal && env.stores.int_param(IntParam::PAR_TOKEN_CONTEXT) >= 2 {
                self.scan_consuming(env, command, origin, |p, cmd| {
                    p.insert_partoken_before(cmd).map_err(command_error)
                })?;
                return Ok(Ok(StepOutcome::done()));
            }
            return Ok(Ok(self.execute_end_output_routine(env)?));
        }
        Ok(Err(command))
    }

    fn execute_leave_group(
        &mut self,
        kind: GroupKind,
        context: &'static str,
        env: &mut StepEnv<'_, '_>,
    ) -> Result<StepOutcome, TypedOperationError> {
        crate::box_runtime::flush_pending_hchars_with_fuel(
            &mut self.modes,
            env.stores,
            env.diagnostic_effects,
            self.fuel.fuel_mut(),
        )
        .map_err(TypedOperationError::Application)?;
        self.warn_cross_file_group_close(env.stores, env.diagnostic_effects);
        let aftergroup =
            leave_group_payloads(env.stores, &mut self.command, env.diagnostic_effects, kind)
                .map_err(|_| {
                    TypedOperationError::Application(ExecError::MissingToken { context })
                })?;
        self.schedule_aftergroup_tokens(env.stores, env.diagnostic_effects, aftergroup)
            .map_err(TypedOperationError::Application)?;
        Ok(StepOutcome::done())
    }

    fn execute_character_code(
        &mut self,
        value: i32,
        char_origin: OriginId,
        suppress_left_boundary: bool,
        env: &mut StepEnv<'_, '_>,
    ) -> Result<StepOutcome, TypedOperationError> {
        let ch = u32::try_from(value).ok().and_then(char::from_u32).ok_or(
            TypedOperationError::Application(ExecError::InvalidCode {
                context: "\\char",
                value,
            }),
        )?;
        if matches!(self.modes.current_mode(), Mode::Math | Mode::DisplayMath) {
            self.set_math_char(ch, char_origin, env.stores, env.diagnostic_effects)
                .map_err(TypedOperationError::Application)?;
        } else {
            if matches!(
                self.modes.current_mode(),
                Mode::Vertical | Mode::InternalVertical
            ) {
                start_paragraph(
                    &mut self.command,
                    &mut self.modes,
                    env.stores,
                    env.diagnostic_effects,
                    true,
                )
                .map_err(TypedOperationError::Application)?;
            }
            self.modes
                .current_list_mutation()
                .set_no_boundary(suppress_left_boundary);
            crate::box_runtime::append_character_with_fuel(
                &mut self.modes,
                env.stores,
                env.diagnostic_effects,
                ch,
                char_origin,
                self.command.profile() == CommandProfile::ETEX26,
                self.fuel.fuel_mut(),
            )
            .map_err(TypedOperationError::Application)?;
        }
        let main_loop_active = MainControlParking {
            character: Some(ch),
            resumes_interrupted_fetch: false,
        }
        .post_apply(self.modes.current_mode(), env.stores);
        Ok(StepOutcome {
            main_loop_active,
            ..StepOutcome::done()
        })
    }

    /// Executes every remaining main-control command directly without any
    /// intermediate `ColdOperation` carrier.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn execute_remaining_command(
        &mut self,
        command: tex_command::CurrentCommand,
        origin: OriginId,
        mode: Mode,
        innermost_group: Option<GroupKind>,
        display_eq_no: bool,
        suppress_left_boundary: bool,
        env: &mut StepEnv<'_, '_>,
    ) -> Result<StepOutcome, TypedOperationError> {
        let ResolvedMeaning::Static(meaning) = command.meaning() else {
            unreachable!("expanded macro reached stomach dispatch")
        };
        match meaning {
            Meaning::CharToken {
                cat: Catcode::BeginGroup,
                ..
            } => {
                crate::box_runtime::flush_pending_hchars_with_fuel(
                    &mut self.modes,
                    env.stores,
                    env.diagnostic_effects,
                    self.fuel.fuel_mut(),
                )
                .map_err(TypedOperationError::Application)?;
                enter_group(
                    env.stores,
                    &mut self.command,
                    env.diagnostic_effects,
                    GroupKind::Simple,
                );
                Ok(StepOutcome::done())
            }
            Meaning::CharToken {
                cat: Catcode::EndGroup,
                ..
            } => {
                let forgotten = match innermost_group {
                    Some(GroupKind::SemiSimple) => Some(ForgottenGroupOpener::EndGroup),
                    Some(GroupKind::MathShift) => Some(ForgottenGroupOpener::MathShift),
                    Some(GroupKind::MathLeft) => Some(ForgottenGroupOpener::Right),
                    _ => None,
                };
                let context = self.command.output_open_context(env.stores);
                if let Some(forgotten) = forgotten {
                    let mut report = env.stores.print_err("Extra }, or forgotten ");
                    forgotten.print(&mut report);
                    report.help(&[
                        "I've deleted a group-closing symbol because it seems to be",
                        "spurious, as in `$x}$'. But perhaps the } is legitimate and",
                        "you forgot something else, as in `\\hbox{$x}'. In such cases",
                        "the way to recover is to insert both the forgotten and the",
                        "deleted material, e.g., by typing `I$}'.",
                    ]);
                    report.context(context);
                    report
                        .error()
                        .defer_recovery(env.diagnostic_effects)
                        .map_err(|e| TypedOperationError::Application(e.into()))?;
                } else {
                    crate::error_report::report_error(
                        env.stores,
                        env.diagnostic_effects,
                        "Too many }'s",
                        &[
                            "You've closed more groups than you opened.",
                            "Such booboos are generally harmless, so keep going.",
                        ],
                        context,
                    )
                    .map_err(TypedOperationError::Application)?;
                }
                Ok(StepOutcome::done())
            }
            Meaning::UnexpandablePrimitive(UnexpandablePrimitive::BeginGroup) => {
                crate::box_runtime::flush_pending_hchars_with_fuel(
                    &mut self.modes,
                    env.stores,
                    env.diagnostic_effects,
                    self.fuel.fuel_mut(),
                )
                .map_err(TypedOperationError::Application)?;
                enter_group(
                    env.stores,
                    &mut self.command,
                    env.diagnostic_effects,
                    GroupKind::SemiSimple,
                );
                Ok(StepOutcome::done())
            }
            Meaning::UnexpandablePrimitive(UnexpandablePrimitive::EndGroup)
                if innermost_group == Some(GroupKind::SemiSimple) =>
            {
                self.execute_leave_group(GroupKind::SemiSimple, "semi simple group", env)
            }
            Meaning::UnexpandablePrimitive(UnexpandablePrimitive::EndGroup) => {
                self.execute_off_save(command, innermost_group, origin, env)
            }
            Meaning::UnexpandablePrimitive(
                UnexpandablePrimitive::End | UnexpandablePrimitive::Dump,
            ) => self.execute_end_or_dump(
                command,
                matches!(
                    meaning,
                    Meaning::UnexpandablePrimitive(UnexpandablePrimitive::Dump)
                ),
                origin,
                mode,
                innermost_group,
                env,
            ),
            Meaning::UnexpandablePrimitive(UnexpandablePrimitive::HSkip) => {
                let (value, shared_zero_glue) =
                    self.scan_cmd(env, Some(&command), origin, |p| {
                        let value = p.scan_glue(false)?.value;
                        Ok((value, p.scanned_glue_shared_zero()))
                    })?;
                if matches!(
                    self.modes.current_mode(),
                    Mode::Vertical | Mode::InternalVertical
                ) {
                    start_paragraph(
                        &mut self.command,
                        &mut self.modes,
                        env.stores,
                        env.diagnostic_effects,
                        true,
                    )
                    .map_err(TypedOperationError::Application)?;
                }
                crate::box_runtime::flush_pending_hchars_with_fuel(
                    &mut self.modes,
                    env.stores,
                    env.diagnostic_effects,
                    self.fuel.fuel_mut(),
                )
                .map_err(TypedOperationError::Application)?;
                self.modes.current_list_mutation().push(
                    env.stores,
                    Node::Glue {
                        spec: value,
                        kind: GlueKind::Normal,
                        origin: if shared_zero_glue {
                            tex_state::node::GlueSpecOrigin::SharedZero
                        } else {
                            tex_state::node::GlueSpecOrigin::Owned
                        },
                        leader: None,
                    },
                );
                Ok(StepOutcome::done())
            }
            Meaning::UnexpandablePrimitive(UnexpandablePrimitive::Kern) => {
                let amount = self
                    .scan_cmd(env, Some(&command), origin, |p| Ok(p.scan_dimension()?))?
                    .value;
                crate::box_runtime::flush_pending_hchars_with_fuel(
                    &mut self.modes,
                    env.stores,
                    env.diagnostic_effects,
                    self.fuel.fuel_mut(),
                )
                .map_err(TypedOperationError::Application)?;
                crate::vertical::append_vertical_contribution(
                    &mut self.modes,
                    env.stores,
                    Node::Kern {
                        amount,
                        kind: KernKind::Explicit,
                    },
                );
                Ok(StepOutcome::done())
            }
            Meaning::UnexpandablePrimitive(UnexpandablePrimitive::Penalty) => {
                let amount = self
                    .scan_cmd(env, Some(&command), origin, |p| Ok(p.scan_integer()?))?
                    .value;
                crate::box_runtime::flush_pending_hchars_with_fuel(
                    &mut self.modes,
                    env.stores,
                    env.diagnostic_effects,
                    self.fuel.fuel_mut(),
                )
                .map_err(TypedOperationError::Application)?;
                crate::vertical::append_vertical_contribution(
                    &mut self.modes,
                    env.stores,
                    Node::Penalty(amount),
                );
                crate::vertical::build_page_if_outer_vertical(
                    &self.modes,
                    env.stores,
                    env.diagnostic_effects,
                    &self.command,
                )
                .map_err(TypedOperationError::Application)?;
                Ok(StepOutcome::done())
            }
            Meaning::UnexpandablePrimitive(UnexpandablePrimitive::ControlSpace) => {
                match self.modes.current_mode() {
                    Mode::Math | Mode::DisplayMath => {
                        let spec = crate::box_runtime::control_space_glue_spec(env.stores);
                        self.modes.current_list_mutation().push(
                            env.stores,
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
                            env.stores,
                            env.diagnostic_effects,
                            true,
                        )
                        .map_err(TypedOperationError::Application)?;
                        crate::box_runtime::append_control_space_with_fuel(
                            &mut self.modes,
                            env.stores,
                            env.diagnostic_effects,
                            self.fuel.fuel_mut(),
                        )
                        .map_err(TypedOperationError::Application)?;
                    }
                    _ => {
                        crate::box_runtime::append_control_space_with_fuel(
                            &mut self.modes,
                            env.stores,
                            env.diagnostic_effects,
                            self.fuel.fuel_mut(),
                        )
                        .map_err(TypedOperationError::Application)?;
                    }
                }
                Ok(StepOutcome::done())
            }
            Meaning::UnexpandablePrimitive(UnexpandablePrimitive::Char) => {
                let char_origin = self.material_origin(&command);
                let value = self
                    .scan_cmd(env, Some(&command), origin, |p| Ok(p.scan_integer()?))?
                    .value;
                self.execute_character_code(value, char_origin, suppress_left_boundary, env)
            }
            Meaning::UnexpandablePrimitive(UnexpandablePrimitive::Accent) => {
                let accent = self.scan_cmd(env, Some(&command), origin, |p| p.scan_accent())?;
                let step = self
                    .with_transient_command_snapshot(env.stores, |this, stores| {
                        this.apply_accent(
                            accent,
                            stores,
                            env.diagnostic_effects,
                            env.resource_provider,
                        )
                    })
                    .map_err(TypedOperationError::Application)?;
                Ok(StepOutcome::step(step))
            }
            Meaning::UnexpandablePrimitive(UnexpandablePrimitive::Discretionary) => {
                let opening = self.scan_cmd(env, Some(&command), origin, |p| {
                    p.scan_discretionary_opening()
                })?;
                let step = self
                    .begin_discretionary(opening, env.stores, env.diagnostic_effects)
                    .map_err(TypedOperationError::Application)?;
                Ok(StepOutcome::step(step))
            }
            Meaning::UnexpandablePrimitive(UnexpandablePrimitive::DiscretionaryHyphen) => {
                let char_origin = self.material_origin(&command);
                let step = self
                    .apply_discretionary_hyphen(char_origin, env.stores, env.diagnostic_effects)
                    .map_err(TypedOperationError::Application)?;
                Ok(StepOutcome::step(step))
            }
            Meaning::UnexpandablePrimitive(
                primitive @ (UnexpandablePrimitive::HFil
                | UnexpandablePrimitive::HFill
                | UnexpandablePrimitive::HSs
                | UnexpandablePrimitive::HFilNeg),
            ) => {
                if matches!(
                    self.modes.current_mode(),
                    Mode::Vertical | Mode::InternalVertical
                ) {
                    start_paragraph(
                        &mut self.command,
                        &mut self.modes,
                        env.stores,
                        env.diagnostic_effects,
                        true,
                    )
                    .map_err(TypedOperationError::Application)?;
                }
                crate::box_runtime::flush_pending_hchars_with_fuel(
                    &mut self.modes,
                    env.stores,
                    env.diagnostic_effects,
                    self.fuel.fuel_mut(),
                )
                .map_err(TypedOperationError::Application)?;
                self.modes.current_list_mutation().push(
                    env.stores,
                    Node::Glue {
                        origin: tex_state::node::GlueSpecOrigin::Owned,
                        spec: crate::box_runtime::fixed_infinite_glue(primitive),
                        kind: GlueKind::Normal,
                        leader: None,
                    },
                );
                Ok(StepOutcome::done())
            }
            Meaning::UnexpandablePrimitive(
                UnexpandablePrimitive::VSkip
                | UnexpandablePrimitive::VFil
                | UnexpandablePrimitive::VFill
                | UnexpandablePrimitive::VSs
                | UnexpandablePrimitive::VFilNeg,
            ) if matches!(mode, Mode::Math | Mode::DisplayMath) => {
                self.execute_missing_math_shift(command, origin, env)
            }
            Meaning::UnexpandablePrimitive(
                UnexpandablePrimitive::VSkip
                | UnexpandablePrimitive::VFil
                | UnexpandablePrimitive::VFill
                | UnexpandablePrimitive::VSs
                | UnexpandablePrimitive::VFilNeg,
            ) if mode == Mode::Horizontal => {
                self.scan_consuming(env, command, origin, |p, cmd| {
                    p.recover_stop_for_vertical_mode(cmd).map_err(command_error)
                })?;
                Ok(StepOutcome::done())
            }
            Meaning::UnexpandablePrimitive(
                UnexpandablePrimitive::VSkip
                | UnexpandablePrimitive::VFil
                | UnexpandablePrimitive::VFill
                | UnexpandablePrimitive::VSs
                | UnexpandablePrimitive::VFilNeg,
            ) if mode == Mode::RestrictedHorizontal => {
                self.execute_off_save(command, innermost_group, origin, env)
            }
            Meaning::UnexpandablePrimitive(UnexpandablePrimitive::VSkip)
                if matches!(mode, Mode::Vertical | Mode::InternalVertical) =>
            {
                let (value, shared_zero_glue) =
                    self.scan_cmd(env, Some(&command), origin, |p| {
                        let value = p.scan_glue(false)?.value;
                        Ok((value, p.scanned_glue_shared_zero()))
                    })?;
                crate::box_runtime::append_node_to_current_list(
                    &mut self.modes,
                    env.stores,
                    env.diagnostic_effects,
                    Node::Glue {
                        spec: value,
                        kind: GlueKind::Normal,
                        origin: if shared_zero_glue {
                            tex_state::node::GlueSpecOrigin::SharedZero
                        } else {
                            tex_state::node::GlueSpecOrigin::Owned
                        },
                        leader: None,
                    },
                    self.fuel.fuel_mut(),
                )
                .map_err(TypedOperationError::Application)?;
                Ok(StepOutcome::done())
            }
            Meaning::UnexpandablePrimitive(
                primitive @ (UnexpandablePrimitive::VFil
                | UnexpandablePrimitive::VFill
                | UnexpandablePrimitive::VSs
                | UnexpandablePrimitive::VFilNeg),
            ) if matches!(mode, Mode::Vertical | Mode::InternalVertical) => {
                let spec = crate::box_runtime::fixed_infinite_glue(primitive);
                crate::box_runtime::append_node_to_current_list(
                    &mut self.modes,
                    env.stores,
                    env.diagnostic_effects,
                    Node::Glue {
                        origin: tex_state::node::GlueSpecOrigin::Owned,
                        spec,
                        kind: GlueKind::Normal,
                        leader: None,
                    },
                    self.fuel.fuel_mut(),
                )
                .map_err(TypedOperationError::Application)?;
                Ok(StepOutcome::done())
            }
            Meaning::UnexpandablePrimitive(
                primitive @ (UnexpandablePrimitive::Indent | UnexpandablePrimitive::NoIndent),
            ) => {
                let indent = primitive == UnexpandablePrimitive::Indent;
                if matches!(
                    self.modes.current_mode(),
                    Mode::Vertical | Mode::InternalVertical
                ) {
                    start_paragraph(
                        &mut self.command,
                        &mut self.modes,
                        env.stores,
                        env.diagnostic_effects,
                        indent,
                    )
                    .map_err(TypedOperationError::Application)?;
                } else {
                    crate::box_runtime::indent_in_hmode(
                        &mut self.modes,
                        env.stores,
                        env.diagnostic_effects,
                        indent,
                        self.fuel.fuel_mut(),
                    )
                    .map_err(TypedOperationError::Application)?;
                }
                Ok(StepOutcome::done())
            }
            Meaning::UnexpandablePrimitive(UnexpandablePrimitive::QuitVMode) => {
                if matches!(mode, Mode::Vertical | Mode::InternalVertical) {
                    start_paragraph(
                        &mut self.command,
                        &mut self.modes,
                        env.stores,
                        env.diagnostic_effects,
                        true,
                    )
                    .map_err(TypedOperationError::Application)?;
                }
                Ok(StepOutcome::done())
            }
            Meaning::UnexpandablePrimitive(UnexpandablePrimitive::SetLanguage) => {
                if !matches!(mode, Mode::Horizontal | Mode::RestrictedHorizontal) {
                    return self.report_illegal_case_now(command.spelling().semantic_token(), env);
                }
                let language = self
                    .scan_cmd(env, Some(&command), origin, |p| Ok(p.scan_integer()?))?
                    .value;
                let clang = u8::try_from(language).unwrap_or(0);
                let left_hyphen_min =
                    crate::box_runtime::norm_min(env.stores.int_param(IntParam::LEFT_HYPHEN_MIN));
                let right_hyphen_min =
                    crate::box_runtime::norm_min(env.stores.int_param(IntParam::RIGHT_HYPHEN_MIN));
                crate::box_runtime::append_whatsit(
                    &mut self.modes,
                    env.stores,
                    env.diagnostic_effects,
                    self.fuel.fuel_mut(),
                    Whatsit::Language {
                        language: clang,
                        left_hyphen_min,
                        right_hyphen_min,
                    },
                )
                .map_err(TypedOperationError::Application)?;
                self.modes.current_list_mutation().set_hyphen_context(
                    clang,
                    left_hyphen_min,
                    right_hyphen_min,
                );
                Ok(StepOutcome::done())
            }
            Meaning::UnexpandablePrimitive(
                primitive @ (UnexpandablePrimitive::Message
                | UnexpandablePrimitive::ErrMessage
                | UnexpandablePrimitive::Show
                | UnexpandablePrimitive::ShowThe
                | UnexpandablePrimitive::ShowTokens
                | UnexpandablePrimitive::ShowIfs
                | UnexpandablePrimitive::ShowLists
                | UnexpandablePrimitive::ShowGroups
                | UnexpandablePrimitive::ShowBox),
            ) => self.execute_diagnostic_command(command, primitive, origin, env),
            Meaning::UnexpandablePrimitive(UnexpandablePrimitive::Par) => {
                if matches!(mode, Mode::Math | Mode::DisplayMath) {
                    return self.execute_missing_math_shift(command, origin, env);
                }
                if matches!(mode, Mode::Horizontal | Mode::RestrictedHorizontal) {
                    let needs_recovery = self.scan_cmd(env, Some(&command), origin, |p| {
                        Ok(p.paragraph_end_needs_alignment_recovery())
                    })?;
                    if needs_recovery {
                        return self.execute_off_save(command, innermost_group, origin, env);
                    }
                }
                let current_line =
                    i32::try_from(self.command.current_file_line_number()).unwrap_or(i32::MAX);
                if matches!(
                    self.modes.current_mode(),
                    Mode::Vertical | Mode::InternalVertical
                ) {
                    crate::paragraph_end::normal_paragraph(
                        &mut self.modes,
                        env.stores,
                        env.diagnostic_effects,
                    );
                    crate::vertical::build_page_if_outer_vertical(
                        &self.modes,
                        env.stores,
                        env.diagnostic_effects,
                        &self.command,
                    )
                    .map_err(TypedOperationError::Application)?;
                } else {
                    let mut diagnostic_context =
                        command_diagnostic_context(&self.command, self.boxes.output_routine_active);
                    diagnostic_context.current_line = current_line;
                    let mut geometry =
                        pack_geometry_sink(&self.command, &mut self.operation_observations);
                    crate::paragraph_end::end_paragraph_with_fuel(
                        &mut self.modes,
                        env.stores,
                        env.diagnostic_effects,
                        &mut geometry,
                        diagnostic_context,
                        self.fuel.fuel_mut(),
                    )
                    .map_err(TypedOperationError::Application)?;
                }
                Ok(StepOutcome::done())
            }
            Meaning::CharToken {
                cat: Catcode::MathShift,
                ..
            } => {
                if matches!(mode, Mode::Math | Mode::DisplayMath)
                    && innermost_group != Some(GroupKind::MathShift)
                {
                    return self.execute_off_save(command, innermost_group, origin, env);
                }
                let pairing = match mode {
                    Mode::Vertical | Mode::InternalVertical => {
                        unreachable!("§1090 backs a vertical-mode math shift up first")
                    }
                    Mode::Horizontal | Mode::RestrictedHorizontal => {
                        let paired = self.scan_cmd(env, Some(&command), origin, |p| {
                            p.scan_init_math_display_pair(mode == Mode::Horizontal)
                        })?;
                        if paired {
                            MathShiftPairing::Paired
                        } else {
                            MathShiftPairing::Unpaired
                        }
                    }
                    Mode::DisplayMath => MathShiftPairing::ProbeDisplayEnd,
                    Mode::Math if display_eq_no => MathShiftPairing::ProbeDisplayEnd,
                    Mode::Math => MathShiftPairing::Unpaired,
                };
                let step = self
                    .apply_math_shift(
                        pairing,
                        env.stores,
                        env.diagnostic_effects,
                        env.resource_provider,
                    )
                    .map_err(TypedOperationError::Application)?;
                Ok(StepOutcome::step(step))
            }
            Meaning::CharToken {
                ch,
                cat: cat @ (Catcode::Letter | Catcode::Other | Catcode::Space),
            } => {
                let char_origin = self.material_origin(&command);
                if matches!(self.modes.current_mode(), Mode::Math | Mode::DisplayMath) {
                    if !matches!(cat, Catcode::Space) {
                        self.set_math_char(ch, char_origin, env.stores, env.diagnostic_effects)
                            .map_err(TypedOperationError::Application)?;
                    }
                } else {
                    match cat {
                        Catcode::Space => {
                            if matches!(
                                self.modes.current_mode(),
                                Mode::Horizontal | Mode::RestrictedHorizontal
                            ) {
                                crate::box_runtime::append_space_with_fuel(
                                    &mut self.modes,
                                    env.stores,
                                    env.diagnostic_effects,
                                    self.fuel.fuel_mut(),
                                )
                                .map_err(TypedOperationError::Application)?;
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
                                    env.stores,
                                    env.diagnostic_effects,
                                    true,
                                )
                                .map_err(TypedOperationError::Application)?;
                            }
                            self.modes
                                .current_list_mutation()
                                .set_no_boundary(suppress_left_boundary);
                            crate::box_runtime::append_character_with_fuel(
                                &mut self.modes,
                                env.stores,
                                env.diagnostic_effects,
                                ch,
                                char_origin,
                                self.command.profile() == CommandProfile::ETEX26,
                                self.fuel.fuel_mut(),
                            )
                            .map_err(TypedOperationError::Application)?;
                        }
                        _ => unreachable!("canonical character scan restricts catcodes"),
                    }
                }
                let main_loop_active = MainControlParking {
                    character: matches!(cat, Catcode::Letter | Catcode::Other).then_some(ch),
                    resumes_interrupted_fetch: false,
                }
                .post_apply(self.modes.current_mode(), env.stores);
                Ok(StepOutcome {
                    main_loop_active,
                    ..StepOutcome::done()
                })
            }
            Meaning::UnexpandablePrimitive(
                primitive @ (UnexpandablePrimitive::UnPenalty
                | UnexpandablePrimitive::UnKern
                | UnexpandablePrimitive::UnSkip),
            ) => {
                let context = self.scan_cmd(env, Some(&command), origin, |p| {
                    Ok(p.diagnostic_context_coordinate())
                })?;
                let state = &self.command;
                crate::box_runtime::execute_delete_last(
                    primitive,
                    |stores| {
                        state
                            .render_diagnostic_context(context, stores)
                            .map_err(|_| {
                                ExecError::Command(tex_command::CommandError::StaleDelivery)
                            })
                    },
                    &mut self.modes,
                    env.stores,
                    env.diagnostic_effects,
                    self.fuel.fuel_mut(),
                )
                .map_err(TypedOperationError::Application)?;
                Ok(StepOutcome::done())
            }
            Meaning::UnexpandablePrimitive(UnexpandablePrimitive::ItalicCorrection) => {
                match self.modes.current_mode() {
                    Mode::Vertical | Mode::InternalVertical => {
                        self.report_illegal_case_now(command.spelling().semantic_token(), env)
                    }
                    Mode::Horizontal | Mode::RestrictedHorizontal => {
                        crate::box_runtime::append_italic_correction_with_fuel(
                            &mut self.modes,
                            env.stores,
                            env.diagnostic_effects,
                            self.fuel.fuel_mut(),
                        )
                        .map_err(TypedOperationError::Application)?;
                        Ok(StepOutcome::done())
                    }
                    Mode::Math | Mode::DisplayMath => {
                        self.modes.current_list_mutation().push(
                            env.stores,
                            Node::Kern {
                                amount: Scaled::from_raw(0),
                                kind: KernKind::Font,
                            },
                        );
                        Ok(StepOutcome::done())
                    }
                }
            }
            Meaning::UnexpandablePrimitive(UnexpandablePrimitive::NoBoundary) => {
                Ok(StepOutcome::done())
            }
            Meaning::UnexpandablePrimitive(UnexpandablePrimitive::NonScript) => {
                if matches!(mode, Mode::Math | Mode::DisplayMath) {
                    self.modes.current_list_mutation().push(
                        env.stores,
                        Node::Glue {
                            origin: tex_state::node::GlueSpecOrigin::SharedZero,
                            spec: GlueSpec::ZERO,
                            kind: GlueKind::NonScript,
                            leader: None,
                        },
                    );
                    Ok(StepOutcome::done())
                } else {
                    self.execute_missing_math_shift(command, origin, env)
                }
            }
            Meaning::UnexpandablePrimitive(primitive) => {
                self.execute_unclassified_primitive(command, primitive, origin, mode, env)
            }
            meaning => self.execute_unclassified_meaning(
                command,
                meaning,
                origin,
                mode,
                innermost_group,
                suppress_left_boundary,
                env,
            ),
        }
    }

    fn execute_end_or_dump(
        &mut self,
        command: tex_command::CurrentCommand,
        dump: bool,
        origin: OriginId,
        mode: Mode,
        innermost_group: Option<GroupKind>,
        env: &mut StepEnv<'_, '_>,
    ) -> Result<StepOutcome, TypedOperationError> {
        if mode == Mode::Horizontal {
            self.scan_consuming(env, command, origin, |p, cmd| {
                p.recover_stop_for_vertical_mode(cmd).map_err(command_error)
            })?;
            return Ok(StepOutcome::done());
        }
        if mode == Mode::RestrictedHorizontal {
            return self.execute_off_save(command, innermost_group, origin, env);
        }
        if matches!(mode, Mode::Math | Mode::DisplayMath) {
            return self.execute_missing_math_shift(command, origin, env);
        }
        if mode != Mode::Vertical {
            return self.report_illegal_case_now(command.spelling().semantic_token(), env);
        }
        if crate::page_output::job_is_all_over(env.stores) {
            let incomplete_conditions =
                self.scan_cmd(env, Some(&command), origin, |p| Ok(p.final_cleanup()))?;
            env.stores.finish_end_job();
            if dump && self.initex && crate::page_output::job_is_all_over(env.stores) {
                env.stores.start_new_page();
            }
            for raw in 0..tex_state::world::STREAM_SLOT_COUNT as u8 {
                env.stores.close_output_stream(StreamSlot::new(raw));
            }
            self.publish_named_token_list_pushes(env.stores, env.diagnostic_effects);
            if self.initex && dump {
                let receipt = crate::job::FormatDumpReceipt::new(
                    self.capabilities.job_name().to_owned(),
                    env.stores.int_param(IntParam::YEAR),
                    env.stores.int_param(IntParam::MONTH),
                    env.stores.int_param(IntParam::DAY),
                );
                env.stores.make_string_pool_string(&receipt.pool_string());
                self.dumped_format = Some(receipt);
            }
            env.stores
                .world_mut()
                .publish_diagnostic_effects_preserving(env.diagnostic_effects);
            self.end_of_job_final_cleanup(env.stores, dump, incomplete_conditions);
            return Ok(StepOutcome {
                step: ReplayStep::End,
                emit_termination_effect: true,
                ..StepOutcome::done()
            });
        }
        self.scan_consuming(env, command, origin, |p, cmd| {
            p.back_input(cmd).map_err(command_error)
        })?;
        let progress = env.stores.begin_end_job_ejection().map_err(|_| {
            TypedOperationError::Application(ExecError::Fatal(FatalError::confusion(
                "end job page progress",
            )))
        })?;
        crate::page_output::append_end_job_contributions(env.stores);
        crate::page_builder::build_page(env.stores, env.diagnostic_effects, &self.command)
            .map_err(TypedOperationError::Application)?;
        if !env.stores.complete_end_job_ejection(progress) {
            return Err(TypedOperationError::Application(ExecError::Fatal(
                FatalError::confusion("end job page progress"),
            )));
        }
        Ok(StepOutcome::done())
    }

    fn execute_diagnostic_command(
        &mut self,
        command: tex_command::CurrentCommand,
        primitive: UnexpandablePrimitive,
        origin: OriginId,
        env: &mut StepEnv<'_, '_>,
    ) -> Result<StepOutcome, TypedOperationError> {
        match primitive {
            UnexpandablePrimitive::Message | UnexpandablePrimitive::ErrMessage => {
                let tokens = self
                    .scan_cmd(env, Some(&command), origin, |p| p.scan_balanced_text(true))?
                    .tokens;
                env.stores
                    .world_mut()
                    .publish_diagnostic_effects_preserving(env.diagnostic_effects);
                let text = message_tokens_text(env.stores, &tokens);
                if self.observes_mutations() {
                    self.observe_committed([CommandObservation::Effect(EffectRecord {
                        kind: ObservationEffectKind::Message,
                        channel: "terminal".into(),
                        value: ObservationValue::Bytes(text.as_bytes().to_vec()),
                        source: None,
                    })]);
                }
                if primitive == UnexpandablePrimitive::ErrMessage {
                    let context = self.command.output_open_context(env.stores);
                    issue_error_message(env.stores, env.diagnostic_effects, &text, context)
                        .map_err(TypedOperationError::Application)?;
                } else {
                    issue_terminal_message(env.stores, &text);
                }
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::Show | UnexpandablePrimitive::ShowThe => {
                let diagnostic = self.scan_cmd(env, Some(&command), origin, |p| {
                    if primitive == UnexpandablePrimitive::Show {
                        p.scan_show()
                    } else {
                        p.scan_showthe()
                    }
                })?;
                let context = self.command.output_open_context(env.stores);
                print_display_content(env.stores, env.diagnostic_effects, &diagnostic.content);
                self.complete_show_now(env.stores, env.diagnostic_effects, false, context)
                    .map_err(TypedOperationError::Application)?;
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::ShowTokens => {
                let tokens = self
                    .scan_cmd(env, Some(&command), origin, |p| p.scan_showtokens())?
                    .tokens;
                if self.observes_mutations() {
                    let observed = tokens
                        .iter()
                        .map(|word| observed_macro_token(word.semantic_token(), env.stores))
                        .collect();
                    self.observe_committed([CommandObservation::Effect(EffectRecord {
                        kind: ObservationEffectKind::ShowTokens,
                        channel: "showtokens".into(),
                        value: ObservationValue::Tokens(observed),
                        source: None,
                    })]);
                }
                let context = self.command.output_open_context(env.stores);
                let text = show_tokens_tokens_text(env.stores, &tokens);
                let mut diagnostic = env.stores.begin_online_diagnostic(env.diagnostic_effects);
                diagnostic.print_nl("> ").print_rendered(&text);
                diagnostic.end_open();
                self.complete_show_now(env.stores, env.diagnostic_effects, false, context)
                    .map_err(TypedOperationError::Application)?;
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::ShowIfs => {
                let conditions =
                    self.scan_cmd(env, Some(&command), origin, |p| Ok(p.active_conditions()))?;
                let rendered = render_showifs(&conditions);
                if self.observes_mutations() {
                    self.observe_committed([CommandObservation::Effect(EffectRecord {
                        kind: ObservationEffectKind::ShowIfs,
                        channel: "showifs".into(),
                        value: ObservationValue::Name(rendered.clone()),
                        source: None,
                    })]);
                }
                let context = self.command.output_open_context(env.stores);
                let mut diagnostic = env.stores.begin_diagnostic(env.diagnostic_effects);
                diagnostic.print_nl("").print_ln();
                diagnostic.print_rendered(&rendered);
                diagnostic.end(true);
                self.complete_show_now(env.stores, env.diagnostic_effects, true, context)
                    .map_err(TypedOperationError::Application)?;
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::ShowLists => {
                crate::box_runtime::flush_pending_hchars(
                    &mut self.modes,
                    env.stores,
                    env.diagnostic_effects,
                    self.fuel.fuel_mut(),
                )
                .map_err(TypedOperationError::Application)?;
                let context = self.command.output_open_context(env.stores);
                crate::diagnostics::execute_showlists(
                    env.stores,
                    env.diagnostic_effects,
                    &self.modes,
                    self.command.profile(),
                )
                .map_err(TypedOperationError::Application)?;
                self.complete_show_now(env.stores, env.diagnostic_effects, true, context)
                    .map_err(TypedOperationError::Application)?;
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::ShowGroups => {
                let diagnostic = detached_showgroups(
                    env.stores,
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
                let context = self.command.output_open_context(env.stores);
                crate::diagnostics::execute_showgroups(
                    env.stores,
                    env.diagnostic_effects,
                    &diagnostic,
                );
                self.complete_show_now(env.stores, env.diagnostic_effects, true, context)
                    .map_err(TypedOperationError::Application)?;
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::ShowBox => {
                let (index, _) =
                    self.scan_cmd(env, Some(&command), origin, |p| p.scan_showbox())?;
                let context = self.command.output_open_context(env.stores);
                crate::diagnostics::execute_showbox(
                    env.stores,
                    env.diagnostic_effects,
                    index,
                    self.command.profile(),
                );
                self.complete_show_now(env.stores, env.diagnostic_effects, true, context)
                    .map_err(TypedOperationError::Application)?;
                Ok(StepOutcome::done())
            }
            _ => unreachable!("execute_diagnostic_command called for non-diagnostic primitive"),
        }
    }

    fn execute_align_error(
        &mut self,
        command: tex_command::CurrentCommand,
        origin: OriginId,
        env: &mut StepEnv<'_, '_>,
    ) -> Result<StepOutcome, TypedOperationError> {
        enum AlignErrorAction {
            Misplaced {
                token: Token,
                context: Box<tex_command::DiagnosticContextCoordinate>,
            },
            Recovery(Catcode),
        }
        let action = self.scan_consuming(env, command, origin, |processor, cmd| {
            let token = cmd.spelling().semantic_token();
            match processor.recover_align_error(cmd).map_err(command_error)? {
                None => Ok(AlignErrorAction::Misplaced {
                    token,
                    context: Box::new(processor.diagnostic_context_coordinate()),
                }),
                Some(Token::Char {
                    cat: brace @ (Catcode::BeginGroup | Catcode::EndGroup),
                    ..
                }) => Ok(AlignErrorAction::Recovery(brace)),
                Some(_) => Err(ExecError::MissingToken {
                    context: "align_error balancing brace",
                }),
            }
        })?;
        match action {
            AlignErrorAction::Misplaced { token, context } => {
                let context = render_diagnostic_context(&self.command, env.stores, *context)
                    .map_err(TypedOperationError::Application)?;
                crate::diagnostics::report_misplaced_alignment_delimiter(
                    env.stores,
                    env.diagnostic_effects,
                    token,
                    Some(context),
                )
                .map_err(TypedOperationError::Application)?;
            }
            AlignErrorAction::Recovery(brace) => {
                env.stores
                    .world_mut()
                    .publish_diagnostic_effects_preserving(env.diagnostic_effects);
                let (message, opens_simple_group) = match brace {
                    Catcode::BeginGroup => ("Missing { inserted", true),
                    Catcode::EndGroup => ("Missing } inserted", false),
                    _ => unreachable!("AlignErrorAction::Recovery restricts catcode"),
                };
                let context = self.command.output_open_context(env.stores);
                crate::error_report::report_error(
                    env.stores,
                    env.diagnostic_effects,
                    message,
                    &[
                        "I've put in what seems to be necessary to fix",
                        "the current column of the current alignment.",
                        "Try to go on, since this might almost work.",
                    ],
                    context,
                )
                .map_err(TypedOperationError::Application)?;
                self.boxes.recovery_simple_group_pending = opens_simple_group;
            }
        }
        Ok(StepOutcome::done())
    }

    fn execute_illegal_last_item(
        &mut self,
        command: tex_command::CurrentCommand,
        origin: OriginId,
        env: &mut StepEnv<'_, '_>,
    ) -> Result<StepOutcome, TypedOperationError> {
        let token = command.spelling().semantic_token();
        let (context, site) = self.scan_cmd(env, Some(&command), origin, |p| {
            Ok((p.error_context(), p.current_diagnostic_site(Some(&command))))
        })?;
        crate::diagnostics::report_illegal_case_with_site(
            env.stores,
            env.diagnostic_effects,
            token,
            self.modes.current_mode(),
            Some(context),
            Some(site),
        )
        .map_err(TypedOperationError::Application)?;
        Ok(StepOutcome::done())
    }

    /// Exhaustive fallback over [`UnexpandablePrimitive`] so newly added
    /// primitives fail to compile until explicitly routed.
    fn execute_unclassified_primitive(
        &mut self,
        command: tex_command::CurrentCommand,
        primitive: UnexpandablePrimitive,
        origin: OriginId,
        mode: Mode,
        env: &mut StepEnv<'_, '_>,
    ) -> Result<StepOutcome, TypedOperationError> {
        use UnexpandablePrimitive as P;
        match primitive {
            P::Accent
            | P::Advance
            | P::AfterAssignment
            | P::AfterGroup
            | P::BeginGroup
            | P::Box
            | P::CLeaders
            | P::CatCode
            | P::Char
            | P::CharDef
            | P::CloseIn
            | P::CloseOut
            | P::ControlSpace
            | P::Copy
            | P::Count
            | P::CountDef
            | P::Def
            | P::DelCode
            | P::Dimen
            | P::DimenDef
            | P::Discretionary
            | P::Divide
            | P::Dump
            | P::Edef
            | P::End
            | P::EndGroup
            | P::ErrMessage
            | P::Font
            | P::FontDimen
            | P::FutureLet
            | P::Gdef
            | P::HAlign
            | P::HBox
            | P::HFil
            | P::HFilNeg
            | P::HFill
            | P::HRule
            | P::HSkip
            | P::HSs
            | P::HyphenChar
            | P::Hyphenation
            | P::Immediate
            | P::Indent
            | P::Insert
            | P::InteractionMode
            | P::Kern
            | P::LastBox
            | P::LcCode
            | P::Leaders
            | P::Let
            | P::LetterspaceFont
            | P::Lower
            | P::Lowercase
            | P::Marks
            | P::MathCharDef
            | P::MathCode
            | P::Message
            | P::MoveLeft
            | P::MoveRight
            | P::Multiply
            | P::Muskip
            | P::MuskipDef
            | P::NoIndent
            | P::OpenIn
            | P::OpenOut
            | P::Par
            | P::ParShape
            | P::Patterns
            | P::PageDiscards
            | P::PdfAnnot
            | P::PdfCatalog
            | P::PdfColorStack
            | P::PdfDest
            | P::PdfEndLink
            | P::PdfEndThread
            | P::PdfFontAttr
            | P::PdfFontExpand
            | P::PdfGlyphToUnicode
            | P::PdfIncludeChars
            | P::PdfInfo
            | P::PdfLiteral
            | P::PdfCopyFont
            | P::PdfMapFile
            | P::PdfMapLine
            | P::PdfNames
            | P::PdfNoBuiltinToUnicode
            | P::PdfObject
            | P::PdfOutline
            | P::PdfInterwordSpaceOff
            | P::PdfInterwordSpaceOn
            | P::PdfFakeSpace
            | P::PdfRunningLinkOff
            | P::PdfRunningLinkOn
            | P::PdfSpaceFont
            | P::PdfRefXForm
            | P::PdfRefXImage
            | P::PdfReferenceObject
            | P::PdfRestore
            | P::PdfSave
            | P::PdfSavePos
            | P::PdfSnapRefPoint
            | P::PdfSnapY
            | P::PdfSnapYComp
            | P::PdfResetTimer
            | P::PdfSetRandomSeed
            | P::PdfSetMatrix
            | P::PdfStartLink
            | P::PdfStartThread
            | P::PdfThread
            | P::PdfTrailer
            | P::PdfTrailerId
            | P::PdfXForm
            | P::PdfXImage
            | P::ItalicCorrection
            | P::NoBoundary
            | P::NonScript
            | P::Penalty
            | P::PrevDepth
            | P::PrevGraf
            | P::Raise
            | P::Read
            | P::ReadLine
            | P::ScriptFont
            | P::ScriptScriptFont
            | P::SetBox
            | P::SfCode
            | P::Shipout
            | P::Show
            | P::ShowBox
            | P::ShowGroups
            | P::ShowLists
            | P::ShowThe
            | P::ShowTokens
            | P::ShowIfs
            | P::SkewChar
            | P::Skip
            | P::SkipDef
            | P::Special
            | P::TextFont
            | P::Toks
            | P::ToksDef
            | P::UcCode
            | P::UnHBox
            | P::UnHCopy
            | P::UnKern
            | P::UnPenalty
            | P::UnSkip
            | P::UnVBox
            | P::UnVCopy
            | P::SplitDiscards
            | P::Uppercase
            | P::VAlign
            | P::VBox
            | P::VRule
            | P::VSplit
            | P::VTop
            | P::Wd
            | P::Ht
            | P::Dp
            | P::Write
            | P::XLeaders
            | P::Xdef
            | P::Mark
            | P::VAdjust
            | P::SetLanguage
            | P::BatchMode
            | P::ClubPenalties
            | P::DisplayWidowPenalties
            | P::InterLinePenalties
            | P::WidowPenalties
            | P::NonstopMode
            | P::ScrollMode
            | P::QuitVMode
            | P::ErrorStopMode => unreachable!(
                "UnexpandablePrimitive::{primitive:?} has an explicit, mode-complete \
                 dispatch arm and must never reach the exhaustive fallback"
            ),
            P::Global | P::Long | P::Outer | P::Protected | P::IgnoreSpaces => unreachable!(
                "UnexpandablePrimitive::{primitive:?} is consumed by \
                 prepare_substantive_command before main-control dispatch"
            ),
            // TeX82 §1046 `non_math(...)`: math-only commands outside math mode.
            P::Above
            | P::AboveWithDelims
            | P::Atop
            | P::AtopWithDelims
            | P::Delimiter
            | P::DisplayLimits
            | P::DisplayStyle
            | P::Left
            | P::Limits
            | P::MKern
            | P::MSkip
            | P::MathAccent
            | P::MathBin
            | P::MathChar
            | P::MathChoice
            | P::MathClose
            | P::MathInner
            | P::MathOp
            | P::MathOpen
            | P::MathOrd
            | P::MathPunct
            | P::MathRel
            | P::Middle
            | P::NoLimits
            | P::Over
            | P::OverWithDelims
            | P::Overline
            | P::Radical
            | P::Right
            | P::ScriptScriptStyle
            | P::ScriptStyle
            | P::TextStyle
            | P::Underline
            | P::VCenter => self.execute_missing_math_shift(command, origin, env),
            P::EqNo | P::LeftEqNo => {
                self.report_illegal_case_now(command.spelling().semantic_token(), env)
            }
            P::LastKern
            | P::LastPenalty
            | P::LastSkip
            | P::FontCharWd
            | P::FontCharHt
            | P::FontCharDp
            | P::FontCharIc
            | P::ParShapeLength
            | P::ParShapeIndent
            | P::ParShapeDimen
            | P::NumExpr
            | P::DimExpr
            | P::GlueExpr
            | P::MuExpr
            | P::GlueStretch
            | P::GlueShrink
            | P::GlueStretchOrder
            | P::GlueShrinkOrder
            | P::GlueToMu
            | P::MuToGlue => self.execute_illegal_last_item(command, origin, env),
            P::Cr | P::CrCr | P::Span => self.execute_align_error(command, origin, env),
            P::NoAlign | P::Omit => {
                let context = self.command.output_open_context(env.stores);
                let (name, help) = if primitive == P::Omit {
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
                    env.stores,
                    env.diagnostic_effects,
                    name,
                    &help,
                    Some(context),
                )
                .map_err(TypedOperationError::Application)?;
                Ok(StepOutcome::done())
            }
            P::BeginL | P::BeginR | P::EndL | P::EndR => {
                let direction = match primitive {
                    P::BeginL => tex_state::node::Direction::BeginL,
                    P::BeginR => tex_state::node::Direction::BeginR,
                    P::EndL => tex_state::node::Direction::EndL,
                    P::EndR => tex_state::node::Direction::EndR,
                    _ => unreachable!("text-direction primitive matched above"),
                };
                if env.stores.int_param(IntParam::TEX_XET_STATE) > 0 {
                    crate::box_runtime::flush_pending_hchars_with_fuel(
                        &mut self.modes,
                        env.stores,
                        env.diagnostic_effects,
                        self.fuel.fuel_mut(),
                    )
                    .map_err(TypedOperationError::Application)?;
                    self.modes
                        .current_list_mutation()
                        .construct(env.stores, |destination| {
                            destination.direction(direction);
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
                    let context = self.command.output_open_context(env.stores);
                    report_escaped_error(
                        env.stores,
                        env.diagnostic_effects,
                        "Improper ",
                        name,
                        "",
                        &["Sorry, this optional e-TeX feature has been disabled."],
                        context,
                    )
                    .map_err(TypedOperationError::Application)?;
                }
                Ok(StepOutcome::done())
            }
            P::DiscretionaryHyphen
            | P::GlobalDefs
            | P::PdfEfCode
            | P::PdfKnacCode
            | P::PdfKnbcCode
            | P::PdfKnbsCode
            | P::PdfLpCode
            | P::PdfNoLigatures
            | P::PdfRpCode
            | P::PdfShbsCode
            | P::PdfStbsCode
            | P::PdfTagCode
            | P::SpaceFactor
            | P::VFil
            | P::VFilNeg
            | P::VFill
            | P::VSkip
            | P::VSs => Err(TypedOperationError::Scan(
                ExecError::UnimplementedPrimitive {
                    primitive,
                    mode,
                    origin: command.origin(),
                }
                .capture_command_origin(origin),
            )),
        }
    }

    /// Exhaustive fallback over [`Meaning`] so newly added meanings fail to
    /// compile until explicitly routed.
    #[allow(clippy::too_many_arguments)]
    fn execute_unclassified_meaning(
        &mut self,
        command: tex_command::CurrentCommand,
        meaning: Meaning,
        origin: OriginId,
        mode: Mode,
        innermost_group: Option<GroupKind>,
        suppress_left_boundary: bool,
        env: &mut StepEnv<'_, '_>,
    ) -> Result<StepOutcome, TypedOperationError> {
        match meaning {
            Meaning::Relax => {
                crate::box_runtime::flush_pending_hchars_with_fuel(
                    &mut self.modes,
                    env.stores,
                    env.diagnostic_effects,
                    self.fuel.fuel_mut(),
                )
                .map_err(TypedOperationError::Application)?;
                Ok(StepOutcome::done())
            }
            Meaning::InternalInteger(_) => self.execute_illegal_last_item(command, origin, env),
            Meaning::CharToken { ch, cat } => {
                self.execute_unclassified_char_token(command, ch, cat, origin, mode, env)
            }
            Meaning::UnexpandablePrimitive(_) => {
                unreachable!("unexpandable primitives are classified above")
            }
            Meaning::CountRegister(_)
            | Meaning::DimenRegister(_)
            | Meaning::SkipRegister(_)
            | Meaning::MuskipRegister(_)
            | Meaning::ToksRegister(_)
            | Meaning::IntParam(_)
            | Meaning::DimenParam(_)
            | Meaning::GlueParam(_)
            | Meaning::MuGlueParam(_)
            | Meaning::TokParam(_)
            | Meaning::PageDimension(_)
            | Meaning::PageInteger(_)
            | Meaning::Font(_) => {
                unreachable!("assignment meanings are handled by execute_assignment_command")
            }
            Meaning::CharGiven(ch) => {
                let char_origin = self.material_origin(&command);
                self.execute_character_code(ch as i32, char_origin, suppress_left_boundary, env)
            }
            Meaning::MathCharGiven(_) => self.execute_missing_math_shift(command, origin, env),
            Meaning::Undefined => unreachable!("undefined_cs escaped expanded delivery"),
            Meaning::ExpandablePrimitive(tex_state::meaning::ExpandablePrimitive::EndCsName) => {
                let context = self.command.output_open_context(env.stores);
                report_escaped_error(
                    env.stores,
                    env.diagnostic_effects,
                    "Extra ",
                    "endcsname",
                    "",
                    &["I'm ignoring this, since I wasn't doing a \\csname."],
                    context,
                )
                .map_err(TypedOperationError::Application)?;
                Ok(StepOutcome::done())
            }
            Meaning::ExpandablePrimitive(_) | Meaning::Unknown(_) => {
                Err(TypedOperationError::Scan(
                    unimplemented_meaning(&command, meaning, mode).capture_command_origin(origin),
                ))
            }
            Meaning::EndV => {
                if matches!(mode, Mode::Math | Mode::DisplayMath) {
                    self.execute_missing_math_shift(command, origin, env)
                } else {
                    self.execute_off_save(command, innermost_group, origin, env)
                }
            }
        }
    }

    fn execute_unclassified_char_token(
        &mut self,
        command: tex_command::CurrentCommand,
        ch: char,
        cat: Catcode,
        origin: OriginId,
        mode: Mode,
        env: &mut StepEnv<'_, '_>,
    ) -> Result<StepOutcome, TypedOperationError> {
        match cat {
            Catcode::Superscript | Catcode::Subscript => {
                self.execute_missing_math_shift(command, origin, env)
            }
            Catcode::Parameter => {
                self.report_illegal_case_now(command.spelling().semantic_token(), env)
            }
            Catcode::AlignmentTab | Catcode::EndLine => {
                self.execute_align_error(command, origin, env)
            }
            Catcode::Escape
            | Catcode::Active
            | Catcode::Ignored
            | Catcode::Comment
            | Catcode::Invalid => Err(TypedOperationError::Scan(
                unimplemented_meaning(&command, Meaning::CharToken { ch, cat }, mode)
                    .capture_command_origin(origin),
            )),
            Catcode::BeginGroup
            | Catcode::EndGroup
            | Catcode::MathShift
            | Catcode::Space
            | Catcode::Letter
            | Catcode::Other => {
                unreachable!("these character categories are dispatched above")
            }
        }
    }
}
