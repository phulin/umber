//! Direct scan-and-apply execution for pdfTeX extension and whatsit commands.

use super::*;

fn pdf_extension_name(primitive: UnexpandablePrimitive) -> Option<&'static str> {
    Some(match primitive {
        UnexpandablePrimitive::PdfXImage => "pdfximage",
        UnexpandablePrimitive::PdfRefXImage => "pdfrefximage",
        UnexpandablePrimitive::PdfInterwordSpaceOn => "pdfinterwordspaceon",
        UnexpandablePrimitive::PdfInterwordSpaceOff => "pdfinterwordspaceoff",
        UnexpandablePrimitive::PdfFakeSpace => "pdffakespace",
        UnexpandablePrimitive::PdfRunningLinkOn => "pdfrunninglinkon",
        UnexpandablePrimitive::PdfRunningLinkOff => "pdfrunninglinkoff",
        UnexpandablePrimitive::PdfSpaceFont => "pdfspacefont",
        UnexpandablePrimitive::PdfObject => "pdfobj",
        UnexpandablePrimitive::PdfReferenceObject => "pdfrefobj",
        UnexpandablePrimitive::PdfXForm => "pdfxform",
        UnexpandablePrimitive::PdfRefXForm => "pdfrefxform",
        UnexpandablePrimitive::PdfLiteral => "pdfliteral",
        UnexpandablePrimitive::PdfSetMatrix => "pdfsetmatrix",
        UnexpandablePrimitive::PdfSave => "pdfsave",
        UnexpandablePrimitive::PdfRestore => "pdfrestore",
        UnexpandablePrimitive::PdfColorStack => "pdfcolorstack",
        UnexpandablePrimitive::PdfSnapRefPoint => "pdfsnaprefpoint",
        UnexpandablePrimitive::PdfSnapY => "pdfsnapy",
        UnexpandablePrimitive::PdfSnapYComp => "pdfsnapycomp",
        UnexpandablePrimitive::PdfAnnot => "pdfannot",
        UnexpandablePrimitive::PdfStartLink => "pdfstartlink",
        UnexpandablePrimitive::PdfEndLink => "pdfendlink",
        UnexpandablePrimitive::PdfOutline => "pdfoutline",
        UnexpandablePrimitive::PdfDest => "pdfdest",
        UnexpandablePrimitive::PdfThread => "pdfthread",
        UnexpandablePrimitive::PdfStartThread => "pdfstartthread",
        UnexpandablePrimitive::PdfEndThread => "pdfendthread",
        UnexpandablePrimitive::PdfFontAttr => "pdffontattr",
        UnexpandablePrimitive::PdfIncludeChars => "pdfincludechars",
        UnexpandablePrimitive::PdfMapFile => "pdfmapfile",
        UnexpandablePrimitive::PdfMapLine => "pdfmapline",
        _ => return None,
    })
}

fn require_pdf_mode(
    stores: &Universe,
    primitive: UnexpandablePrimitive,
) -> Result<(), TypedOperationError> {
    if stores.int_param(IntParam::PDF_OUTPUT) <= 0 {
        return Err(TypedOperationError::Application(
            ExecError::PdfExtensionInDviMode(
                pdf_extension_name(primitive).expect("PDF-only primitive has a canonical name"),
            ),
        ));
    }
    Ok(())
}

