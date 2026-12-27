use super::*;

impl<G> CommandProcessor<'_, '_, G> {
    /// Scans the unexpandable pdfTeX graphics whatsit family.
    ///
    /// This follows pdftex.web's `pdfliteral` through `pdfsnapycomp` scanners:
    /// `shipout` is recognized before the literal mode, immediate literals
    /// and setters expand their balanced text now, and a shipout literal
    /// retains its unexpanded token list for traversal-time expansion.
    pub fn scan_pdf_graphics_request(
        &mut self,
        primitive: UnexpandablePrimitive,
    ) -> Result<Option<PdfGraphicsRequest>, CommandError> {
        use PdfColorStackActionRequest as Action;
        use PdfGraphicsRequest as Request;

        let request = match primitive {
            UnexpandablePrimitive::PdfLiteral => {
                let deferred = self.scan_keyword("shipout")?.value;
                let mode = if self.scan_keyword("direct")?.value {
                    tex_state::node::PdfLiteralMode::Direct
                } else if self.scan_keyword("page")?.value {
                    tex_state::node::PdfLiteralMode::Page
                } else {
                    tex_state::node::PdfLiteralMode::Origin
                };
                let text = self.scan_balanced_text(!deferred)?;
                Request::Literal {
                    mode,
                    deferred,
                    text,
                }
            }
            UnexpandablePrimitive::PdfSetMatrix => Request::SetMatrix {
                text: self.scan_balanced_text(true)?,
            },
            UnexpandablePrimitive::PdfSave => Request::Save,
            UnexpandablePrimitive::PdfRestore => Request::Restore,
            UnexpandablePrimitive::PdfColorStack => {
                let id = self.scan_integer()?.value;
                let action = if self.scan_keyword("set")?.value {
                    Some(Action::Set(self.scan_balanced_text(true)?))
                } else if self.scan_keyword("push")?.value {
                    Some(Action::Push(self.scan_balanced_text(true)?))
                } else if self.scan_keyword("pop")?.value {
                    Some(Action::Pop)
                } else if self.scan_keyword("current")?.value {
                    Some(Action::Current)
                } else {
                    None
                };
                Request::ColorStack { id, action }
            }
            UnexpandablePrimitive::PdfSavePos => Request::SavePosition,
            UnexpandablePrimitive::PdfSnapRefPoint => Request::SnapReferencePoint,
            UnexpandablePrimitive::PdfSnapY => Request::SnapY {
                glue: self.scan_glue(false)?.value,
            },
            UnexpandablePrimitive::PdfSnapYComp => Request::SnapYComp {
                ratio: self.scan_integer()?.value.clamp(0, 1000) as u16,
            },
            _ => return Ok(None),
        };
        Ok(Some(request))
    }
}
