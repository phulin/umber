use super::*;

impl<G> CommandProcessor<'_, '_, G> {
    pub(super) fn scan_pdf_navigation_text(&mut self) -> Result<ScannedBalancedText, CommandError> {
        self.scan_balanced_text(true)
    }

    pub(super) fn scan_alt_rule_dimensions(
        &mut self,
    ) -> Result<tex_state::PdfAnnotationDimensions, CommandError> {
        let mut dimensions = tex_state::PdfAnnotationDimensions::RUNNING;
        loop {
            if self.scan_keyword("width")?.value {
                dimensions.width = Some(self.scan_dimension()?.value);
            } else if self.scan_keyword("height")?.value {
                dimensions.height = Some(self.scan_dimension()?.value);
            } else if self.scan_keyword("depth")?.value {
                dimensions.depth = Some(self.scan_dimension()?.value);
            } else {
                return Ok(dimensions);
            }
        }
    }

    fn scan_optional_pdf_attributes(
        &mut self,
    ) -> Result<Option<ScannedBalancedText>, CommandError> {
        if self.scan_keyword("attr")?.value {
            Ok(Some(self.scan_pdf_navigation_text()?))
        } else {
            Ok(None)
        }
    }

    fn scan_pdf_thread_identifier_owned(
        &mut self,
        primitive: UnexpandablePrimitive,
        dimensions: tex_state::PdfAnnotationDimensions,
        attributes: Option<ScannedBalancedText>,
    ) -> Result<PdfNavigationRequest, CommandError> {
        let identifier = if self.scan_keyword("name")?.value {
            let text = self.scan_pdf_navigation_text()?;
            PdfActionIdentifier::Name(text.tokens)
        } else if self.scan_keyword("num")?.value {
            let value = self.scan_integer()?.value;
            PdfActionIdentifier::Number(Self::finish_pdf_positive(
                value,
                "thread identifier",
                true,
            )?)
        } else {
            return Err(CommandError::PdfNavigation(
                "pdfTeX error (ext4): thread identifier type missing",
            ));
        };
        Ok(PdfNavigationRequest::Thread(PdfThreadRequest {
            dimensions,
            attributes,
            identifier,
            running: primitive == UnexpandablePrimitive::PdfStartThread,
        }))
    }

    /// Scans the pdfTeX annotation/link/destination/thread family (pdftex.web
    /// 34847--35208). `scan_alt_rule` deliberately resets all dimensions on
    /// each invocation and accepts repeated fields, with the last one winning.
    pub fn scan_pdf_navigation_request(
        &mut self,
        primitive: UnexpandablePrimitive,
    ) -> Result<PdfNavigationRequest, CommandError> {
        use PdfNavigationRequest as Request;
        use tex_state::node::PdfDestinationKind as Kind;

        match primitive {
            UnexpandablePrimitive::PdfAnnot => {
                if self.scan_keyword("reserveobjnum")?.value {
                    return Ok(Request::Annotation(PdfAnnotationRequest::Reserve));
                }
                let use_object = if self.scan_keyword("useobjnum")?.value {
                    Some(self.scan_integer()?.value)
                } else {
                    None
                };
                let dimensions = self.scan_alt_rule_dimensions()?;
                let entries = self.scan_pdf_navigation_text()?;
                Ok(Request::Annotation(PdfAnnotationRequest::Define {
                    use_object,
                    dimensions,
                    entries,
                }))
            }
            UnexpandablePrimitive::PdfStartLink => {
                let dimensions = self.scan_alt_rule_dimensions()?;
                let attributes = self.scan_optional_pdf_attributes()?;
                let action = self.scan_pdf_action()?;
                Ok(Request::StartLink(PdfStartLinkRequest {
                    dimensions,
                    attributes,
                    action,
                }))
            }
            UnexpandablePrimitive::PdfOutline => {
                let attributes = self.scan_optional_pdf_attributes()?;
                let action = self.scan_pdf_action()?;
                let count = if self.scan_keyword("count")?.value {
                    self.scan_integer()?.value
                } else {
                    0
                };
                let title = self.scan_pdf_navigation_text()?;
                Ok(Request::Outline(PdfOutlineRequest {
                    attributes,
                    action,
                    count,
                    title,
                }))
            }
            UnexpandablePrimitive::PdfThread | UnexpandablePrimitive::PdfStartThread => {
                let dimensions = self.scan_alt_rule_dimensions()?;
                let attributes = self.scan_optional_pdf_attributes()?;
                self.scan_pdf_thread_identifier_owned(primitive, dimensions, attributes)
            }
            UnexpandablePrimitive::PdfDest => {
                let structure = if self.scan_keyword("struct")?.value {
                    Some(Self::finish_pdf_positive(
                        self.scan_integer()?.value,
                        "struct identifier",
                        false,
                    )?)
                } else {
                    None
                };
                let identifier = if self.scan_keyword("name")?.value {
                    PdfActionIdentifier::Name(self.scan_pdf_navigation_text()?.tokens)
                } else if self.scan_keyword("num")?.value {
                    PdfActionIdentifier::Number(Self::finish_pdf_positive(
                        self.scan_integer()?.value,
                        "destination identifier",
                        true,
                    )?)
                } else {
                    return Err(CommandError::PdfNavigation(
                        "pdfTeX error (ext1): identifier type missing",
                    ));
                };
                let kind = if self.scan_keyword("xyz")?.value {
                    let zoom = if self.scan_keyword("zoom")?.value {
                        let zoom = self.scan_integer()?.value;
                        if zoom > 1_073_741_823 {
                            return Err(CommandError::PdfNavigation(
                                "pdfTeX error (ext1): number too big",
                            ));
                        }
                        Some(zoom)
                    } else {
                        None
                    };
                    Kind::Xyz { zoom }
                } else if self.scan_keyword("fitbh")?.value {
                    Kind::FitBoundingBoxHorizontal
                } else if self.scan_keyword("fitbv")?.value {
                    Kind::FitBoundingBoxVertical
                } else if self.scan_keyword("fitb")?.value {
                    Kind::FitBoundingBox
                } else if self.scan_keyword("fith")?.value {
                    Kind::FitHorizontal
                } else if self.scan_keyword("fitv")?.value {
                    Kind::FitVertical
                } else if self.scan_keyword("fitr")?.value {
                    Kind::FitRectangle(self.scan_alt_rule_dimensions()?)
                } else if self.scan_keyword("fit")?.value {
                    Kind::Fit
                } else {
                    return Err(CommandError::PdfNavigation(
                        "pdfTeX error (ext1): destination type missing",
                    ));
                };
                Ok(Request::Destination(PdfDestinationRequest {
                    structure,
                    identifier,
                    kind,
                }))
            }
            UnexpandablePrimitive::PdfEndLink => Ok(Request::EndLink),
            UnexpandablePrimitive::PdfEndThread => Ok(Request::EndThread),
            _ => Err(CommandError::input_invariant()),
        }
    }

    pub(super) fn finish_pdf_positive(
        value: i32,
        kind: &'static str,
        bounded_by_halfword: bool,
    ) -> Result<u32, CommandError> {
        if value <= 0 {
            return Err(CommandError::PdfNavigation(match kind {
                "struct identifier" => "pdfTeX error (ext1): struct identifier must be positive",
                "page number" => "pdfTeX error (ext1): page number must be positive",
                _ => "pdfTeX error (ext1): num identifier must be positive",
            }));
        }
        if bounded_by_halfword && value > 1_073_741_823 {
            return Err(CommandError::PdfNavigation(
                "pdfTeX error (ext1): number too big",
            ));
        }
        Ok(value as u32)
    }
}