impl MainControl {
    /// Returns whether `meaning` belongs to the direct PDF/whatsit command family.
    pub(super) fn is_pdf_or_whatsit_command(meaning: ResolvedMeaning) -> bool {
        matches!(
            meaning,
            ResolvedMeaning::Static(Meaning::UnexpandablePrimitive(
                UnexpandablePrimitive::PdfXImage
                    | UnexpandablePrimitive::PdfRefXImage
                    | UnexpandablePrimitive::PdfSetRandomSeed
                    | UnexpandablePrimitive::PdfResetTimer
                    | UnexpandablePrimitive::PdfInterwordSpaceOn
                    | UnexpandablePrimitive::PdfInterwordSpaceOff
                    | UnexpandablePrimitive::PdfFakeSpace
                    | UnexpandablePrimitive::PdfRunningLinkOn
                    | UnexpandablePrimitive::PdfRunningLinkOff
                    | UnexpandablePrimitive::PdfSpaceFont
                    | UnexpandablePrimitive::PdfObject
                    | UnexpandablePrimitive::PdfReferenceObject
                    | UnexpandablePrimitive::PdfXForm
                    | UnexpandablePrimitive::PdfRefXForm
                    | UnexpandablePrimitive::PdfInfo
                    | UnexpandablePrimitive::PdfCatalog
                    | UnexpandablePrimitive::PdfNames
                    | UnexpandablePrimitive::PdfTrailer
                    | UnexpandablePrimitive::PdfTrailerId
                    | UnexpandablePrimitive::PdfLiteral
                    | UnexpandablePrimitive::PdfSetMatrix
                    | UnexpandablePrimitive::PdfSave
                    | UnexpandablePrimitive::PdfRestore
                    | UnexpandablePrimitive::PdfColorStack
                    | UnexpandablePrimitive::PdfSavePos
                    | UnexpandablePrimitive::PdfSnapRefPoint
                    | UnexpandablePrimitive::PdfSnapY
                    | UnexpandablePrimitive::PdfSnapYComp
                    | UnexpandablePrimitive::PdfAnnot
                    | UnexpandablePrimitive::PdfStartLink
                    | UnexpandablePrimitive::PdfEndLink
                    | UnexpandablePrimitive::PdfOutline
                    | UnexpandablePrimitive::PdfDest
                    | UnexpandablePrimitive::PdfThread
                    | UnexpandablePrimitive::PdfStartThread
                    | UnexpandablePrimitive::PdfEndThread
                    | UnexpandablePrimitive::PdfFontExpand
                    | UnexpandablePrimitive::PdfFontAttr
                    | UnexpandablePrimitive::PdfIncludeChars
                    | UnexpandablePrimitive::PdfMapFile
                    | UnexpandablePrimitive::PdfMapLine
                    | UnexpandablePrimitive::PdfGlyphToUnicode
                    | UnexpandablePrimitive::PdfNoBuiltinToUnicode
                    | UnexpandablePrimitive::PdfLpCode
                    | UnexpandablePrimitive::PdfRpCode
                    | UnexpandablePrimitive::PdfEfCode
                    | UnexpandablePrimitive::PdfTagCode
                    | UnexpandablePrimitive::PdfKnbsCode
                    | UnexpandablePrimitive::PdfStbsCode
                    | UnexpandablePrimitive::PdfShbsCode
                    | UnexpandablePrimitive::PdfKnbcCode
                    | UnexpandablePrimitive::PdfKnacCode
                    | UnexpandablePrimitive::PdfNoLigatures
                    | UnexpandablePrimitive::Immediate
                    | UnexpandablePrimitive::OpenOut
                    | UnexpandablePrimitive::CloseOut
                    | UnexpandablePrimitive::Write
                    | UnexpandablePrimitive::Special
            ))
        )
    }

    fn append_whatsit_step(
        &mut self,
        env: &mut StepEnv<'_, '_>,
        whatsit: Whatsit,
    ) -> Result<StepOutcome, TypedOperationError> {
        crate::box_runtime::append_whatsit(
            &mut self.modes,
            env.stores,
            env.diagnostic_effects,
            self.fuel.fuel_mut(),
            whatsit,
        )
        .map_err(TypedOperationError::Application)?;
        Ok(StepOutcome::done())
    }

