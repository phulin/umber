//! Source reading and cold transitions of the shared semantic input stack.

#[cfg(test)]
use super::ResidentStorageKind;
use super::{InputFrameTransition, ReadSite, ResidentColdOutcome, ResidentWord};
use crate::input::{
    InputLevel, ResidentBoundary, ResidentSourceAdvance, ResidentSourceTop, SourceNameClass,
};
use crate::observation::{CommandObservation, InputReason, InputRecord, InputTransition};
use crate::processor::end_input::{RetirementHandoff, SourceExhaustionStatus};
use crate::{CommandError, CommandProcessor, DeliveryStatus};
use tex_state::token::{OriginId, TokenWord};

/// TeX82 §345's invalid source-character report.
const INVALID_SOURCE_CHARACTER_DIAGNOSTIC: u64 = 0x636f_6e64_0000_0345;

impl CommandProcessor<'_, '_> {
    /// Reads a token from the live source frame; only refill, EOF and recovery
    /// leave through the cold input-transition handler.
    #[inline(always)]
    pub(super) fn advance_source_token(
        &mut self,
        resident_index: usize,
        create_control_sequences: bool,
    ) -> Result<ResidentColdOutcome, CommandError> {
        let command_state = &mut *self.command;
        let state = &mut *self.state;
        let profile = command_state.roots.profile;
        let force_eof_requested = command_state.roots.input.force_eof;
        #[cfg(test)]
        {
            command_state
                .roots
                .input
                .levels
                .cursor_mutations
                .source_branch_entries = command_state
                .roots
                .input
                .levels
                .cursor_mutations
                .source_branch_entries
                .saturating_add(1);
        }
        let InputLevel::Source(source) = &mut command_state.roots.input.levels.rows[resident_index]
        else {
            return Err(CommandError::input_invariant());
        };
        let slot = command_state
            .roots
            .input
            .levels
            .source_slots
            .resident_value_mut(source.slot.0.slot);
        let mut top = ResidentSourceTop { source, slot };
        let force_eof = top.force_eof(force_eof_requested);
        let identity = top.source.identity();
        // The source cursor advances the physical-line pointer when it loads
        // a line, so `next_physical_offset` names the following line rather
        // than this token.  Stamp the token's actual pre-advance byte cursor
        // instead; otherwise every token on one source line would share a
        // coordinate and a backed-up stale copy could pass after a later
        // direct delivery.
        let position = top
            .slot
            .cursor
            .line
            .as_ref()
            .map_or(top.slot.cursor.next_physical_offset, |line| {
                line.cursor.byte_cursor
            });
        let active_source = top.source.frame.source_context();

        match top
            .advance(profile, force_eof, state, create_control_sequences)
            .map_err(|()| CommandError::input_invariant())?
        {
            ResidentSourceAdvance::Delivered(word, origin, location) => {
                let direct_source_line = top
                    .slot
                    .cursor
                    .line
                    .as_ref()
                    .map(|line| u32::try_from(line.physical.number()).unwrap_or(u32::MAX));
                self.pending_diagnostic_location = top.diagnostic_location(location);
                #[cfg(test)]
                {
                    command_state.raw_delivery_path_counters.source_direct = command_state
                        .raw_delivery_path_counters
                        .source_direct
                        .saturating_add(1);
                }
                Ok(ResidentColdOutcome::Word(ResidentWord {
                    word,
                    origin,
                    identity: identity.0,
                    position,
                    active_source,
                    suppress_expandable: false,
                    site: ReadSite::Source(direct_source_line),
                    #[cfg(test)]
                    storage_kind: ResidentStorageKind::Source,
                    #[cfg(feature = "profiling")]
                    raw_kind: crate::fuel::RawDeliveryKind::Source,
                }))
            }
            ResidentSourceAdvance::InvalidCharacter => self.transition_input_frame(
                InputFrameTransition::Boundary(ResidentBoundary::InvalidCharacter),
            ),
            ResidentSourceAdvance::NeedLine(identity) => self.transition_input_frame(
                InputFrameTransition::Boundary(ResidentBoundary::NeedLine(identity)),
            ),
            ResidentSourceAdvance::Exhausted(identity) => self.transition_input_frame(
                InputFrameTransition::Boundary(ResidentBoundary::SourceExhausted(identity)),
            ),
        }
    }

    #[cold]
    #[inline(never)]
    pub(super) fn finish_resident_eof(&mut self) -> Result<ResidentColdOutcome, CommandError> {
        match self.raw_end_restarts() {
            Ok(true) => Ok(ResidentColdOutcome::Retry),
            Ok(false) => Ok(ResidentColdOutcome::Finished(DeliveryStatus::End)),
            Err(failure) => Err(failure),
        }
    }

