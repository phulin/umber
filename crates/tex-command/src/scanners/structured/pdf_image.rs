use super::*;

impl<G> CommandProcessor<'_, '_, G> {
    /// Scans pdfTeX's `scan_image` request prefix.
    ///
    /// The ordering follows pdfTeX 1.40.29's `scan_image`: a repeated rule
    /// specification, optional `attr` general text, mutually exclusive
    /// `named` expanded general text or `page` integer, optional `colorspace`
    /// integer, then one page-box selector and the filename operand. The
    /// filename uses TeX82 §§511–520's expanded
    /// filename scanner, so braces are optional, quotes protect spaces, and
    /// the first unquoted space or noncharacter remains the request boundary.
    /// Resource acquisition is expressly outside this scanner.
    pub fn scan_pdf_image_request(&mut self) -> Result<PdfImageRequest, CommandError> {
        let dimensions = self.scan_alt_rule_dimensions()?;
        let attr = if self.scan_keyword("attr")?.value {
            Some(self.scan_pdf_navigation_text()?.tokens)
        } else {
            None
        };
        let page = if self.scan_keyword("named")?.value {
            let tokens = self.scan_pdf_navigation_text()?.tokens;
            let semantic = self
                .command
                .attempt
                .arena()
                .token_words(tokens)
                .map_err(|_| CommandError::input_invariant())?
                .iter()
                .map(|word| word.semantic_token())
                .collect::<Vec<_>>();
            PdfImagePageSelection::Named(
                crate::processor::expand_render::token_slice_string_text(self.state, &semantic)
                    .into_bytes(),
            )
        } else if self.scan_keyword("page")?.value {
            PdfImagePageSelection::Number(self.scan_integer()?.value)
        } else {
            PdfImagePageSelection::Number(1)
        };
        let color_space_object = if self.scan_keyword("colorspace")?.value {
            self.scan_integer()?.value
        } else {
            0
        };
        let mut page_box = None;
        for (keyword, selected) in [
            ("mediabox", PdfImagePageBox::Media),
            ("cropbox", PdfImagePageBox::Crop),
            ("bleedbox", PdfImagePageBox::Bleed),
            ("trimbox", PdfImagePageBox::Trim),
            ("artbox", PdfImagePageBox::Art),
        ] {
            if self.scan_keyword(keyword)?.value {
                page_box = Some(selected);
                break;
            }
        }
        let name = self.scan_file_name()?.packed();
        Ok(PdfImageRequest {
            name,
            width: dimensions.width,
            height: dimensions.height,
            depth: dimensions.depth,
            page,
            color_space_object,
            page_box_explicit: page_box.is_some(),
            page_box: page_box.unwrap_or(PdfImagePageBox::Crop),
            resolution: 0,
            attr,
        })
    }
}