    fn scan_pdf_only<R>(
        &mut self,
        env: &mut StepEnv<'_, '_>,
        command: tex_command::CurrentCommand,
        origin: OriginId,
        primitive: UnexpandablePrimitive,
        f: impl FnOnce(&mut CommandProcessor<'_>) -> Result<R, CommandError>,
    ) -> Result<R, TypedOperationError> {
        self.scan_consuming(env, command, origin, |processor, command| {
            if let Some(name) = pdf_extension_name(primitive)
                && processor.int_param(IntParam::PDF_OUTPUT) <= 0
            {
                processor.back_input(command).map_err(command_error)?;
                return Err(ExecError::PdfExtensionInDviMode(name));
            }
            f(processor).map_err(command_error)
        })
    }

    pub(super) fn execute_pdf_or_whatsit_command(
        &mut self,
        command: tex_command::CurrentCommand,
        env: &mut StepEnv<'_, '_>,
        origin: OriginId,
        mode: Mode,
    ) -> Result<StepOutcome, TypedOperationError> {
        let ResolvedMeaning::Static(Meaning::UnexpandablePrimitive(primitive)) = command.meaning()
        else {
            unreachable!("caller verified PDF/whatsit primitive")
        };

        match primitive {
            UnexpandablePrimitive::PdfXImage => {
                let mut request = self.scan_pdf_only(env, command, origin, primitive, |p| {
                    p.scan_pdf_image_request()
                })?;
                self.finish_pdf_ximage(&mut request, env.stores, env.resource_provider)?;
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::PdfRefXImage => {
                let object = self.scan_pdf_only(env, command, origin, primitive, |p| {
                    Ok(p.scan_integer()?.value)
                })?;
                require_pdf_mode(env.stores, primitive)?;
                let image = u32::try_from(object)
                    .ok()
                    .and_then(|raw| tex_state::PdfExternalImageId::new(raw).ok())
                    .and_then(|id| env.stores.pdf_external_image_record(id))
                    .ok_or(TypedOperationError::Application(
                        ExecError::PdfReferencedObjectNotFound,
                    ))?;
                let dimensions = image.dimensions();
                self.append_whatsit_step(
                    env,
                    Whatsit::PdfRefXImage {
                        object: image.id().raw(),
                        width: dimensions.width,
                        height: dimensions.height,
                        depth: dimensions.depth,
                    },
                )
            }
            UnexpandablePrimitive::PdfSetRandomSeed => {
                let seed =
                    self.scan_cmd(env, Some(&command), origin, |p| Ok(p.scan_integer()?.value))?;
                env.stores
                    .world_mut()
                    .set_pdf_random_seed(seed.saturating_abs());
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::PdfResetTimer => {
                env.stores.world_mut().reset_pdf_timer();
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::PdfInterwordSpaceOn
            | UnexpandablePrimitive::PdfInterwordSpaceOff
            | UnexpandablePrimitive::PdfFakeSpace => {
                let control = match primitive {
                    UnexpandablePrimitive::PdfInterwordSpaceOn => {
                        tex_state::node::PdfAccessibilityControl::InterwordSpaceOn
                    }
                    UnexpandablePrimitive::PdfInterwordSpaceOff => {
                        tex_state::node::PdfAccessibilityControl::InterwordSpaceOff
                    }
                    UnexpandablePrimitive::PdfFakeSpace => {
                        tex_state::node::PdfAccessibilityControl::FakeSpace
                    }
                    _ => unreachable!(),
                };
                require_pdf_mode(env.stores, primitive)?;
                self.append_whatsit_step(env, Whatsit::PdfAccessibility(control))
            }
            UnexpandablePrimitive::PdfRunningLinkOn | UnexpandablePrimitive::PdfRunningLinkOff => {
                require_pdf_mode(env.stores, primitive)?;
                self.append_whatsit_step(
                    env,
                    Whatsit::PdfRunningLink(primitive == UnexpandablePrimitive::PdfRunningLinkOn),
                )
            }
            UnexpandablePrimitive::PdfSpaceFont => {
                let tokens = self.scan_cmd(env, Some(&command), origin, |p| {
                    Ok(p.scan_balanced_text(true)?.tokens)
                })?;
                require_pdf_mode(env.stores, primitive)?;
                let name = pdf_graphics_text(&tokens, env.stores);
                env.stores.set_pdf_space_font_name(name);
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::PdfObject => {
                let request = self.scan_pdf_only(env, command, origin, primitive, |p| {
                    p.scan_pdf_object_request()
                })?;
                apply_pdf_object_request(&request, env.stores, false)
                    .map_err(TypedOperationError::Application)?;
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::PdfReferenceObject => {
                let request = self.scan_pdf_only(env, command, origin, primitive, |p| {
                    p.scan_pdf_reference_object_request()
                })?;
                require_pdf_mode(env.stores, primitive)?;
                let object = u32::try_from(request.object)
                    .ok()
                    .filter(|object| env.stores.pdf_raw_object(*object).is_some())
                    .ok_or(TypedOperationError::Application(
                        ExecError::PdfReferencedObjectNotFound,
                    ))?;
                self.append_whatsit_step(env, Whatsit::PdfReferenceObject { object })
            }
            UnexpandablePrimitive::PdfXForm | UnexpandablePrimitive::PdfRefXForm => {
                let request = self.scan_pdf_only(env, command, origin, primitive, |p| {
                    p.scan_pdf_form_request(primitive)
                })?;
                let pending = self
                    .apply_pdf_form_request(&request, env.stores, env.diagnostic_effects, false)
                    .map_err(TypedOperationError::Application)?;
                debug_assert!(pending.is_none());
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::PdfInfo
            | UnexpandablePrimitive::PdfCatalog
            | UnexpandablePrimitive::PdfNames
            | UnexpandablePrimitive::PdfTrailer
            | UnexpandablePrimitive::PdfTrailerId => {
                let request = self.scan_cmd(env, Some(&command), origin, |p| {
                    p.scan_pdf_document_fragment_request(primitive)
                })?;
                if env.stores.int_param(IntParam::PDF_OUTPUT) <= 0 {
                    if matches!(request.kind, tex_state::PdfDocumentFragmentKind::Names) {
                        return Err(TypedOperationError::Application(
                            ExecError::PdfExtensionInDviMode("pdfnames"),
                        ));
                    }
                    let name = match request.kind {
                        tex_state::PdfDocumentFragmentKind::Info => "pdfinfo",
                        tex_state::PdfDocumentFragmentKind::Catalog => "pdfcatalog",
                        tex_state::PdfDocumentFragmentKind::Trailer => "pdftrailer",
                        tex_state::PdfDocumentFragmentKind::TrailerId => "pdftrailerid",
                        tex_state::PdfDocumentFragmentKind::Names => unreachable!(),
                    };
                    env.stores.printer().print_rendered(&format!(
                        "\npdfTeX warning (\\{name}): not allowed in DVI mode (\\pdfoutput <= 0); ignoring it\n"
                    ));
                    return Ok(StepOutcome::done());
                }
                let fragment_tokens = env
                    .stores
                    .allocate_token_list(&request.text.tokens)
                    .map_err(|_| TypedOperationError::Application(ExecError::PdfObjectCapacity))?;
                env.stores
                    .append_pdf_document_fragment(request.kind, fragment_tokens);
                if let Some(action) = &request.open_action {
                    let action = allocate_pdf_action(env.stores, action)
                        .map_err(TypedOperationError::Application)?;
                    if env.stores.pdf_catalog_open_action().is_some() {
                        return Err(TypedOperationError::Application(
                            ExecError::PdfDuplicateOpenAction,
                        ));
                    }
                    let (destination, structure, thread) =
                        pdf_action_target_identities(env.stores, &action);
                    env.stores
                        .set_pdf_catalog_open_action_with_targets(
                            action,
                            destination,
                            structure,
                            thread,
                        )
                        .map_err(|_| {
                            TypedOperationError::Application(ExecError::PdfObjectCapacity)
                        })?;
                }
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::PdfLiteral
            | UnexpandablePrimitive::PdfSetMatrix
            | UnexpandablePrimitive::PdfSave
            | UnexpandablePrimitive::PdfRestore
            | UnexpandablePrimitive::PdfColorStack
            | UnexpandablePrimitive::PdfSavePos
            | UnexpandablePrimitive::PdfSnapRefPoint
            | UnexpandablePrimitive::PdfSnapY
            | UnexpandablePrimitive::PdfSnapYComp => {
                let request = self.scan_pdf_only(env, command, origin, primitive, |p| {
                    Ok(p.scan_pdf_graphics_request(primitive)?
                        .expect("graphics primitive has a typed request"))
                })?;
                apply_pdf_graphics_request(
                    &request,
                    env.stores,
                    &mut self.modes,
                    &self.command,
                    env.diagnostic_effects,
                    self.fuel.fuel_mut(),
                )
                .map_err(TypedOperationError::Application)?;
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::PdfAnnot
            | UnexpandablePrimitive::PdfStartLink
            | UnexpandablePrimitive::PdfEndLink
            | UnexpandablePrimitive::PdfOutline
            | UnexpandablePrimitive::PdfDest
            | UnexpandablePrimitive::PdfThread
            | UnexpandablePrimitive::PdfStartThread
            | UnexpandablePrimitive::PdfEndThread => {
                let request = self.scan_consuming(env, command, origin, |processor, command| {
                    if processor.int_param(IntParam::PDF_OUTPUT) <= 0 {
                        processor.back_input(command).map_err(command_error)?;
                        return Err(ExecError::PdfExtensionInDviMode(
                            pdf_extension_name(primitive).expect("navigation PDF primitive"),
                        ));
                    }
                    if matches!(
                        primitive,
                        UnexpandablePrimitive::PdfStartLink | UnexpandablePrimitive::PdfEndLink
                    ) && matches!(mode, Mode::Vertical | Mode::InternalVertical)
                    {
                        processor.back_input(command).map_err(command_error)?;
                        return Err(ExecError::PdfLinkInVerticalMode(
                            pdf_extension_name(primitive).expect("link primitive"),
                        ));
                    }
                    processor
                        .scan_pdf_navigation_request(primitive)
                        .map_err(command_error)
                })?;
                apply_pdf_navigation_request(
                    &request,
                    env.stores,
                    &mut self.modes,
                    env.diagnostic_effects,
                    self.fuel.fuel_mut(),
                )
                .map_err(TypedOperationError::Application)?;
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::PdfFontExpand => {
                let (font, spec) = self.scan_exec(env, Some(&command), origin, |p| {
                    let font = p.scan_font_selector().map_err(command_error)?;
                    let _ = p.scan_optional_equals().map_err(command_error)?;
                    let stretch = p.scan_integer().map_err(command_error)?.value;
                    let shrink = p.scan_integer().map_err(command_error)?.value;
                    let step = p.scan_integer().map_err(command_error)?.value;
                    let auto_expand = p.scan_keyword("autoexpand").map_err(command_error)?.value;
                    let spec = tex_typeset::expansion::FontExpansionSpec::new(
                        stretch,
                        shrink,
                        step,
                        auto_expand,
                    )?;
                    Ok((font, spec))
                })?;
                env.stores
                    .configure_font_expansion(
                        font,
                        tex_state::font::FontExpansion {
                            stretch: spec.stretch() as u16,
                            shrink: spec.shrink() as u16,
                            step: spec.step() as u8,
                            auto_expand: spec.auto_expand(),
                        },
                    )
                    .map_err(|error| TypedOperationError::Application(error.into()))?;
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::PdfFontAttr
            | UnexpandablePrimitive::PdfIncludeChars
            | UnexpandablePrimitive::PdfMapFile
            | UnexpandablePrimitive::PdfMapLine
            | UnexpandablePrimitive::PdfGlyphToUnicode
            | UnexpandablePrimitive::PdfNoBuiltinToUnicode => {
                let scanned = self.scan_pdf_only(env, command, origin, primitive, |p| {
                    p.scan_pdf_font_action(primitive)
                })?;
                let first = scanned
                    .first
                    .as_deref()
                    .map(|tokens| pdf_graphics_text(tokens, env.stores));
                match primitive {
                    UnexpandablePrimitive::PdfFontAttr => env.stores.set_pdf_font_attribute(
                        scanned.font.expect("font attribute scanned a font"),
                        first.expect("font attribute scanned text"),
                    ),
                    UnexpandablePrimitive::PdfIncludeChars => env.stores.include_pdf_font_chars(
                        scanned.font.expect("include chars scanned a font"),
                        first.expect("include chars scanned text"),
                    ),
                    UnexpandablePrimitive::PdfNoBuiltinToUnicode => {
                        env.stores.disable_pdf_builtin_to_unicode(
                            scanned.font.expect("no builtin ToUnicode scanned a font"),
                        )
                    }
                    UnexpandablePrimitive::PdfGlyphToUnicode => {
                        let glyph = first.expect("glyph mapping scanned a glyph");
                        let unicode = pdf_graphics_text(
                            scanned
                                .second
                                .as_deref()
                                .expect("glyph mapping scanned a Unicode value"),
                            env.stores,
                        );
                        match parse_glyph_to_unicode(&glyph, &unicode) {
                            GlyphToUnicodeParse::Mapping(mapping) => {
                                env.stores.set_pdf_glyph_to_unicode(mapping)
                            }
                            GlyphToUnicodeParse::Warning(message) => {
                                env.stores.printer().print_rendered(&format!(
                                    "\npdfTeX warning: pdftex: ToUnicode: {message}\n"
                                ));
                            }
                        }
                    }
                    UnexpandablePrimitive::PdfMapFile => {
                        let bytes = first.expect("map file scanned text");
                        if bytes.iter().all(u8::is_ascii_whitespace) {
                            env.stores
                                .push_pdf_font_map(tex_state::PdfFontMapOperation::BlockDefault);
                        } else {
                            let parsed = tex_fonts::PdfFontMapFile::parse(&bytes)
                                .map_err(|error| TypedOperationError::Application(error.into()))?;
                            env.stores
                                .push_pdf_font_map(tex_state::PdfFontMapOperation::File(parsed));
                        }
                    }
                    UnexpandablePrimitive::PdfMapLine => {
                        let bytes = first.expect("map line scanned text");
                        if bytes.iter().all(u8::is_ascii_whitespace) {
                            env.stores
                                .push_pdf_font_map(tex_state::PdfFontMapOperation::BlockDefault);
                        } else {
                            let duplicate_count = env.stores.pdf_font_map_duplicate_names().len();
                            let parsed = tex_fonts::PdfFontMapEntry::parse(&bytes)
                                .map_err(|error| TypedOperationError::Application(error.into()))?;
                            env.stores
                                .push_pdf_font_map(tex_state::PdfFontMapOperation::Line(parsed));
                            let duplicates = env.stores.pdf_font_map_duplicate_names();
                            if duplicates.len() > duplicate_count
                                && env.stores.int_param(IntParam::PDF_SUPPRESS_WARNING_DUP_MAP) <= 0
                            {
                                let name = String::from_utf8_lossy(
                                    duplicates.last().expect("new duplicate has a name"),
                                );
                                env.stores.printer().print_rendered(&format!(
                                    "\npdfTeX warning: pdftex: fontmap entry for `{name}' already exists, duplicates ignored\n"
                                ));
                            }
                        }
                    }
                    _ => unreachable!(),
                }
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::PdfLpCode
            | UnexpandablePrimitive::PdfRpCode
            | UnexpandablePrimitive::PdfEfCode
            | UnexpandablePrimitive::PdfTagCode
            | UnexpandablePrimitive::PdfKnbsCode
            | UnexpandablePrimitive::PdfStbsCode
            | UnexpandablePrimitive::PdfShbsCode
            | UnexpandablePrimitive::PdfKnbcCode
            | UnexpandablePrimitive::PdfKnacCode => {
                let (font, character, value) = self.scan_cmd(env, Some(&command), origin, |p| {
                    let font = p.scan_font_selector()?;
                    let character = p
                        .scan_restricted_integer(RestrictedIntegerClass::CharacterCode)?
                        .value;
                    let character =
                        u8::try_from(character).expect("pdfTeX character scanner is byte bounded");
                    let _ = p.scan_optional_equals()?;
                    Ok((font, character, p.scan_integer()?.value))
                })?;
                let table = pdf_font_code_table(primitive);
                let record = MutationRecord {
                    target: MutationTarget::Register,
                    key: ObservationValue::Name(format!("{table:?}:{}:{character}", font.raw())),
                    value: ObservationValue::Integer(i64::from(value)),
                    global: true,
                };
                let receipt = AssignmentCommitter::new(env.stores, env.diagnostic_effects)
                    .unscoped(Some(record), |stores| {
                        stores.set_pdf_font_code(table, font, character, value)
                    });
                self.retain_assignment_receipt(receipt);
                Ok(StepOutcome::assignment())
            }
            UnexpandablePrimitive::PdfNoLigatures => {
                let font =
                    self.scan_cmd(env, Some(&command), origin, |p| Ok(p.scan_font_selector()?))?;
                let record = MutationRecord {
                    target: MutationTarget::Register,
                    key: ObservationValue::Name("pdf_no_ligatures".into()),
                    value: ObservationValue::Name(font.raw().to_string()),
                    global: true,
                };
                let receipt = AssignmentCommitter::new(env.stores, env.diagnostic_effects)
                    .unscoped(Some(record), |stores| {
                        stores.disable_pdf_font_ligatures(font)
                    });
                self.retain_assignment_receipt(receipt);
                Ok(StepOutcome::assignment())
            }
            UnexpandablePrimitive::Immediate => {
                let (extension, trace_changed) =
                    self.scan_consuming(env, command, origin, |processor, command| {
                        let trace_count = processor.command_trace_count();
                        processor.set_command_trace_mode_prefix(Some("no mode".into()));
                        let extension = processor
                            .scan_immediate_extension(processor.int_param(IntParam::PDF_OUTPUT) > 0)
                            .map_err(command_error)?;
                        if matches!(extension, ImmediateExtension::PdfExtensionInDviMode(_)) {
                            processor.back_input_saved(command).map_err(command_error)?;
                        }
                        Ok((extension, processor.command_trace_count() != trace_count))
                    })?;
                if trace_changed {
                    self.shown_mode = None;
                }
                match extension {
                    ImmediateExtension::Continue => {}
                    ImmediateExtension::PdfExtensionInDviMode(inner) => {
                        return Err(TypedOperationError::Application(
                            ExecError::PdfExtensionInDviMode(
                                pdf_extension_name(inner)
                                    .expect("only immediate PDF extensions reach this result"),
                            ),
                        ));
                    }
                    ImmediateExtension::OpenOut { stream, file_name } => {
                        let target = replay_openout_target(file_name.packed());
                        env.stores
                            .open_output_stream(StreamSlot::new(stream), target.clone().into());
                        self.capabilities
                            .invalidate_input_unavailability_for_output(&target);
                        self.capabilities.invalidate_font_unavailability_for_output(
                            std::path::Path::new(&target),
                        );
                        self.capabilities
                            .invalidate_pdf_images_for_output(std::path::Path::new(&target));
                        if self.command.engine_semantics().supports_pdftex() {
                            let tracing_online = env.stores.int_param(IntParam::TRACING_ONLINE);
                            let (terminal_line_is_open, log_line_is_open) = {
                                let printer = env.stores.printer();
                                (printer.terminal_offset() > 0, printer.log_offset() > 0)
                            };
                            let (sink, text) = crate::diagnostics::report_openout(
                                tracing_online,
                                terminal_line_is_open,
                                log_line_is_open,
                                stream,
                                &target,
                            );
                            write_preframed_immediate_text(
                                env.stores,
                                env.diagnostic_effects,
                                sink,
                                text,
                            );
                        }
                    }
                    ImmediateExtension::Write { stream, tokens } => {
                        if self.observes_mutations() {
                            let observed = tokens
                                .iter()
                                .map(|word| observed_macro_token(word.semantic_token(), env.stores))
                                .collect();
                            self.observe_committed([CommandObservation::Effect(EffectRecord {
                                kind: ObservationEffectKind::Write,
                                channel: format!("stream:{}", stream.normalized_number()),
                                value: ObservationValue::Tokens(observed),
                                source: None,
                            })]);
                        }
                        let text = write_text(&tokens, env.stores);
                        let bytes =
                            self.command.profile().encode_output_text(&text).expect(
                                "write text belongs to the active command character domain",
                            );
                        if let Some(sink) = immediate_write_sink(stream, env.stores) {
                            write_immediate_encoded_text(
                                env.stores,
                                env.diagnostic_effects,
                                sink,
                                text,
                                bytes,
                            );
                        }
                    }
                    ImmediateExtension::CloseOut { stream } => {
                        if let Some(stream) = stream.stream_slot() {
                            env.stores.close_output_stream(stream);
                        }
                    }
                    ImmediateExtension::PdfObject(request) => {
                        if matches!(request, tex_command::PdfObjectRequest::Reserve) {
                            return Err(TypedOperationError::Application(
                                ExecError::PdfImmediateReservedObject,
                            ));
                        }
                        apply_pdf_object_request(&request, env.stores, true)
                            .map_err(TypedOperationError::Application)?;
                    }
                    ImmediateExtension::PdfForm(request) => {
                        let form = self
                            .apply_pdf_form_request(
                                &request,
                                env.stores,
                                env.diagnostic_effects,
                                true,
                            )
                            .map_err(TypedOperationError::Application)?
                            .expect("immediate form creation returns a publication record");
                        self.publish_immediate_pdf_form(
                            form,
                            env.stores,
                            env.diagnostic_effects,
                            env.resource_provider,
                        )
                        .map_err(TypedOperationError::Application)?;
                    }
                    ImmediateExtension::PdfImage(mut request) => {
                        self.finish_pdf_ximage(&mut request, env.stores, env.resource_provider)?;
                    }
                }
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::OpenOut => {
                let (stream, file_name) = self.scan_cmd(env, Some(&command), origin, |p| {
                    let stream = p
                        .scan_restricted_integer(RestrictedIntegerClass::FourBit)?
                        .value as u8;
                    let _ = p.scan_optional_equals()?;
                    Ok((stream, p.scan_file_name()?.packed()))
                })?;
                self.append_whatsit_step(
                    env,
                    Whatsit::OpenOut {
                        slot: StreamSlot::new(stream),
                        path: file_name,
                    },
                )
            }
            UnexpandablePrimitive::CloseOut => {
                let stream =
                    self.scan_cmd(env, Some(&command), origin, |p| p.scan_write_stream())?;
                self.append_whatsit_step(
                    env,
                    Whatsit::CloseOut {
                        slot: stream.stream_slot(),
                    },
                )
            }
            UnexpandablePrimitive::Write => {
                let (stream, tokens) = self.scan_cmd(env, Some(&command), origin, |p| {
                    let stream = p.scan_write_stream()?;
                    let tokens = p.scan_balanced_text(false)?.tokens;
                    Ok((stream, tokens))
                })?;
                let tokens = env.stores.allocate_node_token_list(&tokens).map_err(|_| {
                    TypedOperationError::Application(ExecError::MissingToken {
                        context: "deferred write token list",
                    })
                })?;
                self.append_whatsit_step(
                    env,
                    Whatsit::DeferredWrite {
                        sink: replay_write_sink(stream),
                        tokens,
                    },
                )
            }
            UnexpandablePrimitive::Special => {
                let (deferred, tokens) = self.scan_cmd(env, Some(&command), origin, |p| {
                    let (deferred, text) = p.scan_special()?;
                    Ok((deferred, text.tokens))
                })?;
                let whatsit = if deferred {
                    let tokens = env.stores.allocate_node_token_list(&tokens).map_err(|_| {
                        TypedOperationError::Application(ExecError::MissingToken {
                            context: "deferred special token list",
                        })
                    })?;
                    Whatsit::DeferredSpecial {
                        class: "dvi".to_owned(),
                        tokens,
                    }
                } else {
                    let mut text = String::new();
                    for word in &tokens {
                        tex_state::token_show::append_token_string_text(
                            env.stores,
                            word.semantic_token(),
                            &mut text,
                        );
                    }
                    Whatsit::Special {
                        class: "dvi".to_owned(),
                        payload: tex_byte_text(&text),
                    }
                };
                self.append_whatsit_step(env, whatsit)
            }
            _ => unreachable!("caller verified PDF/whatsit primitive"),
        }
    }

    fn finish_pdf_ximage(
        &mut self,
        request: &mut PdfImageRequest,
        stores: &mut Universe,
        resource_provider: &mut Option<&mut dyn ResourceProvider>,
    ) -> Result<(), TypedOperationError> {
        let resource = self
            .resolve_pdf_image_resource(request, stores, resource_provider)
            .map_err(TypedOperationError::Resource)?;
        require_pdf_mode(stores, UnexpandablePrimitive::PdfXImage)?;
        let source = match resource {
            PdfImageResource::Available(source) => source,
            PdfImageResource::Unavailable => {
                return Err(TypedOperationError::Application(ExecError::PdfImageOpen {
                    name: std::mem::take(&mut request.name),
                    message: "image is unavailable".to_owned(),
                }));
            }
            PdfImageResource::Invalid(message) => {
                return Err(TypedOperationError::Application(ExecError::PdfImageOpen {
                    name: std::mem::take(&mut request.name),
                    message,
                }));
            }
        };
        let dimensions =
            pdf_image_dimensions(&source, request.width, request.height, request.depth);
        let attributes = request
            .attr
            .as_deref()
            .map(|tokens| pdf_graphics_text(tokens, stores))
            .unwrap_or_default();
        stores
            .allocate_pdf_external_image(source, dimensions, request.color_space_object, attributes)
            .map_err(|_| TypedOperationError::Application(ExecError::PdfObjectCapacity))?;
        Ok(())
    }
}
