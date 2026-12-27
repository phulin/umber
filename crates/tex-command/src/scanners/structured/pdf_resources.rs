use super::*;

impl<G> CommandProcessor<'_, '_, G> {
    /// Scans pdfTeX's raw-object, form, and document-fragment extensions.
    ///
    /// This is the command boundary corresponding to pdftex.web's extension
    /// cases: `scan_keyword` and expanded `scan_pdf_ext_toks` are complete
    /// before the executor mutates its PDF ledger or mode list.
    pub fn scan_pdf_object_request(&mut self) -> Result<PdfObjectRequest, CommandError> {
        if self.scan_keyword("reserveobjnum")?.value {
            return Ok(PdfObjectRequest::Reserve);
        }
        let use_object = if self.scan_keyword("useobjnum")?.value {
            Some(self.scan_integer()?.value)
        } else {
            None
        };
        let stream = self.scan_keyword("stream")?.value;
        let stream_attr = if stream && self.scan_keyword("attr")?.value {
            Some(self.scan_balanced_text(true)?)
        } else {
            None
        };
        let file = self.scan_keyword("file")?.value;
        let data = self.scan_balanced_text(true)?;
        Ok(PdfObjectRequest::Define {
            use_object,
            stream,
            stream_attr,
            file,
            data,
        })
    }

    pub fn scan_pdf_form_request(
        &mut self,
        primitive: UnexpandablePrimitive,
    ) -> Result<PdfFormRequest, CommandError> {
        if primitive == UnexpandablePrimitive::PdfRefXForm {
            return Ok(PdfFormRequest::Reference {
                object: self.scan_integer()?.value,
            });
        }
        let attr = if self.scan_keyword("attr")?.value {
            Some(self.scan_balanced_text(true)?)
        } else {
            None
        };
        let resources = if self.scan_keyword("resources")?.value {
            Some(self.scan_balanced_text(true)?)
        } else {
            None
        };
        let box_register = self.scan_extended_register_index()?;
        Ok(PdfFormRequest::Create {
            attr,
            resources,
            box_register,
        })
    }

    pub fn scan_pdf_reference_object_request(
        &mut self,
    ) -> Result<PdfReferenceObjectRequest, CommandError> {
        Ok(PdfReferenceObjectRequest {
            object: self.scan_integer()?.value,
        })
    }

    pub fn scan_pdf_font_action(
        &mut self,
        primitive: UnexpandablePrimitive,
    ) -> Result<ScannedPdfFontAction, CommandError> {
        let needs_font = matches!(
            primitive,
            UnexpandablePrimitive::PdfFontAttr
                | UnexpandablePrimitive::PdfIncludeChars
                | UnexpandablePrimitive::PdfNoBuiltinToUnicode
        );
        let font = if needs_font {
            Some(self.scan_font_selector()?)
        } else {
            None
        };
        if primitive == UnexpandablePrimitive::PdfNoBuiltinToUnicode {
            return Ok(ScannedPdfFontAction {
                font,
                first: None,
                second: None,
            });
        }
        let first = self.scan_balanced_text(true)?.tokens;
        let second = if primitive == UnexpandablePrimitive::PdfGlyphToUnicode {
            Some(self.scan_balanced_text(true)?.tokens)
        } else {
            None
        };
        Ok(ScannedPdfFontAction {
            font,
            first: Some(first),
            second,
        })
    }

    pub fn scan_pdf_document_fragment_request(
        &mut self,
        primitive: UnexpandablePrimitive,
    ) -> Result<PdfDocumentFragmentRequest, CommandError> {
        use tex_state::PdfDocumentFragmentKind as Kind;
        let kind = match primitive {
            UnexpandablePrimitive::PdfInfo => Kind::Info,
            UnexpandablePrimitive::PdfCatalog => Kind::Catalog,
            UnexpandablePrimitive::PdfNames => Kind::Names,
            UnexpandablePrimitive::PdfTrailer => Kind::Trailer,
            UnexpandablePrimitive::PdfTrailerId => Kind::TrailerId,
            _ => return Err(CommandError::input_invariant()),
        };
        let text = self.scan_pdf_navigation_text()?;
        let open_action = if kind == Kind::Catalog && self.scan_keyword("openaction")?.value {
            Some(self.scan_pdf_action()?)
        } else {
            None
        };
        Ok(PdfDocumentFragmentRequest {
            kind,
            text,
            open_action,
        })
    }
}
