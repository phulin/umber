//! Direct scan-and-apply execution for boxes, leaders, rules, shipout, inserts, and marks.

use super::*;

#[derive(Clone, Debug)]
enum DirectLeaderTarget {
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

struct ScannedLeaderGlue {
    glue: GlueSpec,
    shared_zero_glue: bool,
}

impl MainControl {
    /// Returns whether `meaning` belongs to the direct box/leader/rule/mark family.
    pub(super) fn is_box_or_rule_command(meaning: ResolvedMeaning, mode: Mode) -> bool {
        match meaning {
            ResolvedMeaning::Static(Meaning::UnexpandablePrimitive(
                UnexpandablePrimitive::HRule
                | UnexpandablePrimitive::VRule
                | UnexpandablePrimitive::VSplit
                | UnexpandablePrimitive::Box
                | UnexpandablePrimitive::Copy
                | UnexpandablePrimitive::UnHBox
                | UnexpandablePrimitive::UnHCopy
                | UnexpandablePrimitive::UnVBox
                | UnexpandablePrimitive::UnVCopy
                | UnexpandablePrimitive::PageDiscards
                | UnexpandablePrimitive::SplitDiscards
                | UnexpandablePrimitive::LastBox
                | UnexpandablePrimitive::Raise
                | UnexpandablePrimitive::Lower
                | UnexpandablePrimitive::MoveLeft
                | UnexpandablePrimitive::MoveRight
                | UnexpandablePrimitive::Leaders
                | UnexpandablePrimitive::CLeaders
                | UnexpandablePrimitive::XLeaders
                | UnexpandablePrimitive::Shipout
                | UnexpandablePrimitive::HBox
                | UnexpandablePrimitive::VBox
                | UnexpandablePrimitive::VTop
                | UnexpandablePrimitive::Insert
                | UnexpandablePrimitive::VAdjust
                | UnexpandablePrimitive::Mark
                | UnexpandablePrimitive::Marks,
            )) => true,
            ResolvedMeaning::Static(Meaning::UnexpandablePrimitive(
                UnexpandablePrimitive::VCenter,
            )) => matches!(mode, Mode::Math | Mode::DisplayMath),
            _ => false,
        }
    }

