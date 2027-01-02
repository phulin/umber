//! pdfTeX immutable-file enquiry expansion primitives.

use tex_state::token::OriginId;

use crate::cmd::CommandError;

use super::CommandProcessor;
use super::expand_render::format_pdf_date;

impl CommandProcessor<'_> {
    /// pdftex.web §1590's `pdf_file_dump_code` conversion.
    ///
    /// The filename is scanned before the immutable input capability is
    /// consulted. An absent capability retains the corrected range and typed
    /// request, so the host retry neither repeats diagnostics nor rescans the
    /// consumed operands.
    pub(super) fn expand_pdf_file_dump(&mut self, opener: OriginId) -> Result<(), CommandError> {
        let mut offset = 0;
        if self.scan_keyword("offset")?.value {
            offset = self.scan_integer()?.value;
            if offset < 0 {
                self.pdftex_file_range_diagnostic("offset", offset);
                offset = 0;
            }
        }
        let mut length = 0;
        if self.scan_keyword("length")?.value {
            length = self.scan_integer()?.value;
            if length < 0 {
                self.pdftex_file_range_diagnostic("length", length);
                length = 0;
            }
        }
        let tokens = self.scan_balanced_text(true)?.tokens;
        let name = self
            .token_word_slice_bytes(&tokens)
            .into_iter()
            .map(char::from)
            .collect::<String>();
        let request =
            crate::cmd::FileEnquiryRequest::new(name, crate::cmd::FileEnquiryIntent::Dump);
        let Some(source) = self.resolve_input_probe(&request)? else {
            return Ok(());
        };
        let start = usize::try_from(offset).expect("recovered file offset is nonnegative");
        let bytes = source.source().bytes();
        if start >= bytes.len() || length == 0 {
            return Ok(());
        }
        let end = start
            .saturating_add(usize::try_from(length).expect("recovered dump length is nonnegative"))
            .min(bytes.len());
        let mut rendered = String::with_capacity((end - start) * 2);
        for byte in &bytes[start..end] {
            use std::fmt::Write as _;
            write!(rendered, "{byte:02X}").expect("writing to a String cannot fail");
        }
        self.push_rendered_text(&rendered, opener);
        Ok(())
    }

    /// pdftex.web §1590's `pdf_file_size_code` conversion.
    pub(super) fn expand_pdf_file_size(&mut self, opener: OriginId) -> Result<(), CommandError> {
        let tokens = self.scan_balanced_text(true)?.tokens;
        let name = self
            .token_word_slice_bytes(&tokens)
            .into_iter()
            .map(char::from)
            .collect::<String>();
        let request =
            crate::cmd::FileEnquiryRequest::new(name, crate::cmd::FileEnquiryIntent::Size);
        let Some(source) = self.resolve_input_probe(&request)? else {
            return Ok(());
        };
        self.push_rendered_text(&source.source().bytes().len().to_string(), opener);
        Ok(())
    }

    /// pdftex.web §1590's `pdf_file_mod_date_code` conversion.
    pub(super) fn expand_pdf_file_modification_date(
        &mut self,
        opener: OriginId,
    ) -> Result<(), CommandError> {
        let request = crate::cmd::FileEnquiryRequest::new(
            self.scan_pdf_file_name()?,
            crate::cmd::FileEnquiryIntent::ModificationDate,
        );
        let Some(resource) = self.resolve_input_probe(&request)? else {
            return Ok(());
        };
        if let Some(date) = resource.modification_date() {
            self.push_rendered_text(
                &format_pdf_date(date.clock, date.utc_offset_minutes),
                opener,
            );
        }
        Ok(())
    }

    /// pdftex.web §1590's string/file MD5 conversion.
    pub(super) fn expand_pdf_md_five_sum(&mut self, opener: OriginId) -> Result<(), CommandError> {
        use md5::{Digest, Md5};
        let file = self.scan_keyword("file")?.value;
        let tokens = self.scan_balanced_text(true)?.tokens;
        let mut bytes = self.token_word_slice_bytes(&tokens);
        if file {
            let name = bytes.iter().copied().map(char::from).collect::<String>();
            let request =
                crate::cmd::FileEnquiryRequest::new(name, crate::cmd::FileEnquiryIntent::MdFiveSum);
            let Some(resource) = self.resolve_input_probe(&request)? else {
                return Ok(());
            };
            bytes = resource.source().bytes().to_vec();
        }
        let digest = Md5::digest(bytes);
        let rendered = digest
            .iter()
            .map(|byte| format!("{byte:02X}"))
            .collect::<String>();
        self.push_rendered_text(&rendered, opener);
        Ok(())
    }

    fn scan_pdf_file_name(&mut self) -> Result<String, CommandError> {
        let tokens = self.scan_balanced_text(true)?.tokens;
        Ok(self
            .token_word_slice_bytes(&tokens)
            .into_iter()
            .map(char::from)
            .collect())
    }

    fn resolve_input_probe(
        &mut self,
        request: &crate::cmd::FileEnquiryRequest,
    ) -> Result<Option<crate::cmd::FileEnquiryResource>, CommandError> {
        loop {
            let mut provider_fulfillment = None;
            let mut provider_settled = false;
            if self
                .capabilities
                .input_probe_resource(&request.name)
                .is_none()
                && !self.capabilities.input_probe_is_unavailable(&request.name)
            {
                let need = crate::cmd::ResourceNeed::InputProbe {
                    request: request.clone(),
                };
                match self.resolve_and_install_resource(&need, false)? {
                    Some(crate::cmd::ResourceInstallOutcome::Fulfilled(fulfillment)) => {
                        provider_settled = true;
                        provider_fulfillment = Some(fulfillment);
                    }
                    Some(crate::cmd::ResourceInstallOutcome::Unavailable) => {
                        provider_settled = true;
                    }
                    Some(crate::cmd::ResourceInstallOutcome::Declined) => {
                        return Err(CommandError::MissingInputProbe(request.clone()));
                    }
                    None => {}
                    Some(crate::cmd::ResourceInstallOutcome::Failed(_)) => {
                        unreachable!("failed provider outcomes are returned as errors")
                    }
                }
            }

            if let Some(crate::cmd::ResourceFulfillment::InputProbe { resource, .. }) =
                provider_fulfillment
            {
                return Ok(Some(resource));
            }

            let Some(retained) = self.capabilities.input_probe_resource(&request.name) else {
                if self.capabilities.input_probe_is_unavailable(&request.name) {
                    if !provider_settled {
                        self.record_input_probe_dependencies(&request.name)?;
                    }
                    return Ok(None);
                }
                return Err(CommandError::MissingInputProbe(request.clone()));
            };
            let actual = self
                .state
                .with_input_read_state(|input| retained.actual_use(input))
                .map_err(|_| CommandError::input_invariant())?;
            let Some(actual) = actual else {
                self.capabilities
                    .invalidate_input_probe_resource(&request.name);
                continue;
            };
            if !provider_settled {
                let dependencies = retained.dependencies_for_actual_use(&actual);
                self.state
                    .record_input_dependencies(&dependencies)
                    .map_err(|_| CommandError::input_invariant())?;
            }
            return Ok(Some(actual));
        }
    }

    fn record_input_probe_dependencies(&mut self, name: &str) -> Result<(), CommandError> {
        let dependencies = self.capabilities.input_probe_dependencies(name);
        self.state
            .record_input_dependencies(&dependencies)
            .map_err(|_| CommandError::input_invariant())
    }

    fn pdftex_file_range_diagnostic(&mut self, kind: &str, value: i32) {
        let label = if kind == "offset" {
            "file offset"
        } else {
            "dump length"
        };
        self.command.semantic_diagnostics.push(
            crate::cmd::CommandSemanticDiagnostic::PdfExpansionMessage {
                text: format!("! Bad {label} ({value})."),
            },
        );
    }
}
