//! Direct scan-and-apply execution for pdfTeX extension and whatsit commands.

use super::*;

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

    #[allow(clippy::too_many_arguments)]
    pub(super) fn execute_pdf_or_whatsit_command(
        &mut self,
        command: tex_command::CurrentCommand,
        cursor: &mut Option<tex_command::CommandDeliveryCursor>,
        origin: OriginId,
        mode: Mode,
        stores: &mut Universe,
        diagnostic_effects: &mut DiagnosticEffects,
        resource_provider: &mut Option<&mut dyn ResourceProvider>,
    ) -> Result<StepOutcome, TypedOperationError> {
        let ResolvedMeaning::Static(Meaning::UnexpandablePrimitive(primitive)) = command.meaning()
        else {
            unreachable!("caller verified PDF/whatsit primitive")
        };

        match primitive {
            UnexpandablePrimitive::PdfXImage => {
                let mut request = self.run_command_scan_consuming(
                    stores,
                    diagnostic_effects,
                    resource_provider,
                    cursor,
                    command,
                    Some(origin),
                    |processor, command| {
                        if processor.int_param(IntParam::PDF_OUTPUT) <= 0 {
                            processor.back_input(command).map_err(command_error)?;
                            return Err(ExecError::PdfExtensionInDviMode("pdfximage"));
                        }
                        processor.scan_pdf_image_request().map_err(command_error)
                    },
                )?;
                self.finish_pdf_ximage(
                    &mut request,
                    stores,
                    resource_provider,
                )?;
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::PdfRefXImage => {
                let object = self.run_command_scan_consuming(
                    stores,
                    diagnostic_effects,
                    resource_provider,
                    cursor,
                    command,
                    Some(origin),
                    |processor, command| {
                        if processor.int_param(IntParam::PDF_OUTPUT) <= 0 {
                            processor.back_input(command).map_err(command_error)?;
                            return Err(ExecError::PdfExtensionInDviMode("pdfrefximage"));
                        }
                        Ok(processor.scan_integer().map_err(command_error)?.value)
                    },
                )?;
                if stores.int_param(IntParam::PDF_OUTPUT) <= 0 {
                    return Err(TypedOperationError::Application(
                        ExecError::PdfExtensionInDviMode("pdfrefximage"),
                    ));
                }
                let image = u32::try_from(object)
                    .ok()
                    .and_then(|raw| tex_state::PdfExternalImageId::new(raw).ok())
                    .and_then(|id| stores.pdf_external_image_record(id))
                    .ok_or(TypedOperationError::Application(
                        ExecError::PdfReferencedObjectNotFound,
                    ))?;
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
                )
                .map_err(TypedOperationError::Application)?;
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::PdfSetRandomSeed => {
                let seed = self.run_command_scan(
                    stores,
                    diagnostic_effects,
                    resource_provider,
                    cursor,
                    Some(&command),
                    Some(origin),
                    |processor| Ok(processor.scan_integer().map_err(command_error)?.value),
                )?;
                stores.world_mut().set_pdf_random_seed(seed.saturating_abs());
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::PdfResetTimer => {
                stores.world_mut().reset_pdf_timer();
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::PdfInterwordSpaceOn
            | UnexpandablePrimitive::PdfInterwordSpaceOff
            | UnexpandablePrimitive::PdfFakeSpace => {
                let (control, name) = match primitive {
                    UnexpandablePrimitive::PdfInterwordSpaceOn => (
                        tex_state::node::PdfAccessibilityControl::InterwordSpaceOn,
                        "pdfinterwordspaceon",
                    ),
                    UnexpandablePrimitive::PdfInterwordSpaceOff => (
                        tex_state::node::PdfAccessibilityControl::InterwordSpaceOff,
                        "pdfinterwordspaceoff",
                    ),
                    UnexpandablePrimitive::PdfFakeSpace => (
                        tex_state::node::PdfAccessibilityControl::FakeSpace,
                        "pdffakespace",
                    ),
                    _ => unreachable!(),
                };
                if stores.int_param(IntParam::PDF_OUTPUT) <= 0 {
                    return Err(TypedOperationError::Application(
                        ExecError::PdfExtensionInDviMode(name),
                    ));
                }
                crate::box_runtime::append_whatsit(
                    &mut self.modes,
                    stores,
                    diagnostic_effects,
                    self.fuel.fuel_mut(),
                    Whatsit::PdfAccessibility(control),
                )
                .map_err(TypedOperationError::Application)?;
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::PdfRunningLinkOn | UnexpandablePrimitive::PdfRunningLinkOff => {
                let enabled = primitive == UnexpandablePrimitive::PdfRunningLinkOn;
                if stores.int_param(IntParam::PDF_OUTPUT) <= 0 {
                    return Err(TypedOperationError::Application(
                        ExecError::PdfExtensionInDviMode(if enabled {
                            "pdfrunninglinkon"
                        } else {
                            "pdfrunninglinkoff"
                        }),
                    ));
                }
                crate::box_runtime::append_whatsit(
                    &mut self.modes,
                    stores,
                    diagnostic_effects,
                    self.fuel.fuel_mut(),
                    Whatsit::PdfRunningLink(enabled),
                )
                .map_err(TypedOperationError::Application)?;
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::PdfSpaceFont => {
                let tokens = self.run_command_scan(
                    stores,
                    diagnostic_effects,
                    resource_provider,
                    cursor,
                    Some(&command),
                    Some(origin),
                    |processor| {
                        Ok(processor
                            .scan_balanced_text(true)
                            .map_err(command_error)?
                            .tokens)
                    },
                )?;
                if stores.int_param(IntParam::PDF_OUTPUT) <= 0 {
                    return Err(TypedOperationError::Application(
                        ExecError::PdfExtensionInDviMode("pdfspacefont"),
                    ));
                }
                let name = pdf_graphics_text(&tokens, stores);
                stores.set_pdf_space_font_name(name);
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::PdfObject => {
                let request = self.run_command_scan_consuming(
                    stores,
                    diagnostic_effects,
                    resource_provider,
                    cursor,
                    command,
                    Some(origin),
                    |processor, command| {
                        if processor.int_param(IntParam::PDF_OUTPUT) <= 0 {
                            processor.back_input(command).map_err(command_error)?;
                            return Err(ExecError::PdfExtensionInDviMode("pdfobj"));
                        }
                        processor.scan_pdf_object_request().map_err(command_error)
                    },
                )?;
                apply_pdf_object_request(&request, stores, false)
                    .map_err(TypedOperationError::Application)?;
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::PdfReferenceObject => {
                let request = self.run_command_scan_consuming(
                    stores,
                    diagnostic_effects,
                    resource_provider,
                    cursor,
                    command,
                    Some(origin),
                    |processor, command| {
                        if processor.int_param(IntParam::PDF_OUTPUT) <= 0 {
                            processor.back_input(command).map_err(command_error)?;
                            return Err(ExecError::PdfExtensionInDviMode("pdfrefobj"));
                        }
                        processor
                            .scan_pdf_reference_object_request()
                            .map_err(command_error)
                    },
                )?;
                if stores.int_param(IntParam::PDF_OUTPUT) <= 0 {
                    return Err(TypedOperationError::Application(
                        ExecError::PdfExtensionInDviMode("pdfrefobj"),
                    ));
                }
                let object = u32::try_from(request.object)
                    .ok()
                    .filter(|object| stores.pdf_raw_object(*object).is_some())
                    .ok_or(TypedOperationError::Application(
                        ExecError::PdfReferencedObjectNotFound,
                    ))?;
                crate::box_runtime::append_whatsit(
                    &mut self.modes,
                    stores,
                    diagnostic_effects,
                    self.fuel.fuel_mut(),
                    Whatsit::PdfReferenceObject { object },
                )
                .map_err(TypedOperationError::Application)?;
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::PdfXForm | UnexpandablePrimitive::PdfRefXForm => {
                let request = self.run_command_scan_consuming(
                    stores,
                    diagnostic_effects,
                    resource_provider,
                    cursor,
                    command,
                    Some(origin),
                    |processor, command| {
                        if processor.int_param(IntParam::PDF_OUTPUT) <= 0 {
                            let name = match primitive {
                                UnexpandablePrimitive::PdfXForm => "pdfxform",
                                UnexpandablePrimitive::PdfRefXForm => "pdfrefxform",
                                _ => unreachable!(),
                            };
                            processor.back_input(command).map_err(command_error)?;
                            return Err(ExecError::PdfExtensionInDviMode(name));
                        }
                        processor
                            .scan_pdf_form_request(primitive)
                            .map_err(command_error)
                    },
                )?;
                let pending = self
                    .apply_pdf_form_request(&request, stores, diagnostic_effects, false)
                    .map_err(TypedOperationError::Application)?;
                debug_assert!(pending.is_none());
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::PdfInfo
            | UnexpandablePrimitive::PdfCatalog
            | UnexpandablePrimitive::PdfNames
            | UnexpandablePrimitive::PdfTrailer
            | UnexpandablePrimitive::PdfTrailerId => {
                let request = self.run_command_scan(
                    stores,
                    diagnostic_effects,
                    resource_provider,
                    cursor,
                    Some(&command),
                    Some(origin),
                    |processor| {
                        processor
                            .scan_pdf_document_fragment_request(primitive)
                            .map_err(command_error)
                    },
                )?;
                if stores.int_param(IntParam::PDF_OUTPUT) <= 0 {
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
                    stores.printer().print_rendered(&format!(
                        "\npdfTeX warning (\\{name}): not allowed in DVI mode (\\pdfoutput <= 0); ignoring it\n"
                    ));
                    return Ok(StepOutcome::done());
                }
                let fragment_tokens = stores
                    .allocate_token_list(&request.text.tokens)
                    .map_err(|_| TypedOperationError::Application(ExecError::PdfObjectCapacity))?;
                stores.append_pdf_document_fragment(request.kind, fragment_tokens);
                if let Some(action) = &request.open_action {
                    let action = allocate_pdf_action(stores, action)
                        .map_err(TypedOperationError::Application)?;
                    if stores.pdf_catalog_open_action().is_some() {
                        return Err(TypedOperationError::Application(
                            ExecError::PdfDuplicateOpenAction,
                        ));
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
                let request = self.run_command_scan_consuming(
                    stores,
                    diagnostic_effects,
                    resource_provider,
                    cursor,
                    command,
                    Some(origin),
                    |processor, command| {
                        if primitive != UnexpandablePrimitive::PdfSavePos
                            && processor.int_param(IntParam::PDF_OUTPUT) <= 0
                        {
                            let name = match primitive {
                                UnexpandablePrimitive::PdfLiteral => "pdfliteral",
                                UnexpandablePrimitive::PdfSetMatrix => "pdfsetmatrix",
                                UnexpandablePrimitive::PdfSave => "pdfsave",
                                UnexpandablePrimitive::PdfRestore => "pdfrestore",
                                UnexpandablePrimitive::PdfColorStack => "pdfcolorstack",
                                UnexpandablePrimitive::PdfSnapRefPoint => "pdfsnaprefpoint",
                                UnexpandablePrimitive::PdfSnapY => "pdfsnapy",
                                UnexpandablePrimitive::PdfSnapYComp => "pdfsnapycomp",
                                _ => unreachable!(),
                            };
                            processor.back_input(command).map_err(command_error)?;
                            return Err(ExecError::PdfExtensionInDviMode(name));
                        }
                        Ok(processor
                            .scan_pdf_graphics_request(primitive)
                            .map_err(command_error)?
                            .expect("graphics primitive has a typed request"))
                    },
                )?;
                apply_pdf_graphics_request(
                    &request,
                    stores,
                    &mut self.modes,
                    &mut self.command,
                    diagnostic_effects,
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
                let request = self.run_command_scan_consuming(
                    stores,
                    diagnostic_effects,
                    resource_provider,
                    cursor,
                    command,
                    Some(origin),
                    |processor, command| {
                        if processor.int_param(IntParam::PDF_OUTPUT) <= 0 {
                            let name = match primitive {
                                UnexpandablePrimitive::PdfAnnot => "pdfannot",
                                UnexpandablePrimitive::PdfStartLink => "pdfstartlink",
                                UnexpandablePrimitive::PdfEndLink => "pdfendlink",
                                UnexpandablePrimitive::PdfOutline => "pdfoutline",
                                UnexpandablePrimitive::PdfDest => "pdfdest",
                                UnexpandablePrimitive::PdfThread => "pdfthread",
                                UnexpandablePrimitive::PdfStartThread => "pdfstartthread",
                                UnexpandablePrimitive::PdfEndThread => "pdfendthread",
                                _ => unreachable!(),
                            };
                            processor.back_input(command).map_err(command_error)?;
                            return Err(ExecError::PdfExtensionInDviMode(name));
                        }
                        if matches!(
                            primitive,
                            UnexpandablePrimitive::PdfStartLink | UnexpandablePrimitive::PdfEndLink
                        ) && matches!(mode, Mode::Vertical | Mode::InternalVertical)
                        {
                            processor.back_input(command).map_err(command_error)?;
                            return Err(ExecError::PdfLinkInVerticalMode(match primitive {
                                UnexpandablePrimitive::PdfStartLink => "pdfstartlink",
                                UnexpandablePrimitive::PdfEndLink => "pdfendlink",
                                _ => unreachable!(),
                            }));
                        }
                        processor
                            .scan_pdf_navigation_request(primitive)
                            .map_err(command_error)
                    },
                )?;
                apply_pdf_navigation_request(
                    &request,
                    stores,
                    &mut self.modes,
                    diagnostic_effects,
                    self.fuel.fuel_mut(),
                )
                .map_err(TypedOperationError::Application)?;
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::PdfFontExpand => {
                let (font, spec) = self.run_command_scan(
                    stores,
                    diagnostic_effects,
                    resource_provider,
                    cursor,
                    Some(&command),
                    Some(origin),
                    |processor| {
                        let font = processor.scan_font_selector().map_err(command_error)?;
                        let _ = processor.scan_optional_equals().map_err(command_error)?;
                        let stretch = processor.scan_integer().map_err(command_error)?.value;
                        let shrink = processor.scan_integer().map_err(command_error)?.value;
                        let step = processor.scan_integer().map_err(command_error)?.value;
                        let auto_expand = processor
                            .scan_keyword("autoexpand")
                            .map_err(command_error)?
                            .value;
                        let spec = tex_typeset::expansion::FontExpansionSpec::new(
                            stretch,
                            shrink,
                            step,
                            auto_expand,
                        )?;
                        Ok((font, spec))
                    },
                )?;
                stores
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
                let scanned = self.run_command_scan_consuming(
                    stores,
                    diagnostic_effects,
                    resource_provider,
                    cursor,
                    command,
                    Some(origin),
                    |processor, command| {
                        let dvi_name = match primitive {
                            UnexpandablePrimitive::PdfFontAttr => Some("pdffontattr"),
                            UnexpandablePrimitive::PdfIncludeChars => Some("pdfincludechars"),
                            UnexpandablePrimitive::PdfMapFile => Some("pdfmapfile"),
                            UnexpandablePrimitive::PdfMapLine => Some("pdfmapline"),
                            _ => None,
                        };
                        if processor.int_param(IntParam::PDF_OUTPUT) <= 0
                            && let Some(name) = dvi_name
                        {
                            processor.back_input(command).map_err(command_error)?;
                            return Err(ExecError::PdfExtensionInDviMode(name));
                        }
                        processor
                            .scan_pdf_font_action(primitive)
                            .map_err(command_error)
                    },
                )?;
                let first = scanned
                    .first
                    .as_deref()
                    .map(|tokens| pdf_graphics_text(tokens, stores));
                match primitive {
                    UnexpandablePrimitive::PdfFontAttr => stores.set_pdf_font_attribute(
                        scanned.font.expect("font attribute scanned a font"),
                        first.expect("font attribute scanned text"),
                    ),
                    UnexpandablePrimitive::PdfIncludeChars => stores.include_pdf_font_chars(
                        scanned.font.expect("include chars scanned a font"),
                        first.expect("include chars scanned text"),
                    ),
                    UnexpandablePrimitive::PdfNoBuiltinToUnicode => stores
                        .disable_pdf_builtin_to_unicode(
                            scanned.font.expect("no builtin ToUnicode scanned a font"),
                        ),
                    UnexpandablePrimitive::PdfGlyphToUnicode => {
                        let glyph = first.expect("glyph mapping scanned a glyph");
                        let unicode = pdf_graphics_text(
                            scanned
                                .second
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
                            let parsed = tex_fonts::PdfFontMapFile::parse(&bytes)
                                .map_err(|error| TypedOperationError::Application(error.into()))?;
                            stores.push_pdf_font_map(tex_state::PdfFontMapOperation::File(parsed));
                        }
                    }
                    UnexpandablePrimitive::PdfMapLine => {
                        let bytes = first.expect("map line scanned text");
                        if bytes.iter().all(u8::is_ascii_whitespace) {
                            stores.push_pdf_font_map(tex_state::PdfFontMapOperation::BlockDefault);
                        } else {
                            let duplicate_count = stores.pdf_font_map_duplicate_names().len();
                            let parsed = tex_fonts::PdfFontMapEntry::parse(&bytes)
                                .map_err(|error| TypedOperationError::Application(error.into()))?;
                            stores.push_pdf_font_map(tex_state::PdfFontMapOperation::Line(parsed));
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
                let (font, character, value) = self.run_command_scan(
                    stores,
                    diagnostic_effects,
                    resource_provider,
                    cursor,
                    Some(&command),
                    Some(origin),
                    |processor| {
                        let font = processor.scan_font_selector().map_err(command_error)?;
                        let character = processor
                            .scan_restricted_integer(RestrictedIntegerClass::CharacterCode)
                            .map_err(command_error)?
                            .value;
                        let character = u8::try_from(character)
                            .expect("pdfTeX character scanner is byte bounded");
                        let _ = processor.scan_optional_equals().map_err(command_error)?;
                        let value = processor.scan_integer().map_err(command_error)?.value;
                        Ok((font, character, value))
                    },
                )?;
                let table = pdf_font_code_table(primitive);
                let record = MutationRecord {
                    target: MutationTarget::Register,
                    key: ObservationValue::Name(format!("{table:?}:{}:{character}", font.raw())),
                    value: ObservationValue::Integer(i64::from(value)),
                    global: true,
                };
                let receipt = AssignmentCommitter::new(stores, diagnostic_effects)
                    .unscoped(Some(record), |stores| {
                        stores.set_pdf_font_code(table, font, character, value)
                    });
                self.retain_assignment_receipt(receipt);
                Ok(StepOutcome::assignment())
            }
            UnexpandablePrimitive::PdfNoLigatures => {
                let font = self.run_command_scan(
                    stores,
                    diagnostic_effects,
                    resource_provider,
                    cursor,
                    Some(&command),
                    Some(origin),
                    |processor| processor.scan_font_selector().map_err(command_error),
                )?;
                let record = MutationRecord {
                    target: MutationTarget::Register,
                    key: ObservationValue::Name("pdf_no_ligatures".into()),
                    value: ObservationValue::Name(font.raw().to_string()),
                    global: true,
                };
                let receipt = AssignmentCommitter::new(stores, diagnostic_effects)
                    .unscoped(Some(record), |stores| {
                        stores.disable_pdf_font_ligatures(font)
                    });
                self.retain_assignment_receipt(receipt);
                Ok(StepOutcome::assignment())
            }
            UnexpandablePrimitive::Immediate => {
                let (extension, trace_changed) = self.run_command_scan_consuming(
                    stores,
                    diagnostic_effects,
                    resource_provider,
                    cursor,
                    command,
                    Some(origin),
                    |processor, command| {
                        let trace_count = processor.command_trace_count();
                        processor.set_command_trace_mode_prefix(Some("no mode".into()));
                        let extension = processor
                            .scan_immediate_extension(
                                processor.int_param(IntParam::PDF_OUTPUT) > 0,
                            )
                            .map_err(command_error)?;
                        if matches!(extension, ImmediateExtension::PdfExtensionInDviMode(_)) {
                            processor.back_input_saved(command).map_err(command_error)?;
                        }
                        Ok((extension, processor.command_trace_count() != trace_count))
                    },
                )?;
                if trace_changed {
                    self.shown_mode = None;
                }
                match extension {
                    ImmediateExtension::Continue => {}
                    ImmediateExtension::PdfExtensionInDviMode(inner) => {
                        let name = match inner {
                            UnexpandablePrimitive::PdfObject => "pdfobj",
                            UnexpandablePrimitive::PdfXForm => "pdfxform",
                            UnexpandablePrimitive::PdfXImage => "pdfximage",
                            _ => unreachable!("only immediate PDF extensions reach this result"),
                        };
                        return Err(TypedOperationError::Application(
                            ExecError::PdfExtensionInDviMode(name),
                        ));
                    }
                    ImmediateExtension::OpenOut { stream, file_name } => {
                        let target = replay_openout_target(file_name.packed());
                        stores.open_output_stream(StreamSlot::new(stream), target.clone().into());
                        self.capabilities
                            .invalidate_input_unavailability_for_output(&target);
                        self.capabilities
                            .invalidate_font_unavailability_for_output(std::path::Path::new(
                                &target,
                            ));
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
                                stream,
                                &target,
                            );
                            write_preframed_immediate_text(stores, diagnostic_effects, sink, text);
                        }
                    }
                    ImmediateExtension::Write { stream, tokens } => {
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
                        let text = write_text(&tokens, stores);
                        let bytes = self
                            .command
                            .profile()
                            .encode_output_text(&text)
                            .expect("write text belongs to the active command character domain");
                        if let Some(sink) = immediate_write_sink(stream, stores) {
                            write_immediate_encoded_text(
                                stores,
                                diagnostic_effects,
                                sink,
                                text,
                                bytes,
                            );
                        }
                    }
                    ImmediateExtension::CloseOut { stream } => {
                        if let Some(stream) = stream.stream_slot() {
                            stores.close_output_stream(stream);
                        }
                    }
                    ImmediateExtension::PdfObject(request) => {
                        if matches!(request, tex_command::PdfObjectRequest::Reserve) {
                            return Err(TypedOperationError::Application(
                                ExecError::PdfImmediateReservedObject,
                            ));
                        }
                        apply_pdf_object_request(&request, stores, true)
                            .map_err(TypedOperationError::Application)?;
                    }
                    ImmediateExtension::PdfForm(request) => {
                        let form = self
                            .apply_pdf_form_request(&request, stores, diagnostic_effects, true)
                            .map_err(TypedOperationError::Application)?
                            .expect("immediate form creation returns a publication record");
                        self.publish_immediate_pdf_form(
                            form,
                            stores,
                            diagnostic_effects,
                            resource_provider,
                        )
                        .map_err(TypedOperationError::Application)?;
                    }
                    ImmediateExtension::PdfImage(mut request) => {
                        self.finish_pdf_ximage(&mut request, stores, resource_provider)?;
                    }
                }
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::OpenOut => {
                let (stream, file_name) = self.run_command_scan(
                    stores,
                    diagnostic_effects,
                    resource_provider,
                    cursor,
                    Some(&command),
                    Some(origin),
                    |processor| {
                        let stream = processor
                            .scan_restricted_integer(RestrictedIntegerClass::FourBit)
                            .map_err(command_error)?
                            .value as u8;
                        let _ = processor.scan_optional_equals().map_err(command_error)?;
                        let file_name = processor.scan_file_name().map_err(command_error)?;
                        Ok((stream, file_name.packed()))
                    },
                )?;
                crate::box_runtime::append_whatsit(
                    &mut self.modes,
                    stores,
                    diagnostic_effects,
                    self.fuel.fuel_mut(),
                    Whatsit::OpenOut {
                        slot: StreamSlot::new(stream),
                        path: file_name,
                    },
                )
                .map_err(TypedOperationError::Application)?;
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::CloseOut => {
                let stream = self.run_command_scan(
                    stores,
                    diagnostic_effects,
                    resource_provider,
                    cursor,
                    Some(&command),
                    Some(origin),
                    |processor| processor.scan_write_stream().map_err(command_error),
                )?;
                crate::box_runtime::append_whatsit(
                    &mut self.modes,
                    stores,
                    diagnostic_effects,
                    self.fuel.fuel_mut(),
                    Whatsit::CloseOut {
                        slot: stream.stream_slot(),
                    },
                )
                .map_err(TypedOperationError::Application)?;
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::Write => {
                let (stream, tokens) = self.run_command_scan(
                    stores,
                    diagnostic_effects,
                    resource_provider,
                    cursor,
                    Some(&command),
                    Some(origin),
                    |processor| {
                        let stream = processor.scan_write_stream().map_err(command_error)?;
                        let tokens = processor
                            .scan_balanced_text(false)
                            .map_err(command_error)?
                            .tokens;
                        Ok((stream, tokens))
                    },
                )?;
                let tokens = stores.allocate_node_token_list(&tokens).map_err(|_| {
                    TypedOperationError::Application(ExecError::MissingToken {
                        context: "deferred write token list",
                    })
                })?;
                crate::box_runtime::append_whatsit(
                    &mut self.modes,
                    stores,
                    diagnostic_effects,
                    self.fuel.fuel_mut(),
                    Whatsit::DeferredWrite {
                        sink: replay_write_sink(stream),
                        tokens,
                    },
                )
                .map_err(TypedOperationError::Application)?;
                Ok(StepOutcome::done())
            }
            UnexpandablePrimitive::Special => {
                let (deferred, tokens) = self.run_command_scan(
                    stores,
                    diagnostic_effects,
                    resource_provider,
                    cursor,
                    Some(&command),
                    Some(origin),
                    |processor| {
                        let (deferred, text) = processor.scan_special().map_err(command_error)?;
                        Ok((deferred, text.tokens))
                    },
                )?;
                let whatsit = if deferred {
                    let tokens = stores.allocate_node_token_list(&tokens).map_err(|_| {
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
                            stores,
                            word.semantic_token(),
                            &mut text,
                        );
                    }
                    Whatsit::Special {
                        class: "dvi".to_owned(),
                        payload: tex_byte_text(&text),
                    }
                };
                crate::box_runtime::append_whatsit(
                    &mut self.modes,
                    stores,
                    diagnostic_effects,
                    self.fuel.fuel_mut(),
                    whatsit,
                )
                .map_err(TypedOperationError::Application)?;
                Ok(StepOutcome::done())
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
        if stores.int_param(IntParam::PDF_OUTPUT) <= 0 {
            return Err(TypedOperationError::Application(
                ExecError::PdfExtensionInDviMode("pdfximage"),
            ));
        }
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
        let dimensions = pdf_image_dimensions(&source, request.width, request.height, request.depth);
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
            .map_err(|_| TypedOperationError::Application(ExecError::PdfObjectCapacity))?;
        Ok(())
    }
}
