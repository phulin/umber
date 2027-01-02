//! Canonical raw-command entry points.
//!
//! TeX.web §341 (`get_next`) enters the fused destination-directed state
//! machine owned by `expand.rs`.

use tex_state::token::{Catcode, Token};

use crate::command::{CurrentCommand, HotCommand};
use crate::error::CommandError;

use super::CommandProcessor;

impl CommandProcessor<'_> {
    /// Delivers one raw command directly into caller-provided final storage.
    pub fn get_next_into(
        &mut self,
        destination: &mut Option<CurrentCommand>,
    ) -> Result<super::DeliveryStatus, CommandError> {
        loop {
            match self.raw_next(destination)? {
                super::DeliveryStatus::ReplayCompleted(_) => continue,
                super::DeliveryStatus::Command => {
                    let delimiter = destination.as_ref().is_some_and(|command| {
                        matches!(
                            command.alignment_adjustment(),
                            super::AlignmentDeliveryAdjustment::Delimiter(_)
                        )
                    });
                    if delimiter {
                        let command = destination
                            .take()
                            .ok_or_else(CommandError::input_invariant)?;
                        self.begin_scalar_alignment_v_template(&command)?;
                        continue;
                    }
                    return Ok(super::DeliveryStatus::Command);
                }
                super::DeliveryStatus::End => return Ok(super::DeliveryStatus::End),
                _ => unreachable!("raw delivery has no character or expanded event"),
            }
        }
    }

    /// Delivers one raw command into the compact slot used by a synchronous
    /// expanded collector. This is the same `get_next` boundary as
    /// [`Self::get_next_into`], including replay completion and alignment
    /// delimiter handling, but keeps ordinary deliveries in `HotCommand`.
    /// Alignment v-template admission is an actual scanner boundary, so its
    /// existing rich entry remains the one exceptional materialization here.
    pub(crate) fn get_next_hot_into(
        &mut self,
        destination: &mut Option<HotCommand>,
    ) -> Result<super::DeliveryStatus, CommandError> {
        loop {
            let status = self.raw_next_hot(destination)?;
            if let Some(status) = self.settle_hot_raw_step(status, destination)? {
                return Ok(status);
            }
        }
    }

    /// Shared continuation after one compact raw read, whether the word came
    /// from scalar delivery or a resident run's already-advanced boundary.
    /// `None` requests another raw read after replay or alignment admission.
    #[inline(always)]
    pub(super) fn settle_hot_raw_step(
        &mut self,
        status: super::DeliveryStatus,
        destination: &mut Option<HotCommand>,
    ) -> Result<Option<super::DeliveryStatus>, CommandError> {
        match status {
            super::DeliveryStatus::ReplayCompleted(_) => Ok(None),
            super::DeliveryStatus::Command => {
                let delimiter = destination.as_ref().is_some_and(|command| {
                    matches!(
                        command.alignment_adjustment(),
                        super::AlignmentDeliveryAdjustment::Delimiter(_)
                    )
                });
                if delimiter {
                    let command = destination
                        .take()
                        .ok_or_else(CommandError::input_invariant)?;
                    self.begin_scalar_alignment_v_template_hot(&command)?;
                    Ok(None)
                } else {
                    Ok(Some(super::DeliveryStatus::Command))
                }
            }
            super::DeliveryStatus::End => Ok(Some(super::DeliveryStatus::End)),
            _ => unreachable!("compact raw delivery has no character or expanded event"),
        }
    }
    /// Delivers raw replay-aware input into caller-provided command storage.
    pub fn get_next_with_replay_completion_into(
        &mut self,
        destination: &mut Option<CurrentCommand>,
    ) -> Result<super::DeliveryStatus, CommandError> {
        let delivery = self.raw_next_with_replay_completion(destination)?;
        debug_assert!(matches!(
            delivery,
            super::DeliveryStatus::End
                | super::DeliveryStatus::Command
                | super::DeliveryStatus::ReplayCompleted(_)
        ));
        Ok(delivery)
    }
    /// Delivers the raw token following TeX's backtick character-code
    /// introducer.
    ///
    /// §442 reads it with `get_token`, so the delivery is an ordinary raw
    /// command whose identity is its own category code -- the *scanner's*
    /// later interpretation of `cur_chr` is category-independent, the
    /// delivery is not. This observed nothing of its own until
    /// `umber2-johp.141`: it used to force the observed spelling to
    /// `other_char`, which existed only to feed a spelling-derived command
    /// name in the transport and silently masked whatever category code the
    /// engine actually held.
    ///
    /// It is `get_token`, not `get_next`, for the further reason §365 gives:
    /// `get_token` is one of the two places TeX82 clears
    /// `no_new_control_sequence`, so `` \`\newname `` enters `newname` in the
    /// hash table exactly as any other `get_token` reader would.
    pub(crate) fn get_next_character_code(
        &mut self,
    ) -> Result<Option<CurrentCommand>, CommandError> {
        let mut destination = None;
        match self.get_token_into(&mut destination)? {
            super::DeliveryStatus::End => return Ok(None),
            super::DeliveryStatus::Command => {}
            _ => unreachable!("ordinary token delivery returns only commands"),
        }
        if let Some(command) = &destination
            && matches!(
                command.spelling().semantic_token(),
                Token::Char {
                    cat: Catcode::BeginGroup | Catcode::EndGroup,
                    ..
                }
            )
        {
            // TeX82 §442 immediately cancels `get_next`'s brace update
            // when a brace token supplies an alphabetic character constant.
            // The token is consumed as a character code, not as grouping
            // material, so a following alignment delimiter must still see
            // the entry's original `align_state`.
            self.command
                .alignment
                .undo_delivery(command.alignment_adjustment());
        }
        Ok(destination)
    }
    /// Delivers one raw token directly into caller-provided final storage.
    pub fn get_token_into(
        &mut self,
        destination: &mut Option<CurrentCommand>,
    ) -> Result<super::DeliveryStatus, CommandError> {
        debug_assert!(!self.create_source_control_sequences);
        self.create_source_control_sequences = true;
        let delivery = self.get_next_into(destination);
        self.create_source_control_sequences = false;
        delivery
    }

    /// Delivers one raw token for TeX82 §394's macro matcher into the same
    /// caller-owned compact slot used by the other synchronous collectors.
    /// The canonical source/resident reader still owns tokenization and
    /// settlement; no matcher-specific delivery wrapper is constructed.
    pub(crate) fn get_macro_match_token(
        &mut self,
        destination: &mut Option<HotCommand>,
    ) -> Result<super::DeliveryStatus, CommandError> {
        self.get_token_hot_into(destination)
    }

    /// Delivers one raw token into compact caller-owned storage.  This is the
    /// `get_token` counterpart to [`Self::get_next_hot_into`]: control-sequence
    /// creation is enabled for the duration of the exact same raw loop, while
    /// the settled hot command remains reusable by the caller.
    pub(crate) fn get_token_hot_into(
        &mut self,
        destination: &mut Option<HotCommand>,
    ) -> Result<super::DeliveryStatus, CommandError> {
        debug_assert!(!self.create_source_control_sequences);
        self.create_source_control_sequences = true;
        let delivery = self.get_next_hot_into(destination);
        self.create_source_control_sequences = false;
        delivery
    }
}