    #[cold]
    #[inline(never)]
    pub(super) fn transition_input_frame(
        &mut self,
        transition: InputFrameTransition,
    ) -> Result<ResidentColdOutcome, CommandError> {
        self.invalidate_delivery_freshness();
        let cold = match transition {
            InputFrameTransition::Boundary(boundary) => boundary,
            InputFrameTransition::ResidentExhausted {
                resident_index,
                identity,
            } => {
                let retirement = self
                    .command
                    .finish_resident_exhaustion(
                        resident_index,
                        identity,
                        &mut self.observer,
                        &mut self.immediate_write_retirement,
                    )
                    .map_err(|()| CommandError::input_invariant())?;
                let Some(retirement) = retirement else {
                    return Ok(ResidentColdOutcome::Retry);
                };
                retirement
            }
            InputFrameTransition::Parameter {
                slot,
                arguments,
                active_source,
            } => {
                #[cfg(test)]
                {
                    self.command
                        .raw_delivery_path_counters
                        .out_parameter_interceptions = self
                        .command
                        .raw_delivery_path_counters
                        .out_parameter_interceptions
                        .saturating_add(1);
                }
                self.command
                    .push_resident_parameter_cursor(
                        slot,
                        arguments,
                        active_source,
                        &mut self.observer,
                    )
                    .map_err(|()| CommandError::input_invariant())?;
                return Ok(ResidentColdOutcome::Retry);
            }
        };
        match cold {
            ResidentBoundary::Empty => {
                observe!(
                    self,
                    CommandObservation::Input(InputRecord {
                        transition: InputTransition::Stop,
                        reason: InputReason::Source,
                        source_name: Some(SourceNameClass::Terminal),
                        source: None,
                        level: 0,
                        position: 0,
                    }),
                );
                self.finish_resident_eof()
            }
            ResidentBoundary::InvalidCharacter => {
                self.report_recoverable(
                    INVALID_SOURCE_CHARACTER_DIAGNOSTIC,
                    "Text line contains an invalid character".into(),
                    &[
                        "A funny symbol that I can't read has just been input.",
                        "Continue, and I'll forget that it ever happened.",
                    ],
                );
                Ok(ResidentColdOutcome::Retry)
            }
            ResidentBoundary::NeedLine(identity) => {
                let line = self.acquire_source_line(true)?;
                if line.is_some() {
                    Ok(ResidentColdOutcome::Retry)
                } else if matches!(
                    self.finish_exhausted_source(identity)?,
                    SourceExhaustionStatus::End
                ) {
                    self.finish_resident_eof()
                } else {
                    Ok(ResidentColdOutcome::Retry)
                }
            }
            ResidentBoundary::SourceExhausted(identity) => {
                #[cfg(test)]
                {
                    self.command
                        .raw_delivery_path_counters
                        .cold_source_retirements = self
                        .command
                        .raw_delivery_path_counters
                        .cold_source_retirements
                        .saturating_add(1);
                }
                if matches!(
                    self.finish_exhausted_source(identity)?,
                    SourceExhaustionStatus::End
                ) {
                    self.finish_resident_eof()
                } else {
                    Ok(ResidentColdOutcome::Retry)
                }
            }
            ResidentBoundary::TokenExhausted { identity, .. } => {
                #[cfg(test)]
                {
                    self.command
                        .raw_delivery_path_counters
                        .exhaustion_status_relays = self
                        .command
                        .raw_delivery_path_counters
                        .exhaustion_status_relays
                        .saturating_add(1);
                }
                let Some((index, active_source)) =
                    self.command
                        .input
                        .levels
                        .last()
                        .and_then(|level| match level {
                            level
                                if level
                                    .stored_common()
                                    .is_some_and(|cursor| cursor.identity() == identity) =>
                            {
                                level.stored_common().map(|cursor| {
                                    (
                                        u32::try_from(
                                            level.stored_position().expect("stored row position"),
                                        )
                                        .expect("stored row position fits u32"),
                                        cursor.frame.source_context(),
                                    )
                                })
                            }
                            _ => None,
                        })
                else {
                    return Err(CommandError::input_invariant());
                };
                let handoff = self.retire_input_top(identity)?;
                match handoff {
                    RetirementHandoff::Stop => match self.raw_end_restarts() {
                        Ok(true) => Ok(ResidentColdOutcome::Retry),
                        Ok(false) => Ok(ResidentColdOutcome::Finished(DeliveryStatus::End)),
                        Err(failure) => Err(failure),
                    },
                    RetirementHandoff::Continue => Ok(ResidentColdOutcome::Retry),
                    RetirementHandoff::Completed(episode) => Ok(ResidentColdOutcome::Finished(
                        DeliveryStatus::ReplayCompleted(episode),
                    )),
                    RetirementHandoff::EndV(level) => Ok(ResidentColdOutcome::Word(ResidentWord {
                        word: TokenWord::pack(self.state.frozen_end_template_token()),
                        origin: OriginId::UNKNOWN,
                        identity: level.0,
                        position: u64::from(index),
                        active_source,
                        suppress_expandable: false,
                        site: ReadSite::Synthetic,
                        #[cfg(test)]
                        storage_kind: ResidentStorageKind::Synthetic,
                        #[cfg(feature = "profiling")]
                        raw_kind: crate::fuel::RawDeliveryKind::SyntheticEndV,
                    })),
                }
            }
            ResidentBoundary::ReplayCompleted(episode) => Ok(ResidentColdOutcome::Finished(
                DeliveryStatus::ReplayCompleted(episode),
            )),
        }
    }
}