    /// Completes a pending leader payload (`self.boxes.pending_leader`) using
    /// the newly delivered command as TeX82 §1078's following glue.
    pub(super) fn execute_pending_leader_glue(
        &mut self,
        command: tex_command::CurrentCommand,
        mode: Mode,
        env: &mut StepEnv<'_, '_>,
    ) -> Result<StepOutcome, TypedOperationError> {
        let (kind, payload) = self
            .boxes
            .pending_leader
            .clone()
            .expect("caller verified pending_leader");
        let origin = command.origin();
        let scanned = self.scan_consuming(env, command, origin, |processor, mut current| {
            if matches!(
                current.meaning(),
                ResolvedMeaning::Static(
                    Meaning::CharToken {
                        cat: Catcode::Space,
                        ..
                    } | Meaning::Relax
                )
            ) {
                let mut destination = None;
                if next_non_blank_non_relax_x_token_into(processor, &mut destination)
                    .map_err(command_error)?
                    != tex_command::DeliveryStatus::Command
                {
                    return Err(ExecError::MissingToken {
                        context: "leader glue",
                    });
                }
                current = destination
                    .take()
                    .expect("command status initializes destination");
            }
            let glue_origin = current.origin();
            scan_leader_glue_from_command(processor, current, mode)
                .map_err(|error| error.capture_command_origin(glue_origin))
        })?;
        self.apply_leader_glue_result(DirectLeaderTarget::Payload { kind, payload }, scanned, env)?;
        Ok(StepOutcome::done())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn execute_box_or_rule_command(
        &mut self,
        command: tex_command::CurrentCommand,
        env: &mut StepEnv<'_, '_>,
        origin: OriginId,
        mode: Mode,
        innermost_group: Option<GroupKind>,
    ) -> Result<StepOutcome, TypedOperationError> {
        let ResolvedMeaning::Static(Meaning::UnexpandablePrimitive(primitive)) = command.meaning()
        else {
            unreachable!("caller verified box/rule primitive")
        };

        match primitive {
            UnexpandablePrimitive::HRule if matches!(mode, Mode::Math | Mode::DisplayMath) => {
                self.execute_missing_math_shift(command, origin, env)
            }
            UnexpandablePrimitive::HRule if mode == Mode::Horizontal => {
                self.scan_consuming(env, command, origin, |p, cmd| {
                    p.recover_stop_for_vertical_mode(cmd).map_err(command_error)
                })?;
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::HRule if mode == Mode::RestrictedHorizontal => {
                let context = self.command.output_open_context(env.stores);
                report_escaped_error(
                    env.stores,
                    env.diagnostic_effects,
                    "You can't use `",
                    "hrule",
                    "' here except with leaders",
                    &[
                        "To put a horizontal rule in an hbox or an alignment,",
                        "you should use \\leaders or \\hrulefill (see The TeXbook).",
                    ],
                    context,
                )
                .map_err(TypedOperationError::Application)?;
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::HRule | UnexpandablePrimitive::VRule => {
                let spec =
                    self.scan_cmd(env, Some(&command), origin, |p| p.scan_rule_spec(primitive))?;
                self.apply_scanned_rule(
                    env.stores,
                    env.diagnostic_effects,
                    spec.width,
                    spec.height,
                    spec.depth,
                    primitive == UnexpandablePrimitive::HRule,
                )
                .map_err(TypedOperationError::Application)?;
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::VSplit => {
                let split = self.scan_cmd(env, Some(&command), origin, |p| p.scan_vsplit())?;
                if let Some(context) = &split.missing_to_context {
                    report_missing_vsplit_to(context, env.diagnostic_effects, env.stores)
                        .map_err(TypedOperationError::Application)?;
                }
                let diagnostic_context =
                    command_diagnostic_context(&self.command, self.boxes.output_routine_active);
                let mut geometry =
                    pack_geometry_sink(&self.command, &mut self.operation_observations);
                let node = crate::box_runtime::split_vbox_register(
                    env.stores,
                    env.diagnostic_effects,
                    &mut geometry,
                    &diagnostic_context,
                    split.index,
                    split.height,
                    &split.split_context,
                )
                .map_err(TypedOperationError::Application)?;
                let context = self.boxes.take_box_context(false);
                self.box_end(
                    context,
                    node,
                    env.stores,
                    env.diagnostic_effects,
                    env.resource_provider,
                )
                .map_err(TypedOperationError::Application)?;
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::Box | UnexpandablePrimitive::Copy => {
                let copy = primitive == UnexpandablePrimitive::Copy;
                let ships_out = self.boxes.pending_shipout;
                let register =
                    self.scan_cmd(env, Some(&command), origin, |p| p.scan_box_register())?;
                let pinned = (ships_out && copy)
                    .then(|| env.stores.pin_box_for_shipout(register.index))
                    .flatten();
                let node = match pinned {
                    Some(node) => Some(node),
                    None => {
                        let id = read_box_register(register.index, copy, env.stores);
                        crate::box_runtime::first_box_node(env.stores, id)
                    }
                };
                let context = self.boxes.take_box_context(ships_out);
                self.box_end(
                    context,
                    node,
                    env.stores,
                    env.diagnostic_effects,
                    env.resource_provider,
                )
                .map_err(TypedOperationError::Application)?;
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::UnVBox
            | UnexpandablePrimitive::UnVCopy
            | UnexpandablePrimitive::PageDiscards
            | UnexpandablePrimitive::SplitDiscards
                if mode == Mode::Horizontal =>
            {
                self.scan_consuming(env, command, origin, |p, cmd| {
                    p.recover_stop_for_vertical_mode(cmd).map_err(command_error)
                })?;
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::UnVBox
            | UnexpandablePrimitive::UnVCopy
            | UnexpandablePrimitive::PageDiscards
            | UnexpandablePrimitive::SplitDiscards
                if mode == Mode::RestrictedHorizontal =>
            {
                self.execute_off_save(command, innermost_group, origin, env)
            }
            UnexpandablePrimitive::PageDiscards | UnexpandablePrimitive::SplitDiscards
                if matches!(mode, Mode::Math | Mode::DisplayMath) =>
            {
                self.execute_missing_math_shift(command, origin, env)
            }
            UnexpandablePrimitive::PageDiscards | UnexpandablePrimitive::SplitDiscards => {
                crate::box_runtime::execute_scanned_saved_vertical_discards(
                    primitive,
                    &mut self.modes,
                    env.stores,
                    env.diagnostic_effects,
                    self.fuel.fuel_mut(),
                )
                .map_err(TypedOperationError::Application)?;
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::UnHBox
            | UnexpandablePrimitive::UnHCopy
            | UnexpandablePrimitive::UnVBox
            | UnexpandablePrimitive::UnVCopy => {
                let (index, error_context) = self.scan_cmd(env, Some(&command), origin, |p| {
                    let register = p.scan_box_register()?;
                    Ok((register.index, p.diagnostic_context_coordinate()))
                })?;
                let state = &self.command;
                crate::box_runtime::execute_scanned_unbox_with_error_context(
                    primitive,
                    index,
                    &mut self.modes,
                    env.stores,
                    env.diagnostic_effects,
                    self.fuel.fuel_mut(),
                    |stores| {
                        state
                            .render_diagnostic_context(error_context, stores)
                            .map_err(|_| {
                                ExecError::Command(tex_command::CommandError::StaleDelivery)
                            })
                    },
                )
                .map_err(TypedOperationError::Application)?;
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::LastBox => {
                let error_context = self.scan_cmd(env, Some(&command), origin, |p| {
                    Ok(p.diagnostic_context_coordinate())
                })?;
                let state = &self.command;
                let node = crate::box_runtime::take_last_box(
                    &mut self.modes,
                    env.stores,
                    env.diagnostic_effects,
                    self.fuel.fuel_mut(),
                    |stores| {
                        state
                            .render_diagnostic_context(error_context, stores)
                            .map_err(|_| {
                                ExecError::Command(tex_command::CommandError::StaleDelivery)
                            })
                    },
                )
                .map_err(TypedOperationError::Application)?;
                let context = self.boxes.take_box_context(false);
                self.box_end(
                    context,
                    node,
                    env.stores,
                    env.diagnostic_effects,
                    env.resource_provider,
                )
                .map_err(TypedOperationError::Application)?;
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::Raise | UnexpandablePrimitive::Lower => {
                if matches!(mode, Mode::Vertical | Mode::InternalVertical) {
                    self.report_illegal_case_now(command.spelling().semantic_token(), env)
                } else {
                    let mut shift = self
                        .scan_cmd(env, Some(&command), origin, |p| p.scan_box_shift(primitive))?;
                    self.apply_box_shift(&mut shift, env.stores, env.diagnostic_effects)
                        .map_err(TypedOperationError::Application)?;
                    Ok(StepOutcome::done())
                }
            }
            UnexpandablePrimitive::MoveLeft | UnexpandablePrimitive::MoveRight => {
                if matches!(mode, Mode::Vertical | Mode::InternalVertical) {
                    let mut shift = self
                        .scan_cmd(env, Some(&command), origin, |p| p.scan_box_shift(primitive))?;
                    self.apply_box_shift(&mut shift, env.stores, env.diagnostic_effects)
                        .map_err(TypedOperationError::Application)?;
                    Ok(StepOutcome::done())
                } else {
                    self.report_illegal_case_now(command.spelling().semantic_token(), env)
                }
            }
            UnexpandablePrimitive::Leaders
            | UnexpandablePrimitive::CLeaders
            | UnexpandablePrimitive::XLeaders => {
                enum ScannedLeaders {
                    Missing,
                    BeginBox(ScannedBoxConstruction, GlueKind),
                    Completed(DirectLeaderTarget, Option<ScannedLeaderGlue>),
                }
                let kind = crate::box_runtime::leader_glue_kind(primitive);
                let scanned = self.scan_exec(env, Some(&command), origin, |p| {
                    let payload = p.scan_leader_payload().map_err(command_error)?;
                    match payload {
                        ScannedLeaderPayload::Missing => Ok(ScannedLeaders::Missing),
                        ScannedLeaderPayload::Construction(construction) => {
                            Ok(ScannedLeaders::BeginBox(construction, kind))
                        }
                        ScannedLeaderPayload::Rule(rule) => {
                            let target = DirectLeaderTarget::Payload {
                                kind,
                                payload: LeaderPayload::Rule {
                                    width: rule.width,
                                    height: rule.height,
                                    depth: rule.depth,
                                },
                            };
                            let glue = scan_next_leader_glue(p, mode)?;
                            Ok(ScannedLeaders::Completed(target, glue))
                        }
                        ScannedLeaderPayload::BoxRegister { index, copy } => {
                            let target = DirectLeaderTarget::Register { kind, index, copy };
                            let glue = scan_next_leader_glue(p, mode)?;
                            Ok(ScannedLeaders::Completed(target, glue))
                        }
                    }
                })?;
                match scanned {
                    ScannedLeaders::Missing => {
                        report_missing_box(&self.command, env.diagnostic_effects, env.stores)
                            .map_err(TypedOperationError::Application)?;
                    }
                    ScannedLeaders::BeginBox(construction, leader_kind) => {
                        let kind = ReplayBoxKind::from_scanned(construction.kind);
                        let packing = match construction.packing {
                            ScannedPackingSpec::Natural => PackSpec::Natural,
                            ScannedPackingSpec::Exactly(size) => PackSpec::Exactly(size),
                            ScannedPackingSpec::Spread(size) => PackSpec::Spread(size),
                        };
                        enter_group(
                            env.stores,
                            &mut self.command,
                            env.diagnostic_effects,
                            kind.group_kind(),
                        );
                        self.modes
                            .push_at_line(
                                if kind.horizontal() {
                                    Mode::RestrictedHorizontal
                                } else {
                                    Mode::InternalVertical
                                },
                                i32::try_from(self.command.current_file_line_number())
                                    .unwrap_or(i32::MAX),
                            )
                            .map_err(TypedOperationError::Application)?;
                        if !kind.horizontal() {
                            self.commit_box_normal_paragraph(env.stores, env.diagnostic_effects);
                        }
                        self.boxes.active_boxes.push(ActiveReplayBox {
                            target: None,
                            ships_out: false,
                            kind,
                            group_kind: kind.group_kind(),
                            packing,
                            leader_kind: Some(leader_kind),
                            shift: None,
                        });
                        schedule_everybox(&mut self.command, env.stores, kind.horizontal());
                    }
                    ScannedLeaders::Completed(target, glue) => {
                        self.apply_leader_glue_result(target, glue, env)?;
                    }
                }
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::Shipout => {
                self.boxes.pending_shipout = true;
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::HBox
            | UnexpandablePrimitive::VBox
            | UnexpandablePrimitive::VTop
            | UnexpandablePrimitive::VCenter => {
                let construction = self.scan_cmd(env, Some(&command), origin, |p| {
                    p.scan_box_construction(primitive)
                })?;
                let target = self.boxes.pending_setbox.take();
                let ships_out = std::mem::take(&mut self.boxes.pending_shipout);
                self.begin_replay_box(
                    construction,
                    target,
                    ships_out,
                    env.stores,
                    env.diagnostic_effects,
                )
                .map_err(TypedOperationError::Application)?;
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::Insert => {
                let construction = self.scan_cmd(env, Some(&command), origin, |p| {
                    p.scan_insert_construction(false)
                })?;
                self.apply_begin_insert(construction, env)
                    .map_err(TypedOperationError::Application)?;
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::VAdjust => {
                if matches!(mode, Mode::Vertical | Mode::InternalVertical) {
                    self.report_illegal_case_now(command.spelling().semantic_token(), env)
                } else {
                    let construction = self.scan_cmd(env, Some(&command), origin, |p| {
                        p.scan_insert_construction(true)
                    })?;
                    self.apply_begin_insert(construction, env)
                        .map_err(TypedOperationError::Application)?;
                    Ok(StepOutcome::done())
                }
            }
            UnexpandablePrimitive::Mark => {
                let tokens = self.scan_cmd(env, Some(&command), origin, |p| {
                    Ok(p.scan_balanced_text(true)?.tokens)
                })?;
                self.apply_mark(0, &tokens, env)
                    .map_err(TypedOperationError::Application)?;
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::Marks => {
                let (class, tokens) = self.scan_cmd(env, Some(&command), origin, |p| {
                    let class = p.scan_extended_register_index()?;
                    let text = p.scan_balanced_text(true)?;
                    Ok((class, text.tokens))
                })?;
                self.apply_mark(class, &tokens, env)
                    .map_err(TypedOperationError::Application)?;
                Ok(StepOutcome::done())
            }
            _ => unreachable!("caller verified box/rule primitive"),
        }
    }

    fn apply_leader_glue_result(
        &mut self,
        target: DirectLeaderTarget,
        glue: Option<ScannedLeaderGlue>,
        env: &mut StepEnv<'_, '_>,
    ) -> Result<(), TypedOperationError> {
        let Some(ScannedLeaderGlue {
            glue,
            shared_zero_glue,
        }) = glue
        else {
            self.boxes.pending_leader = None;
            let context = self.command.output_open_context(env.stores);
            crate::error_report::report_error(
                env.stores,
                env.diagnostic_effects,
                "Leaders not followed by proper glue",
                &[
                    "You should say `\\leaders <box or rule><hskip or vskip>'.",
                    "I found the <box or rule>, but there's no suitable",
                    "<hskip or vskip>, so I'm ignoring these leaders.",
                ],
                context,
            )
            .map_err(TypedOperationError::Application)?;
            return Ok(());
        };
        let origin = if shared_zero_glue {
            tex_state::node::GlueSpecOrigin::SharedZero
        } else {
            tex_state::node::GlueSpecOrigin::Owned
        };
        match target {
            DirectLeaderTarget::Payload { kind, payload } => {
                self.boxes.pending_leader = None;
                crate::box_runtime::append_leader_contribution(
                    &mut self.modes,
                    env.stores,
                    env.diagnostic_effects,
                    kind,
                    payload,
                    glue,
                    origin,
                    self.fuel.fuel_mut(),
                )
                .map_err(TypedOperationError::Application)?;
                crate::vertical::build_page_if_outer_vertical(
                    &self.modes,
                    env.stores,
                    env.diagnostic_effects,
                    &self.command,
                )
                .map_err(TypedOperationError::Application)?;
            }
            DirectLeaderTarget::Register { kind, index, copy } => {
                if let Some(payload) =
                    crate::box_runtime::take_register_payload(env.stores, index, copy)
                {
                    crate::box_runtime::append_leader_contribution(
                        &mut self.modes,
                        env.stores,
                        env.diagnostic_effects,
                        kind,
                        payload,
                        glue,
                        origin,
                        self.fuel.fuel_mut(),
                    )
                    .map_err(TypedOperationError::Application)?;
                    crate::vertical::build_page_if_outer_vertical(
                        &self.modes,
                        env.stores,
                        env.diagnostic_effects,
                        &self.command,
                    )
                    .map_err(TypedOperationError::Application)?;
                }
            }
        }
        Ok(())
    }

    fn apply_begin_insert(
        &mut self,
        mut construction: ScannedInsertConstruction,
        env: &mut StepEnv<'_, '_>,
    ) -> Result<(), ExecError> {
        let mut class = construction.class;
        if !construction.is_vadjust && class == 255 {
            let mut report = env.stores.print_err("You can't ");
            report
                .print_esc("insert")
                .print_int(255)
                .help(&["I'm changing to \\insert0; box 255 is special."]);
            if let Some(context) = construction.reserved_class_context.take() {
                report.context(context);
            }
            report.error().defer_recovery(env.diagnostic_effects)?;
            class = 0;
        }
        let class = class as u16;
        enter_group(
            env.stores,
            &mut self.command,
            env.diagnostic_effects,
            GroupKind::Insert,
        );
        self.modes.push_at_line(
            Mode::InternalVertical,
            i32::try_from(self.command.current_file_line_number()).unwrap_or(i32::MAX),
        )?;
        crate::paragraph_end::normal_paragraph(&mut self.modes, env.stores, env.diagnostic_effects);
        self.boxes.active_boxes.push(ActiveReplayBox {
            target: None,
            ships_out: false,
            kind: ReplayBoxKind::Insert(class, construction.pre),
            group_kind: GroupKind::Insert,
            packing: PackSpec::Natural,
            leader_kind: None,
            shift: None,
        });
        Ok(())
    }

    fn apply_mark(
        &mut self,
        class: u16,
        tokens: &[tex_state::token::TokenWord],
        env: &mut StepEnv<'_, '_>,
    ) -> Result<(), ExecError> {
        crate::box_runtime::flush_pending_hchars_with_fuel(
            &mut self.modes,
            env.stores,
            env.diagnostic_effects,
            self.fuel.fuel_mut(),
        )?;
        let tokens =
            env.stores
                .allocate_node_token_list(tokens)
                .map_err(|_| ExecError::MissingToken {
                    context: "mark token list",
                })?;
        crate::vertical::append_vertical_contribution(
            &mut self.modes,
            env.stores,
            Node::Mark { class, tokens },
        );
        Ok(())
    }
}

fn scan_next_leader_glue(
    processor: &mut CommandProcessor<'_>,
    mode: Mode,
) -> Result<Option<ScannedLeaderGlue>, ExecError> {
    let mut destination = None;
    if next_non_blank_non_relax_x_token_into(processor, &mut destination).map_err(command_error)?
        != tex_command::DeliveryStatus::Command
    {
        return Err(ExecError::MissingToken {
            context: "leader glue",
        });
    }
    let command = destination
        .take()
        .expect("command status initializes destination");
    scan_leader_glue_from_command(processor, command, mode)
}

fn scan_leader_glue_from_command(
    processor: &mut CommandProcessor<'_>,
    command: tex_command::CurrentCommand,
    mode: Mode,
) -> Result<Option<ScannedLeaderGlue>, ExecError> {
    let horizontal = matches!(
        mode,
        Mode::Horizontal | Mode::RestrictedHorizontal | Mode::Math | Mode::DisplayMath
    );
    let primitive = match command.meaning() {
        ResolvedMeaning::Static(Meaning::UnexpandablePrimitive(primitive)) => primitive,
        _ => {
            processor.back_input(command).map_err(command_error)?;
            return Ok(None);
        }
    };
    if (horizontal && primitive == UnexpandablePrimitive::HSkip)
        || (!horizontal && primitive == UnexpandablePrimitive::VSkip)
    {
        let glue = processor.scan_glue(false).map_err(command_error)?.value;
        return Ok(Some(ScannedLeaderGlue {
            glue,
            shared_zero_glue: processor.scanned_glue_shared_zero(),
        }));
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
        processor.back_input(command).map_err(command_error)?;
        return Ok(None);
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
    Ok(Some(ScannedLeaderGlue {
        glue,
        shared_zero_glue: false,
    }))
}

impl MainControl {
    /// TeX82 §§1068/1085/1086/1168: closes the active box/insert/vcenter group.
    pub(super) fn execute_box_end_group(
        &mut self,
        ships_out: bool,
        current_line: i32,
        env: &mut StepEnv<'_, '_>,
    ) -> Result<StepOutcome, TypedOperationError> {
        let stores = &mut *env.stores;
        let diagnostic_effects = &mut *env.diagnostic_effects;
        let resource_provider = &mut *env.resource_provider;
        let (box_kind, group_kind, packing, leader_kind, shift, has_target) = self
            .boxes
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
            .ok_or(TypedOperationError::Application(ExecError::MissingToken {
                context: "box group",
            }))?;
        if let ReplayBoxKind::Insert(class, pre) = box_kind {
            let step = self
                .finish_insert_or_adjust_group(class, pre, stores, diagnostic_effects)
                .map_err(TypedOperationError::Application)?;
            self.boxes
                .active_boxes
                .pop()
                .expect("successful insert completion retains its active owner");
            return Ok(StepOutcome::step(step));
        }
        if !box_kind.horizontal() {
            let mut diagnostic_context =
                command_diagnostic_context(&self.command, self.boxes.output_routine_active);
            diagnostic_context.current_line = current_line;
            let mut geometry = pack_geometry_sink(&self.command, &mut self.operation_observations);
            crate::paragraph_end::end_paragraph_with_fuel(
                &mut self.modes,
                stores,
                diagnostic_effects,
                &mut geometry,
                diagnostic_context,
                self.fuel.fuel_mut(),
            )
            .map_err(TypedOperationError::Application)?;
        }
        let mut level = crate::box_runtime::commit_current_list(
            &mut self.modes,
            stores,
            diagnostic_effects,
            self.fuel.fuel_mut(),
        )
        .map_err(TypedOperationError::Application)?;
        let children = level.list_mutation().take_nodes();
        let box_max_depth = stores.dimen_param(DimenParam::BOX_MAX_DEPTH);
        self.warn_cross_file_group_close(stores, diagnostic_effects);
        let aftergroup =
            leave_group_payloads(stores, &mut self.command, diagnostic_effects, group_kind)
                .map_err(|_| {
                    TypedOperationError::Application(ExecError::MissingToken {
                        context: "box group",
                    })
                })?;
        self.schedule_aftergroup_tokens(stores, diagnostic_effects, aftergroup)
            .map_err(TypedOperationError::Application)?;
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
                    let mut geometry =
                        pack_geometry_sink(&self.command, &mut self.operation_observations);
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
                    let mut geometry =
                        pack_geometry_sink(&self.command, &mut self.operation_observations);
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
            return Ok(StepOutcome::done());
        }
        if let Some(kind) = leader_kind {
            let payload = crate::box_runtime::payload_from_node(node).ok_or(
                TypedOperationError::Application(ExecError::MissingToken {
                    context: "leader box payload",
                }),
            )?;
            self.boxes.pending_leader = Some((kind, payload));
            self.boxes
                .active_boxes
                .pop()
                .expect("successful leader completion retains its active owner");
        } else if ships_out {
            self.boxes
                .active_boxes
                .pop()
                .expect("successful shipout packaging retains its active owner");
            self.shipout_node_now(node, stores, diagnostic_effects, resource_provider)
                .map_err(TypedOperationError::Application)?;
        } else if has_target {
            let target = self
                .boxes
                .active_boxes
                .pop()
                .expect("successful setbox packaging retains its active owner")
                .target
                .expect("setbox completion retains its target");
            let boxed = stores.publish_page_nodes(vec![node]);
            self.commit_set_box_target(target, Some(boxed), stores, diagnostic_effects);
        } else {
            let mut node = node;
            if let Some(shift) = shift {
                crate::box_runtime::apply_box_shift_delta(&mut node, shift.delta)
                    .map_err(TypedOperationError::Application)?;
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
            )
            .map_err(TypedOperationError::Application)?;
            crate::vertical::build_page_if_outer_vertical(
                &self.modes,
                stores,
                diagnostic_effects,
                &self.command,
            )
            .map_err(TypedOperationError::Application)?;
        }
        Ok(StepOutcome::done())
    }

    /// TeX82 §1026: closes the live `\output` routine group and resumes page building.
    pub(super) fn execute_end_output_routine(
        &mut self,
        env: &mut StepEnv<'_, '_>,
    ) -> Result<StepOutcome, TypedOperationError> {
        let stores = &mut *env.stores;
        let diagnostic_effects = &mut *env.diagnostic_effects;
        let resource_provider = &mut *env.resource_provider;
        let output_context = self.command.output_open_context(stores);
        let unbalanced = self
            .with_live_processor(stores, diagnostic_effects, resource_provider, |processor| {
                processor
                    .finish_selected_output_routine()
                    .map_err(command_error)
            })
            .map_err(TypedOperationError::Application)?;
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
            )
            .map_err(TypedOperationError::Application)?;
        }
        let context = self.command.output_close_context(stores);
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
        )
        .map_err(TypedOperationError::Application)?;
        let mut output_level = crate::box_runtime::commit_current_list(
            &mut self.modes,
            stores,
            diagnostic_effects,
            self.fuel.fuel_mut(),
        )
        .map_err(TypedOperationError::Application)?;
        let aftergroup = leave_group_payloads(
            stores,
            &mut self.command,
            diagnostic_effects,
            GroupKind::Output,
        )
        .map_err(|_| {
            TypedOperationError::Application(ExecError::MissingToken {
                context: "output routine group",
            })
        })?;
        self.schedule_aftergroup_tokens(stores, diagnostic_effects, aftergroup)
            .map_err(TypedOperationError::Application)?;
        self.boxes.output_routine_active = false;
        crate::page_output::resume_page_builder_after_output(
            stores,
            diagnostic_effects,
            output_level.list_mutation().take_nodes(),
            crate::diagnostics::ExecutionDiagnosticContext::source_free(context),
        )
        .map_err(TypedOperationError::Application)?;
        Ok(StepOutcome::done())
    }
}
