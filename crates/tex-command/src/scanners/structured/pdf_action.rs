use super::*;

impl<G> CommandProcessor<'_, '_, G> {
    fn scan_pdf_action_owned_text(&mut self) -> Result<ScannedBalancedText, CommandError> {
        self.scan_balanced_text(true)
    }

    pub(super) fn scan_pdf_action(&mut self) -> Result<PdfActionSpec, CommandError> {
        use tex_state::PdfActionWindow;

        if self.scan_keyword("user")?.value {
            let text = self.scan_pdf_action_owned_text()?;
            return Ok(PdfActionSpec::User(text.tokens));
        }

        let goto = if self.scan_keyword("goto")?.value {
            true
        } else if self.scan_keyword("thread")?.value {
            false
        } else {
            return Err(CommandError::PdfNavigation(
                "pdfTeX error (ext1): action type missing",
            ));
        };

        let file = if self.scan_keyword("file")?.value {
            Some(self.scan_pdf_action_owned_text()?.tokens)
        } else {
            None
        };

        let structure = if self.scan_keyword("struct")?.value {
            if !goto {
                return Err(CommandError::PdfNavigation(
                    "pdfTeX error (ext1): only GoTo action can be used with `struct'",
                ));
            }
            Some(if file.is_some() {
                PdfActionIdentifier::Raw(self.scan_pdf_action_owned_text()?.tokens)
            } else if self.scan_keyword("name")?.value {
                PdfActionIdentifier::Name(self.scan_pdf_action_owned_text()?.tokens)
            } else if self.scan_keyword("num")?.value {
                let value = self.scan_integer()?.value;
                PdfActionIdentifier::Number(Self::finish_pdf_positive(
                    value,
                    "struct identifier",
                    false,
                )?)
            } else {
                return Err(CommandError::PdfNavigation(
                    "pdfTeX error (ext1): identifier type missing",
                ));
            })
        } else {
            None
        };

        let target = if self.scan_keyword("page")?.value {
            if !goto {
                return Err(CommandError::PdfNavigation(
                    "pdfTeX error (ext1): only GoTo action can be used with `page'",
                ));
            }
            let number =
                Self::finish_pdf_positive(self.scan_integer()?.value, "page number", false)?;
            let view = self.scan_pdf_action_owned_text()?.tokens;
            PdfActionTarget::Page { number, view }
        } else if self.scan_keyword("name")?.value {
            let name = self.scan_pdf_action_owned_text()?.tokens;
            PdfActionTarget::Destination(PdfActionIdentifier::Name(name))
        } else if self.scan_keyword("num")?.value {
            if goto && file.is_some() {
                return Err(CommandError::PdfNavigation(
                    "pdfTeX error (ext1): `goto' option cannot be used with both `file' and `num'",
                ));
            }
            let value =
                Self::finish_pdf_positive(self.scan_integer()?.value, "num identifier", false)?;
            PdfActionTarget::Destination(PdfActionIdentifier::Number(value))
        } else {
            return Err(CommandError::PdfNavigation(
                "pdfTeX error (ext1): identifier type missing",
            ));
        };

        let window = if self.scan_keyword("newwindow")?.value {
            PdfActionWindow::New
        } else if self.scan_keyword("nonewwindow")?.value {
            PdfActionWindow::Same
        } else {
            PdfActionWindow::Unspecified
        };

        if window != PdfActionWindow::Unspecified && (!goto || file.is_none()) {
            return Err(CommandError::PdfNavigation(
                "pdfTeX error (ext1): `newwindow'/`nonewwindow' must be used with `goto' and `file' option",
            ));
        }

        let action = PdfActionDestination {
            file,
            structure,
            target,
            window,
        };
        Ok(if goto {
            PdfActionSpec::GoTo(action)
        } else {
            PdfActionSpec::Thread(action)
        })
    }
}
