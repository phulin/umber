//! Cross-store pdfTeX operations on `Universe`.

use super::*;

impl crate::Universe {
    pub fn initialize_pdf_annotation(
        &mut self,
        object: u32,
        data: crate::PdfAnnotationData,
    ) -> Result<crate::PdfAnnotationRecord, crate::PdfAnnotationInitializeError> {
        let semantic_id = self.token_semantic_id(data.entries.clone());
        self.pdf.initialize_annotation(object, data, semantic_id)
    }

    pub fn create_pdf_annotation(
        &mut self,
        data: crate::PdfAnnotationData,
    ) -> Result<crate::PdfAnnotationRecord, crate::PdfObjectCapacityError> {
        let object = self.pdf.reserve_annotation()?.object();
        self.initialize_pdf_annotation(object, data)
            .map_err(|_| crate::PdfObjectCapacityError)
    }

    pub fn create_pdf_link(
        &mut self,
        dimensions: crate::PdfAnnotationDimensions,
        attributes: TokenListId,
        action: crate::PdfActionSpec,
        nesting_depth: usize,
    ) -> Result<crate::PdfLinkRecord, crate::PdfObjectCapacityError> {
        let attributes_semantic_id = self.token_semantic_id(attributes.clone());
        let action_semantic_id = action.fingerprint(|tokens| self.token_semantic_id(tokens));
        self.pdf.create_link(
            dimensions,
            attributes,
            action,
            attributes_semantic_id,
            action_semantic_id,
            u32::try_from(nesting_depth).unwrap_or(u32::MAX),
        )
    }

    pub fn create_pdf_outline(
        &mut self,
        attributes: TokenListId,
        action: crate::PdfActionSpec,
        count: i32,
        title: TokenListId,
    ) -> Result<crate::PdfOutlineRecord, crate::PdfObjectCapacityError> {
        let semantic_ids = [
            self.token_semantic_id(attributes.clone()),
            action.fingerprint(|tokens| self.token_semantic_id(tokens)),
            self.token_semantic_id(title.clone()),
        ];
        self.pdf
            .create_outline(attributes, action, count, title, semantic_ids)
    }

    pub fn initialize_pdf_raw_object(
        &mut self,
        id: crate::PdfRawObjectId,
        stream: bool,
        stream_attr: Option<TokenListId>,
        file: bool,
        data: TokenListId,
        immediate: bool,
    ) -> Result<(), crate::PdfRawObjectInitializeError> {
        let stream_attr = stream_attr.map(|tokens| self.pdf_token_parameter(tokens));
        let data = self.pdf_token_parameter(data);
        self.pdf.initialize_raw_object(
            id,
            crate::PdfRawObjectData::new(stream, stream_attr, file, data),
            immediate,
        )
    }

    pub fn set_pdf_font_attribute(&mut self, font: crate::ids::FontId, bytes: Vec<u8>) {
        self.validate_font_root(font)
            .expect("PDF font attribute retains a live admitted font");
        self.pdf.set_font_attribute(font, bytes);
    }

    pub fn include_pdf_font_chars(&mut self, font: crate::ids::FontId, chars: Vec<u8>) {
        self.validate_font_root(font)
            .expect("PDF character inclusion retains a live admitted font");
        self.pdf.include_font_chars(font, chars);
    }

    pub fn disable_pdf_builtin_to_unicode(&mut self, font: crate::ids::FontId) {
        self.validate_font_root(font)
            .expect("PDF font configuration retains a live admitted font");
        self.pdf.disable_builtin_to_unicode(font);
    }

    pub fn ensure_pdf_font_resource(
        &mut self,
        font: crate::ids::FontId,
    ) -> Result<crate::PdfFontResourceRecord, crate::PdfObjectCapacityError> {
        self.validate_font_root(font)
            .map_err(|_| crate::PdfObjectCapacityError)?;
        let recipe = self.fonts.artifact_recipe(font);
        let identity = tex_fonts::PdfFontResourceIdentity::new(
            recipe.tfm_content_hash,
            &recipe.name,
            recipe.opentype.map(|opentype| opentype.program_identity),
        );
        self.pdf
            .ensure_font_resource(font, recipe.semantic_identity, identity)
    }

    pub fn initialize_pdf_form(
        &mut self,
        identity: (u32, u32),
        box_list: PageListId,
        dimensions: (Scaled, Scaled, Scaled),
        attr: Option<TokenListId>,
        resources: Option<TokenListId>,
        immediate: bool,
    ) -> Result<crate::PdfFormRecord, crate::PdfObjectCapacityError> {
        let semantic_id = page_list_semantic_id(self, &box_list);
        let attr = attr.map(|tokens| self.pdf_token_parameter(tokens));
        let resources = resources.map(|tokens| self.pdf_token_parameter(tokens));
        let record = self.pdf.initialize_form(
            identity,
            semantic_id,
            dimensions,
            (attr, resources),
            immediate,
        )?;
        self.durable_forms.insert(record.object(), box_list);
        Ok(record)
    }

    pub fn copy_pdf_form_to_page(&mut self, object: u32) -> Option<PageListId> {
        self.durable_forms.copy_to_page(object)
    }

