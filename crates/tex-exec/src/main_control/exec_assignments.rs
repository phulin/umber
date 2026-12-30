//! Direct scan-and-apply execution for all TeX/e-TeX/pdfTeX assignment commands.

use super::*;

impl MainControl {
    /// Returns whether `meaning` belongs to the direct assignment family.
    pub(super) fn is_assignment_command(meaning: ResolvedMeaning) -> bool {
        matches!(
            meaning,
            ResolvedMeaning::Static(
                Meaning::CountRegister(_)
                    | Meaning::DimenRegister(_)
                    | Meaning::SkipRegister(_)
                    | Meaning::MuskipRegister(_)
                    | Meaning::ToksRegister(_)
                    | Meaning::IntParam(_)
                    | Meaning::DimenParam(_)
                    | Meaning::TokParam(_)
                    | Meaning::GlueParam(_)
                    | Meaning::MuGlueParam(_)
                    | Meaning::PageDimension(_)
                    | Meaning::PageInteger(_)
                    | Meaning::Font(_)
                    | Meaning::UnexpandablePrimitive(
                        UnexpandablePrimitive::Count
                            | UnexpandablePrimitive::Dimen
                            | UnexpandablePrimitive::Wd
                            | UnexpandablePrimitive::Ht
                            | UnexpandablePrimitive::Dp
                            | UnexpandablePrimitive::Skip
                            | UnexpandablePrimitive::Muskip
                            | UnexpandablePrimitive::Toks
                            | UnexpandablePrimitive::PrevDepth
                            | UnexpandablePrimitive::SpaceFactor
                            | UnexpandablePrimitive::PrevGraf
                            | UnexpandablePrimitive::BatchMode
                            | UnexpandablePrimitive::NonstopMode
                            | UnexpandablePrimitive::ScrollMode
                            | UnexpandablePrimitive::ErrorStopMode
                            | UnexpandablePrimitive::InteractionMode
                            | UnexpandablePrimitive::ParShape
                            | UnexpandablePrimitive::InterLinePenalties
                            | UnexpandablePrimitive::ClubPenalties
                            | UnexpandablePrimitive::WidowPenalties
                            | UnexpandablePrimitive::DisplayWidowPenalties
                            | UnexpandablePrimitive::CatCode
                            | UnexpandablePrimitive::LcCode
                            | UnexpandablePrimitive::UcCode
                            | UnexpandablePrimitive::SfCode
                            | UnexpandablePrimitive::MathCode
                            | UnexpandablePrimitive::DelCode
                            | UnexpandablePrimitive::Font
                            | UnexpandablePrimitive::PdfCopyFont
                            | UnexpandablePrimitive::LetterspaceFont
                            | UnexpandablePrimitive::FontDimen
                            | UnexpandablePrimitive::HyphenChar
                            | UnexpandablePrimitive::SkewChar
                            | UnexpandablePrimitive::TextFont
                            | UnexpandablePrimitive::ScriptFont
                            | UnexpandablePrimitive::ScriptScriptFont
                            | UnexpandablePrimitive::OpenIn
                            | UnexpandablePrimitive::CloseIn
                            | UnexpandablePrimitive::Read
                            | UnexpandablePrimitive::ReadLine
                            | UnexpandablePrimitive::Advance
                            | UnexpandablePrimitive::Multiply
                            | UnexpandablePrimitive::Divide
                            | UnexpandablePrimitive::Def
                            | UnexpandablePrimitive::Edef
                            | UnexpandablePrimitive::Gdef
                            | UnexpandablePrimitive::Xdef
                            | UnexpandablePrimitive::CharDef
                            | UnexpandablePrimitive::MathCharDef
                            | UnexpandablePrimitive::CountDef
                            | UnexpandablePrimitive::DimenDef
                            | UnexpandablePrimitive::SkipDef
                            | UnexpandablePrimitive::MuskipDef
                            | UnexpandablePrimitive::ToksDef
                            | UnexpandablePrimitive::Uppercase
                            | UnexpandablePrimitive::Lowercase
                            | UnexpandablePrimitive::Let
                            | UnexpandablePrimitive::FutureLet
                            | UnexpandablePrimitive::AfterGroup
                            | UnexpandablePrimitive::AfterAssignment
                            | UnexpandablePrimitive::Hyphenation
                            | UnexpandablePrimitive::Patterns
                            | UnexpandablePrimitive::SetBox
                    )
            )
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn execute_assignment_command(
        &mut self,
        command: tex_command::CurrentCommand,
        env: &mut StepEnv<'_, '_>,
        origin: OriginId,
        global: bool,
        flags: MeaningFlags,
        mode: Mode,
        set_box_allowed: bool,
    ) -> Result<StepOutcome, TypedOperationError> {
        let ResolvedMeaning::Static(meaning) = command.meaning() else {
            unreachable!("caller verified assignment meaning")
        };

        match meaning {
            Meaning::UnexpandablePrimitive(UnexpandablePrimitive::Count)
            | Meaning::CountRegister(_) => {
                let preset = match meaning {
                    Meaning::CountRegister(index) => Some(index),
                    _ => None,
                };
                let (index, value) = self.scan_cmd(env, Some(&command), origin, |p| {
                    let index = match preset {
                        Some(index) => index,
                        None => p.scan_profile_register_index()?,
                    };
                    let _ = p.scan_optional_equals()?;
                    Ok((index, p.scan_integer()?.value))
                })?;
                let receipt = AssignmentCommitter::new(env.stores, env.diagnostic_effects)
                    .count(index, value, global);
                self.retain_assignment_receipt(receipt);
                Ok(StepOutcome::assignment())
            }
            Meaning::UnexpandablePrimitive(UnexpandablePrimitive::Dimen)
            | Meaning::DimenRegister(_) => {
                let preset = match meaning {
                    Meaning::DimenRegister(index) => Some(index),
                    _ => None,
                };
                let (index, value) = self.scan_cmd(env, Some(&command), origin, |p| {
                    let index = match preset {
                        Some(index) => index,
                        None => p.scan_profile_register_index()?,
                    };
                    let _ = p.scan_optional_equals()?;
                    Ok((index, p.scan_dimension()?.value))
                })?;
                let receipt = AssignmentCommitter::new(env.stores, env.diagnostic_effects)
                    .dimension(index, value, global);
                self.retain_assignment_receipt(receipt);
                Ok(StepOutcome::assignment())
            }
            Meaning::UnexpandablePrimitive(
                primitive @ (UnexpandablePrimitive::Wd
                | UnexpandablePrimitive::Ht
                | UnexpandablePrimitive::Dp),
            ) => {
                let dimension = match primitive {
                    UnexpandablePrimitive::Wd => tex_state::BoxDimension::Width,
                    UnexpandablePrimitive::Ht => tex_state::BoxDimension::Height,
                    UnexpandablePrimitive::Dp => tex_state::BoxDimension::Depth,
                    _ => unreachable!(),
                };
                let (index, value) = self.scan_cmd(env, Some(&command), origin, |p| {
                    let index = p.scan_profile_register_index()?;
                    let _ = p.scan_optional_equals()?;
                    Ok((index, p.scan_dimension()?.value))
                })?;
                AssignmentCommitter::new(env.stores, env.diagnostic_effects).unscoped(
                    None,
                    |stores| assign_box_dimension(stores, index, dimension, value),
                );
                Ok(StepOutcome::assignment())
            }
            Meaning::UnexpandablePrimitive(
                UnexpandablePrimitive::Skip | UnexpandablePrimitive::Muskip,
            )
            | Meaning::SkipRegister(_)
            | Meaning::MuskipRegister(_) => {
                let (preset, mu) = match meaning {
                    Meaning::UnexpandablePrimitive(UnexpandablePrimitive::Skip) => (None, false),
                    Meaning::UnexpandablePrimitive(UnexpandablePrimitive::Muskip) => (None, true),
                    Meaning::SkipRegister(index) => (Some(index), false),
                    Meaning::MuskipRegister(index) => (Some(index), true),
                    _ => unreachable!(),
                };
                let (index, value, source_identity, source_register) =
                    self.scan_cmd(env, Some(&command), origin, |p| {
                        let index = match preset {
                            Some(index) => index,
                            None => p.scan_profile_register_index()?,
                        };
                        let _ = p.scan_optional_equals()?;
                        let value = p.scan_glue(mu)?.value;
                        Ok((
                            index,
                            value,
                            p.scanned_glue_identity(),
                            p.scanned_glue_register(),
                        ))
                    })?;
                self.assign_glue_register(
                    mu,
                    index,
                    value,
                    source_identity,
                    source_register,
                    global,
                    env.stores,
                    env.diagnostic_effects,
                );
                Ok(StepOutcome::assignment())
            }
            Meaning::UnexpandablePrimitive(UnexpandablePrimitive::Toks) => {
                let owner = command.control_sequence().ok_or(TypedOperationError::Scan(
                    ExecError::MissingToken {
                        context: "token-list assignment owner",
                    },
                ))?;
                let assignment = self.scan_cmd(env, Some(&command), origin, |p| {
                    p.scan_token_register_assignment(owner)
                })?;
                self.apply_toks_assignment(
                    assignment.index,
                    assignment.tokens.as_deref(),
                    assignment.source,
                    global,
                    env,
                )?;
                Ok(StepOutcome::assignment())
            }
            Meaning::ToksRegister(index) => {
                let owner = command.control_sequence().ok_or(TypedOperationError::Scan(
                    ExecError::MissingToken {
                        context: "token-list assignment owner",
                    },
                ))?;
                let (tokens, source) = self.scan_cmd(env, Some(&command), origin, |p| {
                    p.scan_token_register_value(owner)
                })?;
                self.apply_toks_assignment(index, tokens.as_deref(), source, global, env)?;
                Ok(StepOutcome::assignment())
            }
            Meaning::IntParam(index) => {
                let value = self.scan_cmd(env, Some(&command), origin, |p| {
                    let _ = p.scan_optional_equals()?;
                    Ok(p.scan_integer()?.value)
                })?;
                let key = parameter_mutation_key_for_dialect(
                    self.command.profile().dialect(),
                    ParameterClass::Integer,
                    index,
                );
                let receipt = AssignmentCommitter::new(env.stores, env.diagnostic_effects)
                    .int_parameter(index, value, key, global);
                self.retain_assignment_receipt(receipt);
                Ok(StepOutcome::assignment())
            }
            Meaning::DimenParam(index) => {
                let value = self.scan_cmd(env, Some(&command), origin, |p| {
                    let _ = p.scan_optional_equals()?;
                    Ok(p.scan_dimension()?.value)
                })?;
                let key = parameter_mutation_key_for_dialect(
                    self.command.profile().dialect(),
                    ParameterClass::Dimension,
                    index,
                );
                let receipt = AssignmentCommitter::new(env.stores, env.diagnostic_effects)
                    .dimension_parameter(index, value, key, global);
                self.retain_assignment_receipt(receipt);
                Ok(StepOutcome::assignment())
            }
            Meaning::TokParam(index) => {
                let owner = command.control_sequence().ok_or(TypedOperationError::Scan(
                    ExecError::MissingToken {
                        context: "token-list assignment owner",
                    },
                ))?;
                let scanned = self.scan_cmd(env, Some(&command), origin, |p| {
                    p.scan_token_parameter_assignment(TokParam::new(index), owner)
                })?;
                let durable = match (scanned.source, scanned.tokens.as_deref()) {
                    (Some(source), _) => Some(source),
                    (None, Some(words)) => Some(env.stores.allocate_token_list(words).map_err(
                        |_| {
                            TypedOperationError::Application(ExecError::MissingToken {
                                context: "token parameter allocation",
                            })
                        },
                    )?),
                    (None, None) => None,
                };
                let observed = ObservationValue::Tokens(
                    durable
                        .as_ref()
                        .map(|tokens| {
                            env.stores
                                .token_list(tokens.clone())
                                .iter()
                                .map(|word| observed_macro_token(word.semantic_token(), env.stores))
                                .collect()
                        })
                        .unwrap_or_default(),
                );
                let key = parameter_mutation_key_for_dialect(
                    self.command.profile().dialect(),
                    ParameterClass::Token,
                    index,
                );
                let receipt = AssignmentCommitter::new(env.stores, env.diagnostic_effects)
                    .token_parameter(index, durable, observed, key, global);
                self.retain_assignment_receipt(receipt);
                Ok(StepOutcome::assignment())
            }
            Meaning::GlueParam(index) | Meaning::MuGlueParam(index) => {
                let mu = matches!(meaning, Meaning::MuGlueParam(_));
                let assignment = self.scan_cmd(env, Some(&command), origin, |p| {
                    p.scan_glue_parameter_assignment(index, mu)
                })?;
                let key = parameter_mutation_key_for_dialect(
                    self.command.profile().dialect(),
                    ParameterClass::Glue,
                    assignment.index,
                );
                let receipt = AssignmentCommitter::new(env.stores, env.diagnostic_effects)
                    .glue_parameter(assignment.index, assignment.value, key, global);
                self.retain_assignment_receipt(receipt);
                Ok(StepOutcome::assignment())
            }
            Meaning::PageDimension(dimension) => {
                let value = self.scan_cmd(env, Some(&command), origin, |p| {
                    let _ = p.scan_optional_equals()?;
                    Ok(p.scan_dimension()?.value)
                })?;
                AssignmentCommitter::new(env.stores, env.diagnostic_effects).unscoped(
                    None,
                    |stores| stores.set_page_dimension(dimension, value),
                );
                Ok(StepOutcome::assignment())
            }
            Meaning::PageInteger(integer) => {
                let value = self.scan_cmd(env, Some(&command), origin, |p| {
                    let _ = p.scan_optional_equals()?;
                    Ok(p.scan_integer()?.value)
                })?;
                AssignmentCommitter::new(env.stores, env.diagnostic_effects).unscoped(
                    None,
                    |stores| stores.set_page_integer(integer, value),
                );
                Ok(StepOutcome::assignment())
            }
            Meaning::UnexpandablePrimitive(UnexpandablePrimitive::PrevDepth) => {
                if matches!(mode, Mode::Vertical | Mode::InternalVertical) {
                    let value = self.scan_cmd(env, Some(&command), origin, |p| {
                        let _ = p.scan_optional_equals()?;
                        Ok(p.scan_dimension()?.value)
                    })?;
                    AssignmentCommitter::new(env.stores, env.diagnostic_effects).unscoped(
                        None,
                        |_| self.modes.current_list_mutation().set_prev_depth(value),
                    );
                    Ok(StepOutcome::assignment())
                } else {
                    env.stores
                        .world_mut()
                        .publish_diagnostic_effects_preserving(env.diagnostic_effects);
                    let context = self.command.output_open_context(env.stores);
                    crate::diagnostics::report_illegal_case_with_context(
                        env.stores,
                        env.diagnostic_effects,
                        command.spelling().semantic_token(),
                        self.modes.current_mode(),
                        Some(context),
                    )
                    .map_err(TypedOperationError::Application)?;
                    Ok(StepOutcome::done())
                }
            }
            Meaning::UnexpandablePrimitive(UnexpandablePrimitive::SpaceFactor) => {
                if matches!(mode, Mode::Horizontal | Mode::RestrictedHorizontal) {
                    let value = self.scan_cmd(env, Some(&command), origin, |p| {
                        let _ = p.scan_optional_equals()?;
                        Ok(p.scan_integer()?.value)
                    })?;
                    if (1..=32767).contains(&value) {
                        AssignmentCommitter::new(env.stores, env.diagnostic_effects).unscoped(
                            None,
                            |_| self.modes.current_list_mutation().set_space_factor(value),
                        );
                    } else {
                        env.stores
                            .world_mut()
                            .publish_diagnostic_effects_preserving(env.diagnostic_effects);
                        let context = self.command.output_open_context(env.stores);
                        let mut report = env.stores.print_err("Bad space factor");
                        report
                            .help(&["I allow only values in the range 1..32767 here."])
                            .context(context);
                        report
                            .int_error(value)
                            .defer_recovery(env.diagnostic_effects)
                            .map_err(|e| TypedOperationError::Application(e.into()))?;
                    }
                    Ok(StepOutcome::assignment())
                } else {
                    env.stores
                        .world_mut()
                        .publish_diagnostic_effects_preserving(env.diagnostic_effects);
                    let context = self.command.output_open_context(env.stores);
                    crate::diagnostics::report_illegal_case_with_context(
                        env.stores,
                        env.diagnostic_effects,
                        command.spelling().semantic_token(),
                        self.modes.current_mode(),
                        Some(context),
                    )
                    .map_err(TypedOperationError::Application)?;
                    Ok(StepOutcome::done())
                }
            }
            Meaning::UnexpandablePrimitive(UnexpandablePrimitive::PrevGraf) => {
                let value = self.scan_cmd(env, Some(&command), origin, |p| {
                    let _ = p.scan_optional_equals()?;
                    Ok(p.scan_integer()?.value)
                })?;
                if value < 0 {
                    env.stores
                        .world_mut()
                        .publish_diagnostic_effects_preserving(env.diagnostic_effects);
                    let context = self.command.output_open_context(env.stores);
                    let mut report = env.stores.print_err("Bad ");
                    report
                        .print_esc("prevgraf")
                        .help(&["I allow only nonnegative values here."])
                        .context(context);
                    report
                        .int_error(value)
                        .defer_recovery(env.diagnostic_effects)
                        .map_err(|e| TypedOperationError::Application(e.into()))?;
                } else {
                    AssignmentCommitter::new(env.stores, env.diagnostic_effects).unscoped(
                        None,
                        |_| self.modes.set_enclosing_vertical_prev_graf(value),
                    );
                }
                Ok(StepOutcome::assignment())
            }
            Meaning::UnexpandablePrimitive(
                primitive @ (UnexpandablePrimitive::BatchMode
                | UnexpandablePrimitive::NonstopMode
                | UnexpandablePrimitive::ScrollMode
                | UnexpandablePrimitive::ErrorStopMode),
            ) => {
                env.stores
                    .world_mut()
                    .publish_diagnostic_effects_preserving(env.diagnostic_effects);
                let interaction = match primitive {
                    UnexpandablePrimitive::BatchMode => tex_state::InteractionMode::Batch,
                    UnexpandablePrimitive::NonstopMode => tex_state::InteractionMode::Nonstop,
                    UnexpandablePrimitive::ScrollMode => tex_state::InteractionMode::Scroll,
                    UnexpandablePrimitive::ErrorStopMode => tex_state::InteractionMode::ErrorStop,
                    _ => unreachable!(),
                };
                AssignmentCommitter::new(env.stores, env.diagnostic_effects).unscoped(
                    None,
                    |stores| {
                        stores.printer().print_ln();
                        stores.set_interaction_mode(interaction);
                    },
                );
                Ok(StepOutcome::assignment())
            }
            Meaning::UnexpandablePrimitive(UnexpandablePrimitive::InteractionMode) => {
                let (value, context_coord) = self.scan_cmd(env, Some(&command), origin, |p| {
                    let _ = p.scan_optional_equals()?;
                    let value = p.scan_integer()?.value;
                    Ok((value, p.diagnostic_context_coordinate()))
                })?;
                env.stores
                    .world_mut()
                    .publish_diagnostic_effects_preserving(env.diagnostic_effects);
                let interaction = match value {
                    0 => tex_state::InteractionMode::Batch,
                    1 => tex_state::InteractionMode::Nonstop,
                    2 => tex_state::InteractionMode::Scroll,
                    3 => tex_state::InteractionMode::ErrorStop,
                    value => {
                        let context =
                            render_diagnostic_context(&self.command, env.stores, context_coord)
                                .map_err(TypedOperationError::Application)?;
                        crate::diagnostics::report_bad_interaction_mode_with_context(
                            env.stores,
                            env.diagnostic_effects,
                            value,
                            context,
                        )
                        .map_err(TypedOperationError::Application)?;
                        return Ok(StepOutcome::done());
                    }
                };
                AssignmentCommitter::new(env.stores, env.diagnostic_effects).unscoped(
                    None,
                    |stores| {
                        stores.printer().print_ln();
                        stores.set_interaction_mode(interaction);
                    },
                );
                Ok(StepOutcome::done())
            }
            Meaning::UnexpandablePrimitive(UnexpandablePrimitive::ParShape) => {
                let lines = self.scan_exec(env, Some(&command), origin, |p| {
                    let _ = p.scan_optional_equals().map_err(command_error)?;
                    let count = p.scan_integer().map_err(command_error)?.value.max(0) as usize;
                    let mut lines = Vec::new();
                    lines
                        .try_reserve_exact(count)
                        .map_err(|_| ExecError::ArithmeticOverflow)?;
                    for _ in 0..count {
                        let indent = p.scan_dimension().map_err(command_error)?.value;
                        let width = p.scan_dimension().map_err(command_error)?.value;
                        lines.push(ParagraphShapeLine { indent, width });
                    }
                    Ok(lines)
                })?;
                AssignmentCommitter::new(env.stores, env.diagnostic_effects).unscoped(
                    None,
                    |stores| {
                        stores
                            .assign_paragraph_shape(&lines, assignment_scope(global))
                            .expect("paragraph shape fits admitted durable storage")
                    },
                );
                Ok(StepOutcome::assignment())
            }
            Meaning::UnexpandablePrimitive(
                primitive @ (UnexpandablePrimitive::InterLinePenalties
                | UnexpandablePrimitive::ClubPenalties
                | UnexpandablePrimitive::WidowPenalties
                | UnexpandablePrimitive::DisplayWidowPenalties),
            ) => {
                let kind = match primitive {
                    UnexpandablePrimitive::InterLinePenalties => PenaltyArrayKind::InterLine,
                    UnexpandablePrimitive::ClubPenalties => PenaltyArrayKind::Club,
                    UnexpandablePrimitive::WidowPenalties => PenaltyArrayKind::Widow,
                    UnexpandablePrimitive::DisplayWidowPenalties => PenaltyArrayKind::DisplayWidow,
                    _ => unreachable!(),
                };
                let values = self.scan_exec(env, Some(&command), origin, |p| {
                    let _ = p.scan_optional_equals().map_err(command_error)?;
                    let count = p.scan_integer().map_err(command_error)?.value.max(0) as usize;
                    let mut values = Vec::new();
                    values
                        .try_reserve_exact(count)
                        .map_err(|_| ExecError::ArithmeticOverflow)?;
                    for _ in 0..count {
                        values.push(p.scan_integer().map_err(command_error)?.value);
                    }
                    Ok(values)
                })?;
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
                    global,
                };
                let receipt = AssignmentCommitter::new(env.stores, env.diagnostic_effects)
                    .unscoped_with_effects(Some(record), |stores, diagnostic_effects| {
                        let old = stores.penalty_array(kind);
                        stores
                            .assign_penalty_array(kind, &values, assignment_scope(global))
                            .expect("penalty array fits admitted durable storage");
                        assignment_tracing::trace_penalty_array(
                            stores,
                            diagnostic_effects,
                            kind,
                            global,
                            &old,
                            &values,
                        );
                    });
                self.retain_assignment_receipt(receipt);
                Ok(StepOutcome::assignment())
            }
            Meaning::UnexpandablePrimitive(
                primitive @ (UnexpandablePrimitive::CatCode
                | UnexpandablePrimitive::LcCode
                | UnexpandablePrimitive::UcCode
                | UnexpandablePrimitive::SfCode
                | UnexpandablePrimitive::MathCode
                | UnexpandablePrimitive::DelCode),
            ) => self.execute_code_table_assignment(command, primitive, global, origin, env),
            Meaning::Font(font) => {
                AssignmentCommitter::new(env.stores, env.diagnostic_effects).unscoped(
                    None,
                    |stores| {
                        stores
                            .assign_current_font(font, assignment_scope(global))
                            .expect("current font belongs to admitted state")
                    },
                );
                Ok(StepOutcome::assignment())
            }
            Meaning::UnexpandablePrimitive(UnexpandablePrimitive::Font) => {
                let request = self.scan_cmd(env, Some(&command), origin, |p| {
                    p.scan_font_definition(global)
                })?;
                self.execute_font_definition(&request, global, env)?;
                Ok(StepOutcome::assignment())
            }
            Meaning::UnexpandablePrimitive(
                primitive @ (UnexpandablePrimitive::PdfCopyFont
                | UnexpandablePrimitive::LetterspaceFont),
            ) => {
                let kind = match primitive {
                    UnexpandablePrimitive::PdfCopyFont => GeneratedFontKind::Copy,
                    UnexpandablePrimitive::LetterspaceFont => GeneratedFontKind::Letterspace,
                    _ => unreachable!(),
                };
                let definition = self.scan_cmd(env, Some(&command), origin, |p| {
                    p.scan_generated_font_definition(kind, global)
                })?;
                if definition.kind == GeneratedFontKind::Copy
                    && matches!(
                        env.stores.font_construction(definition.source),
                        tex_fonts::FontConstruction::Letterspaced { .. }
                            | tex_fonts::FontConstruction::Expanded { .. }
                    )
                {
                    let reason = match env.stores.font_construction(definition.source) {
                        tex_fonts::FontConstruction::Expanded { .. } => {
                            "cannot copy an expanded font"
                        }
                        _ => "cannot copy a letterspaced font",
                    };
                    return Err(TypedOperationError::Application(ExecError::CannotCopyFont(
                        reason,
                    )));
                }
                let id = match definition.kind {
                    GeneratedFontKind::Copy => env
                        .stores
                        .try_copy_font_with_identifier(definition.source, definition.target)
                        .map_err(|e| TypedOperationError::Application(e.into()))?,
                    GeneratedFontKind::Letterspace => {
                        let zero_em = env.stores.font_parameter(definition.source, 6).raw() == 0;
                        let id = env
                            .stores
                            .try_letterspace_font_with_identifier(
                                definition.source,
                                definition.target,
                                definition.amount,
                                definition.no_ligatures,
                            )
                            .map_err(|e| TypedOperationError::Application(e.into()))?;
                        if zero_em {
                            env.stores.printer().print_rendered(
                                "\npdfTeX warning (\\letterspacefont): font has zero em size (\\fontdimen6)\n",
                            );
                        }
                        id
                    }
                };
                let record = font_definition_mutation(env.stores, definition.target, global, true);
                let receipt = AssignmentCommitter::new(env.stores, env.diagnostic_effects)
                    .unscoped(record, |stores| {
                        stores
                            .assign_resolved_meaning(
                                definition.target,
                                ResolvedMeaning::Static(Meaning::Font(id)),
                                assignment_scope(global),
                            )
                            .expect("generated-font selector belongs to admitted state")
                    });
                self.retain_assignment_receipt(receipt);
                Ok(StepOutcome::assignment())
            }
            Meaning::UnexpandablePrimitive(UnexpandablePrimitive::FontDimen) => {
                let (font, number, value, recovery_context) =
                    self.scan_cmd(env, Some(&command), origin, |p| {
                        let number = p.scan_integer()?.value;
                        let font = p.scan_font_selector()?;
                        let recovery_context =
                            (!p.font_dimen_writable(font, number)).then(|| p.error_context());
                        let _ = p.scan_optional_equals()?;
                        let value = p.scan_dimension()?.value;
                        Ok((font, number, value, recovery_context))
                    })?;
                match recovery_context {
                    Some(context) => report_font_parameter_recovery(
                        env.stores,
                        env.diagnostic_effects,
                        font,
                        context,
                        None,
                    )
                    .map_err(TypedOperationError::Application)?,
                    None => {
                        let number = u32::try_from(number)
                            .expect("a writable parameter number is a positive u32");
                        if let Err(capacity) =
                            AssignmentCommitter::new(env.stores, env.diagnostic_effects)
                                .try_unscoped(None, |stores| {
                                    stores.set_font_dimen(font, number, value)
                                })
                        {
                            return Err(TypedOperationError::Application(ExecError::Fatal(
                                FatalError::overflow(
                                    "font memory",
                                    i32::try_from(capacity).expect("font capacity fits i32"),
                                ),
                            )));
                        }
                    }
                }
                Ok(StepOutcome::assignment())
            }
            Meaning::UnexpandablePrimitive(
                primitive @ (UnexpandablePrimitive::HyphenChar | UnexpandablePrimitive::SkewChar),
            ) => {
                let (font, value) = self.scan_cmd(env, Some(&command), origin, |p| {
                    let font = p.scan_font_selector()?;
                    let _ = p.scan_optional_equals()?;
                    Ok((font, p.scan_integer()?.value))
                })?;
                let skew = primitive == UnexpandablePrimitive::SkewChar;
                AssignmentCommitter::new(env.stores, env.diagnostic_effects).unscoped(
                    None,
                    |stores| {
                        if skew {
                            stores.set_font_skew_char(font, value)
                        } else {
                            stores.set_font_hyphen_char(font, value)
                        }
                    },
                );
                Ok(StepOutcome::assignment())
            }
            Meaning::UnexpandablePrimitive(
                primitive @ (UnexpandablePrimitive::TextFont
                | UnexpandablePrimitive::ScriptFont
                | UnexpandablePrimitive::ScriptScriptFont),
            ) => {
                let size = tex_command::MathFamilySize::of_primitive(primitive)
                    .expect("outer match restricts primitive to def_family");
                let (family, font) = self.scan_cmd(env, Some(&command), origin, |p| {
                    let family = p.scan_math_family(size)?;
                    let _ = p.scan_optional_equals()?;
                    Ok((family, p.scan_font_selector()?))
                })?;
                AssignmentCommitter::new(env.stores, env.diagnostic_effects)
                    .try_unscoped(None, |stores| {
                        assign_math_family_font(
                            stores,
                            MathFontSize::from(family.size),
                            family.family,
                            font,
                            global,
                        )
                    })
                    .map_err(TypedOperationError::Application)?;
                Ok(StepOutcome::assignment())
            }
            Meaning::UnexpandablePrimitive(
                primitive @ (UnexpandablePrimitive::OpenIn
                | UnexpandablePrimitive::CloseIn
                | UnexpandablePrimitive::Read
                | UnexpandablePrimitive::ReadLine),
            ) => self.execute_input_stream_command(command, primitive, global, origin, env),
            Meaning::UnexpandablePrimitive(
                primitive @ (UnexpandablePrimitive::Advance
                | UnexpandablePrimitive::Multiply
                | UnexpandablePrimitive::Divide),
            ) => self.execute_arithmetic_assignment(command, primitive, global, origin, env),
            Meaning::UnexpandablePrimitive(
                primitive @ (UnexpandablePrimitive::Def
                | UnexpandablePrimitive::Edef
                | UnexpandablePrimitive::Gdef
                | UnexpandablePrimitive::Xdef),
            ) => {
                let expand = matches!(
                    primitive,
                    UnexpandablePrimitive::Edef | UnexpandablePrimitive::Xdef
                );
                let scanned = self.scan_cmd(env, Some(&command), origin, |p| {
                    p.scan_macro_definition(expand, global)
                })?;
                crate::box_runtime::flush_pending_hchars_with_fuel(
                    &mut self.modes,
                    env.stores,
                    env.diagnostic_effects,
                    self.fuel.fuel_mut(),
                )
                .map_err(TypedOperationError::Application)?;
                let observed_definition = self.observes_mutations().then_some(scanned.definition);
                assignment_tracing::trace_meaning_write(
                    env.stores,
                    env.diagnostic_effects,
                    Token::Cs(scanned.target),
                    true,
                    global,
                    |stores| {
                        stores
                            .assign_resolved_meaning(
                                scanned.target,
                                ResolvedMeaning::Macro {
                                    flags,
                                    definition: scanned.definition,
                                },
                                assignment_scope(global),
                            )
                            .expect("macro target belongs to the admitted generation");
                    },
                );
                if let Some(definition) = observed_definition {
                    let stored = env.stores.definition(definition);
                    if flags.contains(MeaningFlags::PROTECTED) {
                        self.retain_hot_observation(CommandObservation::TokenList(
                            TokenListRecord {
                                transition: "complete",
                                purpose: "protected_macro",
                                tokens: observed_macro_body(
                                    stored.parameter_text(),
                                    stored.replacement_text(),
                                    env.stores,
                                ),
                            },
                        ));
                    }
                    let record = MutationRecord {
                        target: MutationTarget::Meaning,
                        key: ObservationValue::Name(env.stores.resolve(scanned.target).to_owned()),
                        value: ObservationValue::Tokens(observed_stored_macro_body(
                            flags,
                            stored.parameter_text(),
                            stored.replacement_text(),
                            env.stores,
                        )),
                        global,
                    };
                    self.retain_assignment_receipt(
                        crate::assignments::committer::MutationReceipt::observed(record),
                    );
                }
                Ok(StepOutcome::assignment())
            }
            Meaning::UnexpandablePrimitive(
                primitive @ (UnexpandablePrimitive::CharDef | UnexpandablePrimitive::MathCharDef),
            ) => {
                let class = match primitive {
                    UnexpandablePrimitive::CharDef => RestrictedIntegerClass::CharacterCode,
                    UnexpandablePrimitive::MathCharDef => RestrictedIntegerClass::FifteenBit,
                    _ => unreachable!(),
                };
                let definition = self.scan_cmd(env, Some(&command), origin, |p| {
                    p.scan_character_definition(class, global)
                })?;
                let meaning = match primitive {
                    UnexpandablePrimitive::CharDef => Meaning::CharGiven(
                        char::from_u32(definition.value as u32)
                            .expect("§434 recovers a character code to a character"),
                    ),
                    UnexpandablePrimitive::MathCharDef => {
                        Meaning::MathCharGiven(definition.value as u16)
                    }
                    _ => unreachable!(),
                };
                assignment_tracing::trace_completed_provisional_meaning_write(
                    env.stores,
                    env.diagnostic_effects,
                    Token::Cs(definition.target),
                    definition.provisional_old,
                    Meaning::Relax,
                    global,
                );
                let observed = match primitive {
                    UnexpandablePrimitive::CharDef => {
                        ObservationValue::Character(definition.value as u32)
                    }
                    UnexpandablePrimitive::MathCharDef => {
                        ObservationValue::Integer(i64::from(definition.value))
                    }
                    _ => unreachable!(),
                };
                let receipt = AssignmentCommitter::new(env.stores, env.diagnostic_effects).meaning(
                    definition.target,
                    Token::Cs(definition.target),
                    meaning,
                    observed,
                    global,
                    |stores| {
                        stores
                            .assign_resolved_meaning(
                                definition.target,
                                ResolvedMeaning::Static(meaning),
                                assignment_scope(global),
                            )
                            .expect("character-definition target belongs to admitted state")
                    },
                );
                self.retain_assignment_receipt(receipt);
                Ok(StepOutcome::assignment())
            }
            Meaning::UnexpandablePrimitive(
                primitive @ (UnexpandablePrimitive::CountDef
                | UnexpandablePrimitive::DimenDef
                | UnexpandablePrimitive::SkipDef
                | UnexpandablePrimitive::MuskipDef
                | UnexpandablePrimitive::ToksDef),
            ) => {
                let definition = self.scan_cmd(env, Some(&command), origin, |p| {
                    p.scan_register_definition(global)
                })?;
                let meaning = match primitive {
                    UnexpandablePrimitive::CountDef => Meaning::CountRegister(definition.index),
                    UnexpandablePrimitive::DimenDef => Meaning::DimenRegister(definition.index),
                    UnexpandablePrimitive::SkipDef => Meaning::SkipRegister(definition.index),
                    UnexpandablePrimitive::MuskipDef => Meaning::MuskipRegister(definition.index),
                    UnexpandablePrimitive::ToksDef => Meaning::ToksRegister(definition.index),
                    _ => unreachable!(),
                };
                assignment_tracing::trace_completed_provisional_meaning_write(
                    env.stores,
                    env.diagnostic_effects,
                    Token::Cs(definition.target),
                    definition.provisional_old,
                    Meaning::Relax,
                    global,
                );
                let observed_name = if self.command.profile().capabilities().supports_etex()
                    && definition.index > 255
                {
                    if primitive == UnexpandablePrimitive::ToksDef {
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
                        _ => unreachable!(),
                    }
                };
                let receipt = AssignmentCommitter::new(env.stores, env.diagnostic_effects).meaning(
                    definition.target,
                    Token::Cs(definition.target),
                    meaning,
                    ObservationValue::Name(observed_name.into()),
                    global,
                    |stores| {
                        stores
                            .assign_resolved_meaning(
                                definition.target,
                                ResolvedMeaning::Static(meaning),
                                assignment_scope(global),
                            )
                            .expect("register-definition target belongs to admitted state")
                    },
                );
                self.retain_assignment_receipt(receipt);
                Ok(StepOutcome::assignment())
            }
            Meaning::UnexpandablePrimitive(
                primitive @ (UnexpandablePrimitive::Uppercase | UnexpandablePrimitive::Lowercase),
            ) => {
                self.scan_cmd(env, Some(&command), origin, |p| {
                    p.shift_case(primitive == UnexpandablePrimitive::Uppercase)
                })?;
                Ok(StepOutcome::done())
            }
            Meaning::UnexpandablePrimitive(
                primitive @ (UnexpandablePrimitive::Let | UnexpandablePrimitive::FutureLet),
            ) => {
                let (target, mut target_meaning) = self.scan_cmd(env, Some(&command), origin, |p| {
                    p.scan_let_assignment(primitive == UnexpandablePrimitive::FutureLet)
                })?;
                crate::box_runtime::flush_pending_hchars_with_fuel(
                    &mut self.modes,
                    env.stores,
                    env.diagnostic_effects,
                    self.fuel.fuel_mut(),
                )
                .map_err(TypedOperationError::Application)?;
                if global
                    && let ResolvedMeaning::Macro { definition, .. } = &mut target_meaning
                {
                    *definition = env
                        .stores
                        .promote_definition_global(*definition)
                        .map_err(|_| {
                            TypedOperationError::Application(ExecError::Command(
                                CommandError::Fatal(FatalError::overflow(
                                    "definition arena",
                                    i32::MAX,
                                )),
                            ))
                        })?;
                }
                let redundant =
                    if !global && env.stores.int_param(IntParam::ETEX_EXTENDED_MODE) > 0 {
                        let current = env.stores.meaning(target);
                        crate::assignments::committer::redundant_local_assignment(
                            true,
                            &current,
                            &target_meaning,
                            false,
                        )
                    } else {
                        false
                    };
                let committed = !redundant;
                assignment_tracing::trace_meaning_write(
                    env.stores,
                    env.diagnostic_effects,
                    Token::Cs(target),
                    committed,
                    global,
                    |stores| {
                        if committed {
                            stores
                                .assign_resolved_meaning(
                                    target,
                                    target_meaning,
                                    assignment_scope(global),
                                )
                                .expect("let target belongs to the admitted generation");
                        }
                    },
                );
                if committed && self.observes_mutations() {
                    let record = MutationRecord {
                        target: MutationTarget::Meaning,
                        key: ObservationValue::Name(env.stores.resolve(target).to_owned()),
                        value: meaning_mutation_value(target_meaning, env.stores),
                        global,
                    };
                    self.retain_assignment_receipt(
                        crate::assignments::committer::MutationReceipt::observed(record),
                    );
                }
                Ok(StepOutcome::assignment())
            }
            Meaning::UnexpandablePrimitive(UnexpandablePrimitive::AfterGroup) => {
                let token = self.scan_exec(env, Some(&command), origin, |p| {
                    let mut destination = None;
                    p.get_token_into(&mut destination).map_err(command_error)?;
                    let cmd = destination.ok_or(ExecError::MissingToken {
                        context: "\\aftergroup",
                    })?;
                    Ok(cmd.spelling())
                })?;
                match self.command.save_aftergroup(env.stores, token) {
                    Ok(()) | Err(tex_command::CommandGroupError::NoOpenGroup) => {}
                    Err(error) => panic!(
                        "aftergroup is admitted only for the synchronized group stack: {error:?}"
                    ),
                }
                Ok(StepOutcome::done())
            }
            Meaning::UnexpandablePrimitive(UnexpandablePrimitive::AfterAssignment) => {
                let token = self.scan_exec(env, Some(&command), origin, |p| {
                    let mut destination = None;
                    p.get_token_into(&mut destination).map_err(command_error)?;
                    let cmd = destination.ok_or(ExecError::MissingToken {
                        context: "\\afterassignment",
                    })?;
                    Ok(cmd.spelling())
                })?;
                self.command
                    .set_afterassignment(env.stores, token)
                    .expect("afterassignment uses the synchronized command generation");
                Ok(StepOutcome::done())
            }
            Meaning::UnexpandablePrimitive(
                primitive @ (UnexpandablePrimitive::Patterns | UnexpandablePrimitive::Hyphenation),
            ) => {
                let patterns = primitive == UnexpandablePrimitive::Patterns;
                let (words, pattern_specs, rejection_context, trie_built) =
                    self.scan_cmd(env, Some(&command), origin, |p| {
                        let rejection_context = p.error_context();
                        let trie_built = patterns && !p.hyphenation_patterns_open();
                        if trie_built {
                            let _ = p.scan_balanced_text(false)?;
                            return Ok((Vec::new(), Vec::new(), rejection_context, true));
                        }
                        let scanned = p.scan_hyphenation_data(if patterns {
                            HyphenationDataKind::Patterns
                        } else {
                            HyphenationDataKind::Exceptions
                        })?;
                        Ok((scanned.words, scanned.patterns, rejection_context, false))
                    })?;
                if patterns && !self.initex {
                    let mut report = env
                        .stores
                        .print_err("Patterns can be loaded only by INITEX");
                    report.context(rejection_context);
                    report
                        .error()
                        .defer_recovery(env.diagnostic_effects)
                        .map_err(|e| TypedOperationError::Application(e.into()))?;
                    return Ok(StepOutcome::assignment());
                }
                if trie_built {
                    let mut report = env.stores.print_err("Too late for \\patterns");
                    report.help(&["All patterns must be given before typesetting begins."]);
                    report.context(rejection_context);
                    report
                        .error()
                        .defer_recovery(env.diagnostic_effects)
                        .map_err(|e| TypedOperationError::Application(e.into()))?;
                    return Ok(StepOutcome::assignment());
                }
                if patterns {
                    AssignmentCommitter::new(env.stores, env.diagnostic_effects)
                        .try_unscoped(None, |stores| {
                            crate::paragraph_end::apply_scanned_patterns(stores, pattern_specs)
                        })
                        .map_err(TypedOperationError::Application)?;
                } else {
                    AssignmentCommitter::new(env.stores, env.diagnostic_effects).unscoped(
                        None,
                        |stores| {
                            crate::paragraph_end::apply_scanned_hyphenation_exceptions(
                                stores, words,
                            );
                        },
                    );
                }
                Ok(StepOutcome::assignment())
            }
            Meaning::UnexpandablePrimitive(UnexpandablePrimitive::SetBox) => {
                let assignment = self.scan_cmd(env, Some(&command), origin, |p| {
                    p.scan_setbox_assignment(set_box_allowed)
                })?;
                let target = SetBoxTarget {
                    index: assignment.index,
                    global,
                };
                self.apply_setbox_assignment(target, assignment.path, env)
                    .map_err(TypedOperationError::Application)?;
                Ok(StepOutcome::assignment())
            }
            _ => unreachable!("caller verified assignment meaning"),
        }
    }

    fn apply_toks_assignment(
        &mut self,
        index: u16,
        tokens: Option<&[tex_state::token::TokenWord]>,
        source: Option<tex_state::TokenListId>,
        global: bool,
        env: &mut StepEnv<'_, '_>,
    ) -> Result<(), TypedOperationError> {
        let durable = match (source, tokens) {
            (Some(source), _) => Some(source),
            (None, Some(words)) => Some(env.stores.allocate_token_list(words).map_err(|_| {
                TypedOperationError::Application(ExecError::MissingToken {
                    context: "token register allocation",
                })
            })?),
            (None, None) => None,
        };
        let observed = ObservationValue::Tokens(
            durable
                .as_ref()
                .map(|new| {
                    env.stores
                        .token_list(new.clone())
                        .iter()
                        .map(|word| observed_macro_token(word.semantic_token(), env.stores))
                        .collect()
                })
                .unwrap_or_default(),
        );
        let receipt = AssignmentCommitter::new(env.stores, env.diagnostic_effects)
            .toks(index, durable, observed, global);
        self.retain_assignment_receipt(receipt);
        Ok(())
    }

    fn execute_code_table_assignment(
        &mut self,
        command: tex_command::CurrentCommand,
        primitive: UnexpandablePrimitive,
        global: bool,
        origin: OriginId,
        env: &mut StepEnv<'_, '_>,
    ) -> Result<StepOutcome, TypedOperationError> {
        let (character, value) = self.scan_cmd(env, Some(&command), origin, |p| {
            let character = p
                .scan_restricted_integer(RestrictedIntegerClass::CharacterCode)?
                .value;
            let character =
                char::from_u32(character as u32).expect("scan_char_num returns a valid character");
            let _ = p.scan_optional_equals()?;
            Ok((character, p.scan_integer()?.value))
        })?;
        crate::box_runtime::flush_pending_hchars_with_fuel(
            &mut self.modes,
            env.stores,
            env.diagnostic_effects,
            self.fuel.fuel_mut(),
        )
        .map_err(TypedOperationError::Application)?;
        let value = recover_code_table_value(
            primitive,
            value,
            env.stores,
            &self.command,
            env.diagnostic_effects,
        )
        .map_err(TypedOperationError::Application)?;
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
                        return Err(TypedOperationError::Application(ExecError::InvalidCode {
                            context: "\\catcode",
                            value,
                        }));
                    }
                };
                let old = env.stores.catcode(character);
                let committed = AssignmentCommitter::new(env.stores, env.diagnostic_effects)
                    .direct_scoped_word(
                        old,
                        catcode,
                        global,
                        |stores, global| {
                            stores
                                .assign_code(
                                    tex_state::env::CodeTableKind::Catcode,
                                    character,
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
                                character,
                                global,
                                old as i32,
                                catcode as i32,
                            )
                        },
                    );
                if committed && self.observes_mutations() {
                    let record = MutationRecord {
                        target: MutationTarget::Catcode,
                        key: ObservationValue::Character(u32::from(character)),
                        value: ObservationValue::Name(
                            tex_command::canonical_names::catcode_assignment_name(i64::from(value))
                                .expect("validated category code")
                                .into(),
                        ),
                        global,
                    };
                    self.retain_assignment_receipt(
                        crate::assignments::committer::MutationReceipt::observed(record),
                    );
                }
            }
            UnexpandablePrimitive::LcCode => {
                let value = u32::try_from(value).map_err(|_| {
                    TypedOperationError::Application(ExecError::InvalidCode {
                        context: "\\lccode",
                        value,
                    })
                })? as LcCode;
                let old = env.stores.lccode(character);
                let record = code_table_mutation("lccode", character, value as i64, global);
                let receipt = AssignmentCommitter::new(env.stores, env.diagnostic_effects)
                    .scoped_word(
                        old,
                        value,
                        global,
                        record,
                        |stores, global| {
                            stores
                                .assign_code(
                                    tex_state::env::CodeTableKind::Lccode,
                                    character,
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
                                character,
                                global,
                                old as i32,
                                value as i32,
                            )
                        },
                    );
                self.retain_assignment_receipt(receipt);
            }
            UnexpandablePrimitive::UcCode => {
                let value = checked_character_code(value, "\\uccode")
                    .map_err(TypedOperationError::Application)? as UcCode;
                let old = env.stores.uccode(character);
                let record = code_table_mutation("uccode", character, value as i64, global);
                let receipt = AssignmentCommitter::new(env.stores, env.diagnostic_effects)
                    .scoped_word(
                        old,
                        value,
                        global,
                        record,
                        |stores, global| {
                            stores
                                .assign_code(
                                    tex_state::env::CodeTableKind::Uccode,
                                    character,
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
                                character,
                                global,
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
                    .ok_or(TypedOperationError::Application(ExecError::InvalidCode {
                        context: "\\sfcode",
                        value,
                    }))? as SfCode;
                let old = env.stores.sfcode(character);
                let record = code_table_mutation("sfcode", character, i64::from(value), global);
                let receipt = AssignmentCommitter::new(env.stores, env.diagnostic_effects)
                    .scoped_word(
                        old,
                        value,
                        global,
                        record,
                        |stores, global| {
                            stores
                                .assign_code(
                                    tex_state::env::CodeTableKind::Sfcode,
                                    character,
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
                                character,
                                global,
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
                    .ok_or(TypedOperationError::Application(ExecError::InvalidCode {
                        context: "\\mathcode",
                        value,
                    }))? as MathCode;
                let old = env.stores.mathcode(character);
                let record = code_table_mutation("mathcode", character, value as i64, global);
                let receipt = AssignmentCommitter::new(env.stores, env.diagnostic_effects)
                    .scoped_word(
                        old,
                        value,
                        global,
                        record,
                        |stores, global| {
                            stores
                                .assign_code(
                                    tex_state::env::CodeTableKind::Mathcode,
                                    character,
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
                                character,
                                global,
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
                    .ok_or(TypedOperationError::Application(ExecError::InvalidCode {
                        context: "\\delcode",
                        value,
                    }))?;
                let old = env.stores.delcode(character);
                let record = code_table_mutation("delcode", character, i64::from(value), global);
                let receipt = AssignmentCommitter::new(env.stores, env.diagnostic_effects)
                    .scoped_word(
                        old,
                        value,
                        global,
                        record,
                        |stores, global| {
                            stores
                                .assign_code(
                                    tex_state::env::CodeTableKind::Delcode,
                                    character,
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
                                character,
                                global,
                                old,
                                value,
                            )
                        },
                    );
                self.retain_assignment_receipt(receipt);
            }
            _ => unreachable!(),
        }
        Ok(StepOutcome::assignment())
    }

    fn execute_font_definition(
        &mut self,
        request: &FontLoadRequest,
        global: bool,
        env: &mut StepEnv<'_, '_>,
    ) -> Result<(), TypedOperationError> {
        let resource = self
            .resolve_font_resource(request, env.stores, env.resource_provider)
            .map_err(TypedOperationError::Resource)?;
        let identifier = font_identifier_for_definition(env.stores, request.target);
        let observe_font_definition = self.command.profile().capabilities().supports_etex();
        if let Some(recovery) = &request.size_recovery {
            report_font_size_recovery(env.stores, env.diagnostic_effects, recovery)
                .map_err(TypedOperationError::Application)?;
        }
        let bind_null_font =
            |stores: &mut Universe, diagnostic_effects: &mut DiagnosticEffects| {
                let record = font_definition_mutation(
                    stores,
                    request.target,
                    global,
                    observe_font_definition,
                );
                AssignmentCommitter::new(stores, diagnostic_effects).unscoped(record, |stores| {
                    stores
                        .assign_resolved_meaning(
                            request.target,
                            ResolvedMeaning::Static(Meaning::Font(tex_state::font::NULL_FONT)),
                            assignment_scope(global),
                        )
                        .expect("font selector belongs to admitted state");
                    stores.set_font_identifier_symbol(tex_state::font::NULL_FONT, identifier);
                })
            };
        if matches!(resource, FontResource::Unavailable) {
            let selector = env.stores.resolve(request.target).to_owned();
            let selector_kind = env.stores.control_sequence_kind(request.target);
            report_font_not_loadable_with_context(
                env.stores,
                env.diagnostic_effects,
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
            )
            .map_err(TypedOperationError::Application)?;
            let receipt = bind_null_font(env.stores, env.diagnostic_effects);
            self.retain_assignment_receipt(receipt);
            return Ok(());
        }
        let loaded = match load_font(request, &resource) {
            Ok(loaded) => loaded,
            Err(ExecError::FontParse(_)) => {
                let selector = env.stores.resolve(request.target).to_owned();
                let selector_kind = env.stores.control_sequence_kind(request.target);
                report_font_not_loadable_with_context(
                    env.stores,
                    env.diagnostic_effects,
                    selector_kind,
                    &selector,
                    &request.name,
                    request.size,
                    FontLoadFailure::MalformedTfm,
                    request.error_context.clone(),
                )
                .map_err(TypedOperationError::Application)?;
                let receipt = bind_null_font(env.stores, env.diagnostic_effects);
                self.retain_assignment_receipt(receipt);
                return Ok(());
            }
            Err(error) => return Err(TypedOperationError::Application(error)),
        };
        let mut loaded = Some(loaded);
        let id = match env
            .stores
            .try_intern_font_with_identifier(&mut loaded, identifier)
        {
            Ok(id) => id,
            Err(_) => {
                let selector = env.stores.resolve(request.target).to_owned();
                let selector_kind = env.stores.control_sequence_kind(request.target);
                report_font_capacity(
                    env.stores,
                    env.diagnostic_effects,
                    selector_kind,
                    &selector,
                    &request.name,
                    request.size,
                    request.error_context.clone(),
                )
                .map_err(TypedOperationError::Application)?;
                let receipt = bind_null_font(env.stores, env.diagnostic_effects);
                self.retain_assignment_receipt(receipt);
                return Ok(());
            }
        };
        let record =
            font_definition_mutation(env.stores, request.target, global, observe_font_definition);
        let receipt = AssignmentCommitter::new(env.stores, env.diagnostic_effects).unscoped(
            record,
            |stores| {
                stores
                    .assign_resolved_meaning(
                        request.target,
                        ResolvedMeaning::Static(Meaning::Font(id)),
                        assignment_scope(global),
                    )
                    .expect("font selector belongs to admitted state")
            },
        );
        self.retain_assignment_receipt(receipt);
        Ok(())
    }

    fn execute_input_stream_command(
        &mut self,
        command: tex_command::CurrentCommand,
        primitive: UnexpandablePrimitive,
        global: bool,
        origin: OriginId,
        env: &mut StepEnv<'_, '_>,
    ) -> Result<StepOutcome, TypedOperationError> {
        let mut request = self.scan_cmd(env, Some(&command), origin, |p| {
            p.scan_input_stream_request(primitive, global)
        })?;
        let resource = self
            .resolve_input_stream_resource(&mut request, env.stores, env.resource_provider)
            .map_err(TypedOperationError::Resource)?;
        let fires_afterassignment = matches!(request, tex_command::InputStreamRequest::Read { .. });
        match request {
            tex_command::InputStreamRequest::Open {
                stream, file_name, ..
            } => {
                let slot = replay_stream_slot(stream);
                let packed_name = file_name.packed();
                env.stores.world_mut().close_in(slot);
                if let Some(resource) = resource {
                    if let Some(record) = resource.active_world_record() {
                        env.stores
                            .world_mut()
                            .open_in_record(slot, record)
                            .map_err(|e| TypedOperationError::Application(e.into()))?;
                    } else {
                        env.stores
                            .world_mut()
                            .set_memory_file(&packed_name, resource.bytes().to_vec())
                            .map_err(|e| TypedOperationError::Application(e.into()))?;
                        let content = InputReadState::read_input_file(
                            &mut env.stores.input_open_context(),
                            std::path::Path::new(&packed_name),
                        )
                        .map_err(|e| TypedOperationError::Application(e.into()))?;
                        env.stores
                            .world_mut()
                            .open_in_content(slot, &content)
                            .map_err(|e| TypedOperationError::Application(e.into()))?;
                    }
                }
            }
            tex_command::InputStreamRequest::Close { stream, .. } => {
                env.stores.world_mut().close_in(replay_stream_slot(stream));
            }
            tex_command::InputStreamRequest::Read {
                target,
                global,
                definition,
                ..
            } => {
                let observed =
                    ObservationValue::Tokens(observed_read_body(&definition, env.stores));
                let record = MutationRecord {
                    target: MutationTarget::Meaning,
                    key: ObservationValue::Name(env.stores.resolve(target).to_owned()),
                    value: observed,
                    global,
                };
                let receipt = AssignmentCommitter::new(env.stores, env.diagnostic_effects)
                    .unscoped_with_effects(Some(record), |stores, diagnostic_effects| {
                        assignment_tracing::trace_meaning_write(
                            stores,
                            diagnostic_effects,
                            Token::Cs(target),
                            true,
                            global,
                            |stores| {
                                stores
                                    .assign_resolved_meaning(
                                        target,
                                        ResolvedMeaning::Macro {
                                            flags: MeaningFlags::EMPTY,
                                            definition,
                                        },
                                        assignment_scope(global),
                                    )
                                    .expect("prepared read definition belongs to admitted state")
                            },
                        );
                    });
                self.retain_assignment_receipt(receipt);
            }
        }
        Ok(if fires_afterassignment {
            StepOutcome::assignment()
        } else {
            StepOutcome::done()
        })
    }

    fn execute_arithmetic_assignment(
        &mut self,
        command: tex_command::CurrentCommand,
        primitive: UnexpandablePrimitive,
        global: bool,
        origin: OriginId,
        env: &mut StepEnv<'_, '_>,
    ) -> Result<StepOutcome, TypedOperationError> {
        enum ScannedArithmetic {
            Valid(ArithmeticTarget, ArithmeticOperand),
            Invalid(tex_command::PrintCommand),
        }
        let scanned = self.scan_exec(env, Some(&command), origin, |p| {
            let mut destination = None;
            p.get_x_token_into(&mut destination)
                .map_err(command_error)?;
            let target_command = destination.ok_or(ExecError::UnsupportedAssignmentTarget)?;
            let target = match target_command.meaning() {
                ResolvedMeaning::Macro { .. } => {
                    return Ok(ScannedArithmetic::Invalid(
                        tex_command::PrintCommand::from_current(&target_command),
                    ));
                }
                ResolvedMeaning::Static(meaning) => match meaning {
                    Meaning::UnexpandablePrimitive(UnexpandablePrimitive::Count) => {
                        ArithmeticTarget::IntegerRegister(
                            p.scan_profile_register_index().map_err(command_error)?,
                        )
                    }
                    Meaning::UnexpandablePrimitive(UnexpandablePrimitive::Dimen) => {
                        ArithmeticTarget::DimensionRegister(
                            p.scan_profile_register_index().map_err(command_error)?,
                        )
                    }
                    Meaning::UnexpandablePrimitive(UnexpandablePrimitive::Skip) => {
                        ArithmeticTarget::GlueRegister {
                            index: p.scan_profile_register_index().map_err(command_error)?,
                            mu: false,
                        }
                    }
                    Meaning::UnexpandablePrimitive(UnexpandablePrimitive::Muskip) => {
                        ArithmeticTarget::GlueRegister {
                            index: p.scan_profile_register_index().map_err(command_error)?,
                            mu: true,
                        }
                    }
                    Meaning::CountRegister(index) => ArithmeticTarget::IntegerRegister(index),
                    Meaning::DimenRegister(index) => ArithmeticTarget::DimensionRegister(index),
                    Meaning::SkipRegister(index) => {
                        ArithmeticTarget::GlueRegister { index, mu: false }
                    }
                    Meaning::MuskipRegister(index) => {
                        ArithmeticTarget::GlueRegister { index, mu: true }
                    }
                    Meaning::IntParam(index) => ArithmeticTarget::IntegerParameter(index),
                    Meaning::DimenParam(index) => ArithmeticTarget::DimensionParameter(index),
                    Meaning::GlueParam(index) => {
                        ArithmeticTarget::GlueParameter { index, mu: false }
                    }
                    Meaning::MuGlueParam(index) => {
                        ArithmeticTarget::GlueParameter { index, mu: true }
                    }
                    _ => {
                        return Ok(ScannedArithmetic::Invalid(
                            tex_command::PrintCommand::from_current(&target_command),
                        ));
                    }
                },
            };
            let _ = p.scan_keyword("by").map_err(command_error)?;
            let operand = match target {
                ArithmeticTarget::IntegerRegister(_) | ArithmeticTarget::IntegerParameter(_) => {
                    ArithmeticOperand::Integer(p.scan_integer().map_err(command_error)?.value)
                }
                ArithmeticTarget::DimensionRegister(_)
                | ArithmeticTarget::DimensionParameter(_) => match primitive {
                    UnexpandablePrimitive::Advance => ArithmeticOperand::Dimension(
                        p.scan_dimension().map_err(command_error)?.value,
                    ),
                    UnexpandablePrimitive::Multiply | UnexpandablePrimitive::Divide => {
                        ArithmeticOperand::Integer(p.scan_integer().map_err(command_error)?.value)
                    }
                    _ => unreachable!(),
                },
                ArithmeticTarget::GlueRegister { mu, .. }
                | ArithmeticTarget::GlueParameter { mu, .. } => match primitive {
                    UnexpandablePrimitive::Advance => {
                        ArithmeticOperand::Glue(p.scan_glue(mu).map_err(command_error)?.value)
                    }
                    UnexpandablePrimitive::Multiply | UnexpandablePrimitive::Divide => {
                        ArithmeticOperand::Integer(p.scan_integer().map_err(command_error)?.value)
                    }
                    _ => unreachable!(),
                },
            };
            Ok(ScannedArithmetic::Valid(target, operand))
        })?;

        match scanned {
            ScannedArithmetic::Valid(target, operand) => {
                match apply_arithmetic(
                    primitive,
                    target,
                    operand,
                    global,
                    self.command.profile(),
                    env.stores,
                    env.diagnostic_effects,
                ) {
                    Err(ExecError::ArithmeticOverflow) => {
                        let context = self.command.output_open_context(env.stores);
                        let mut report = env.stores.print_err("Arithmetic overflow");
                        report.help(&[
                            "I can't carry out that multiplication or division,",
                            "since the result is out of range.",
                        ]);
                        report.context(context);
                        report
                            .error()
                            .defer_recovery(env.diagnostic_effects)
                            .map_err(|e| TypedOperationError::Application(e.into()))?;
                    }
                    Ok(receipt) => self.retain_assignment_receipt(receipt),
                    Err(error) => return Err(TypedOperationError::Application(error)),
                }
            }
            ScannedArithmetic::Invalid(target) => {
                let target = tex_command::print_cmd_chr_text(env.stores, target);
                let primitive = env
                    .stores
                    .primitive_name(Meaning::UnexpandablePrimitive(primitive))
                    .expect("installed arithmetic primitive has a canonical name")
                    .to_owned();
                let context = self.command.output_open_context(env.stores);
                let mut report = env.stores.print_err("You can't use `");
                report
                    .print(&target)
                    .print("' after ")
                    .print_esc(&primitive);
                report.help(&["I'm forgetting what you said and not changing anything."]);
                report.context(context);
                report
                    .error()
                    .defer_recovery(env.diagnostic_effects)
                    .map_err(|e| TypedOperationError::Application(e.into()))?;
            }
        }
        Ok(StepOutcome::assignment())
    }

    fn apply_setbox_assignment(
        &mut self,
        target: SetBoxTarget,
        path: ScannedSetBoxPath,
        env: &mut StepEnv<'_, '_>,
    ) -> Result<(), ExecError> {
        if let ScannedSetBoxPath::Payload(ScannedBoxShiftPayload::LastBox { error_context }) = path
        {
            let state = &self.command;
            let node = crate::box_runtime::take_last_box(
                &mut self.modes,
                env.stores,
                env.diagnostic_effects,
                self.fuel.fuel_mut(),
                |stores| render_diagnostic_context(state, stores, *error_context),
            )?;
            self.boxes.pending_setbox = Some(PendingSetBox { target });
            let context = self.boxes.take_box_context(false);
            self.box_end(
                context,
                node,
                env.stores,
                env.diagnostic_effects,
                env.resource_provider,
            )?;
            return Ok(());
        }

        self.boxes.pending_setbox = Some(PendingSetBox { target });
        match path {
            ScannedSetBoxPath::Forbidden { error_context } => {
                let _ = self.boxes.take_box_context(false);
                report_improper_setbox(error_context, env.stores, env.diagnostic_effects)?;
            }
            ScannedSetBoxPath::Payload(payload) => match payload {
                ScannedBoxShiftPayload::Missing => {
                    let _ = self.boxes.take_box_context(false);
                    let context = self.command.output_open_context(env.stores);
                    report_improper_setbox(context, env.stores, env.diagnostic_effects)?;
                }
                ScannedBoxShiftPayload::BoxRegister { index, copy } => {
                    let id = read_box_register(index, copy, env.stores);
                    let node = crate::box_runtime::first_box_node(env.stores, id);
                    let context = self.boxes.take_box_context(false);
                    self.box_end(
                        context,
                        node,
                        env.stores,
                        env.diagnostic_effects,
                        env.resource_provider,
                    )?;
                }
                ScannedBoxShiftPayload::LastBox { .. } => unreachable!(),
                ScannedBoxShiftPayload::VSplit(split) => {
                    if let Some(context) = &split.missing_to_context {
                        report_missing_vsplit_to(context, env.diagnostic_effects, env.stores)?;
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
                    )?;
                    let context = self.boxes.take_box_context(false);
                    self.box_end(
                        context,
                        node,
                        env.stores,
                        env.diagnostic_effects,
                        env.resource_provider,
                    )?;
                }
                ScannedBoxShiftPayload::Construction(construction) => {
                    let pending = self.boxes.pending_setbox.take();
                    self.begin_replay_box(
                        construction,
                        pending,
                        false,
                        env.stores,
                        env.diagnostic_effects,
                    )?;
                }
            },
        }
        Ok(())
    }
}
