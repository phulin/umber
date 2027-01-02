//! Source-oriented expansion primitives.

use tex_state::env::banks::IntParam;
use tex_state::token::{Token, TracedTokenWord};

use crate::cmd::command::HotCommand;
use crate::cmd::input::{
    BackedUpToken, BackupTreatment, PackedTokenSpanHandle, ReplayTrace, RetirementBehavior,
    TokenBehavior,
};
use crate::cmd::{CommandError, RegisteredSourceKind, SourceRegistration};

use super::CommandProcessor;

impl CommandProcessor<'_> {
    /// e-TeX 2.6 etex.ch §53a `pseudo_start`.
    pub(super) fn expand_scantokens(&mut self) -> Result<(), CommandError> {
        let scanned = self.scan_toks(crate::cmd::scan_toks::ScanToksMode::GeneralText {
            purpose: "scantokens",
        })?;
        let mut text = self.token_words_string_text(&scanned.replacement_text);
        let newline = self.state.int_param(IntParam::NEWLINE_CHAR);
        if let Some(newline) = char::from_u32(u32::try_from(newline).unwrap_or(u32::MAX))
            && newline != '\n'
        {
            text = text
                .chars()
                .map(|ch| if ch == newline { '\n' } else { ch })
                .collect();
        }
        // etex.ch appends one sentinel space before splitting the string.
        // The pseudo-input representation is line-oriented, so a final LF
        // expresses that final record without becoming source text itself.
        text.push('\n');
        let every_eof = self
            .state
            .token_parameter(tex_state::env::banks::TokParam::EVERY_EOF)
            .expect("everyeof is an admitted token parameter");
        let tracing_scantokens = self.state.int_param(IntParam::TRACING_SCAN_TOKENS);
        let open_depths = self.capture_source_open_depths();
        self.invalidate_delivery_freshness();
        let (_level, framing_name) = self
            .command
            .open_scantokens(
                SourceRegistration::new(RegisteredSourceKind::Generated, text.into_bytes())
                    .with_role(crate::cmd::SourceRole::GeneratedInput),
                every_eof,
                scantokens_numeric_name(tracing_scantokens),
                open_depths,
            )
            .map_err(|_| CommandError::input_invariant())?;
        if let Some(name) = framing_name {
            self.print_file_open(&name);
        }
        Ok(())
    }

    /// Compact source-input expansion.  Opening a registered file only needs
    /// the opener provenance; the hot command remains the owner while the
    /// source transition is installed.  Name-in-progress recovery is the
    /// genuine backup boundary and therefore uses the stamped hot backup
    /// path instead of constructing a rich command first.
    pub(super) fn expand_input_hot(&mut self, opener: &mut HotCommand) -> Result<(), CommandError> {
        let opener_origin = opener.origin();
        if self.command.name_in_progress() {
            self.back_input_hot(*opener)?;
            let frozen_relax = TracedTokenWord::pack(Token::frozen_relax(), opener_origin);
            let _ = self.command.push_token_level(
                PackedTokenSpanHandle::backed_up([BackedUpToken {
                    spelling: frozen_relax,
                }]),
                TokenBehavior::BackedUp(BackupTreatment::Ordinary),
                RetirementBehavior::Pop,
                ReplayTrace::Inserted,
            );
            return Ok(());
        }
        let _input = self
            .open_registered_input()
            .map_err(|error| error.at_origin_unless_resource(opener_origin))?;
        Ok(())
    }

    pub(super) fn expand_endinput(&mut self) -> Result<(), CommandError> {
        self.invalidate_delivery_freshness();
        self.command
            .end_current_source_after_current_line()
            .then_some(())
            .ok_or_else(|| CommandError::input_invariant())
    }
}

fn scantokens_numeric_name(tracing_scantokens: i32) -> u8 {
    if tracing_scantokens > 0 { 19 } else { 18 }
}