    pub fn append_pdf_document_fragment(
        &mut self,
        kind: crate::PdfDocumentFragmentKind,
        tokens: TokenListId,
    ) {
        let parameter = self.pdf_token_parameter(tokens);
        self.pdf.append_document_fragment(kind, parameter);
    }

    pub fn set_pdf_catalog_open_action_with_targets(
        &mut self,
        action: crate::PdfActionSpec,
        destination: Option<crate::PdfDestinationIdentity>,
        structure: Option<crate::PdfDestinationIdentity>,
        thread: Option<crate::PdfDestinationIdentity>,
    ) -> Result<crate::PdfActionRecord, crate::PdfObjectCapacityError> {
        let fingerprint = action.fingerprint(|tokens| self.token_semantic_id(tokens));
        self.pdf.set_catalog_open_action(
            action,
            fingerprint,
            destination,
            structure,
            thread,
        )
    }

    fn token_semantic_id(&self, tokens: TokenListId) -> crate::state_hash::StateHashFragment {
        let words = self.token_list(tokens);
        crate::state_hash::StateHashFragment::from_exact_builder(0x7064_665f_746f_6b70, |hasher| {
            hasher.usize(words.len());
            for word in words {
                hasher.u32(word.raw());
            }
        })
    }

    /// Resolves the complete terminal PDF ledger while this generation is
    /// admitted. The result owns every token spelling, resource payload, and
    /// font identity needed after the generation is retired.
    pub fn detach_pdf_completion(
        &self,
    ) -> Result<crate::DetachedPdfCompletion, crate::PdfCompletionError> {
        let pages_entries = self
            .token_parameter(crate::env::banks::TokParam::PDF_PAGES_ATTR)
            .ok()
            .flatten()
            .map(|tokens| self.pdf_completion_token_bytes(tokens))
            .unwrap_or_default();
        let scalars = crate::pdf::completion::PdfCompletionScalars {
            engine_font_identities: self
                .font_artifact_recipes()
                .into_iter()
                .map(|recipe| recipe.semantic_identity)
                .collect(),
            font_configuration: self.pdf_font_configuration(),
            pages_entries,
            include_info_dictionary: self.int_param(IntParam::PDF_OMIT_INFO_DICT) == 0,
            include_dates: self.int_param(IntParam::PDF_INFO_OMIT_DATE) == 0,
            suppress_ptex_info: self.int_param(IntParam::PDF_SUPPRESS_PTEX_INFO),
            ptex_use_underscore: self.int_param(IntParam::PDF_PTEX_USE_UNDERSCORE) > 0,
            form_omit_procset: self.int_param(IntParam::PDF_OMIT_PROCSET),
            suppress_page_group_warning: self.int_param(IntParam::PDF_SUPPRESS_WARNING_PAGE_GROUP)
                != 0,
            clock: self.world.job_clock(),
        };
        crate::pdf::completion::detach(
            &self.pdf,
            scalars,
            |tokens| Ok(self.pdf_completion_token_bytes(tokens)),
            |font| self.fonts.artifact_recipe(font),
            |font, code| self.fonts.get(font).metrics().character(code),
            |font, number| self.font_parameter(font, number),
            |hash| {
                self.world
                    .read_artifact(hash)
                    .map_err(|error| error.to_string())
            },
        )
    }

    fn pdf_completion_token_bytes(&self, tokens: TokenListId) -> Vec<u8> {
        let mut text = String::new();
        for word in self.token_list(tokens) {
            self.append_token_string_text(word.semantic_token(), &mut text);
        }
        text.into_bytes()
    }

    /// Applies a color-stack whatsit through its typed shipout coordinate.
    /// The source bytes remain in their semantic arena; `PdfState` allocates
    /// only the runtime value and detached emission that genuinely escape.
    pub fn apply_shipout_pdf_color_stack(
        &mut self,
        source: crate::ShipoutNodeSource,
        id: u32,
        target: crate::PdfColorStackTarget,
    ) -> Result<crate::PdfColorStackEmission, crate::PdfColorStackApplyError> {
        fn action<List, Glue, Tokens>(
            node: crate::NodeView<'_, List, Glue, Tokens>,
            expected_id: u32,
        ) -> crate::PdfColorStackAction {
            let crate::NodeView::Whatsit(crate::node::Whatsit::PdfColorStack { id, action }) = node
            else {
                panic!("shipout color source is not a color-stack whatsit")
            };
            assert_eq!(id, expected_id, "shipout color source id changed");
            action
        }

        match source.list {
            crate::ShipoutListId::Page(list) => {
                let action = action(
                    self.page_node_list(&list)
                        .expect("page shipout color row is live")
                        .get(source.index)
                        .expect("page shipout color index is live"),
                    id,
                );
                self.pdf.apply_color_stack(id, target, &action)
            }
            crate::ShipoutListId::Scratch(list) => {
                let action = action(
                    crate::NodeView::from(
                        self.shipout_scratch
                            .get(list)
                            .and_then(|nodes| nodes.get(source.index))
                            .expect("scratch shipout color source is live"),
                    ),
                    id,
                );
                self.pdf.apply_color_stack(id, target, &action)
            }
        }
    }
}
