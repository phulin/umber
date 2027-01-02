//! Direct borrowing of the semantic input stack's physical readers.

use super::{ReadSite, ResidentWord, ResidentWordRead};
use crate::cmd::input::{InputLevel, PackedInputFrame, ResidentTokenStorage};
use crate::cmd::{CommandError, CommandProcessor, CommandState};
use std::ops::ControlFlow;
use tex_state::token::{OriginId, TokenWord};

/// Reads one packed word from an already-selected resident storage domain.
///
/// Stack mutation, exhaustion, substitution, diagnostics, and recovery must
/// remain outside this instruction body. The loader is specific to the
/// selected lifetime domain and the packed frame remains the sole logical
/// cursor shared by all of them.
#[inline(always)]
fn next_word_from_current_frame(
    frame: &mut PackedInputFrame,
    load: impl FnOnce(u32) -> Option<(TokenWord, OriginId)>,
) -> Option<LoadedWord> {
    let position = frame.position();
    if position >= frame.limit() {
        return None;
    }
    let (word, origin) = load(position)?;
    let consumed = frame.advance_resident();
    debug_assert_eq!(consumed, position);
    Some((word, origin, position))
}

/// Reads one word from an admitted macro replacement cursor.
///
/// The hot path checks the packed frame bound, loads the retained physical
/// slot, advances the frame's sole logical position, and then advances the
/// body's physical cache. A physical crossing is settled by its cold
/// directory transition only after the frame confirms that replacement words
/// remain.
#[inline(always)]
fn next_macro_body_word_from_current_frame(
    frame: &mut PackedInputFrame,
    body: &mut crate::cmd::input::MacroBodyCursor,
) -> Option<LoadedWord> {
    let position = frame.position();
    if position >= frame.limit() {
        return None;
    }
    let word = body.body.load_current_word()?;
    let consumed = frame.advance_resident();
    debug_assert_eq!(consumed, position);
    let boundary = body.body.advance_current_word();
    if boundary && frame.position() < frame.limit() {
        body.body.advance_chunk_cold(frame.position());
    }
    Some((word, OriginId::UNKNOWN, position))
}

/// One admission decision. It is deliberately infallible: a consumer whose
/// admission can fail records the failure itself and answers `Stop`, so the
/// per-word decision stays a register-sized value on the run's hot loop.
pub(super) enum ResidentAdmission {
    Continue,
    Stop,
    Boundary,
}

type LoadedWord = (TokenWord, OriginId, u32);

/// Consume words under one storage selection. A rejected word has already
/// advanced the reader and is returned exactly once for semantic settlement.
#[inline(always)]
fn read_selected_run(
    mut load: impl FnMut() -> Option<LoadedWord>,
    admit: &mut impl FnMut(TokenWord, OriginId) -> ResidentAdmission,
) -> ControlFlow<(), Option<LoadedWord>> {
    loop {
        let Some((word, origin, position)) = load() else {
            return ControlFlow::Continue(None);
        };
        match admit(word, origin) {
            ResidentAdmission::Stop => return ControlFlow::Break(()),
            ResidentAdmission::Continue => {}
            ResidentAdmission::Boundary => {
                return ControlFlow::Continue(Some((word, origin, position)));
            }
        }
    }
}

impl CommandProcessor<'_> {
    /// Settles the input transition that ended a resident run, so the
    /// caller's next run resumes on the newly exposed frame: TeX82 §324's
    /// end of a drained token list, or §357's out-parameter reference in a
    /// macro body. Returns whether one was settled; every other boundary is
    /// left to scalar delivery.
    pub(crate) fn settle_resident_run_boundary(&mut self) -> Result<bool, CommandError> {
        if self.depleted_input_top().is_some() {
            self.conserve_input_stack()?;
            return Ok(true);
        }
        let levels = &self.command.roots.input.levels;
        let Some(InputLevel::Resident(row)) = levels.rows.last() else {
            return Ok(false);
        };
        let ResidentTokenStorage::MacroBody(body) = &row.storage else {
            return Ok(false);
        };
        if row.header.frame.position() >= row.header.frame.limit()
            || body
                .body
                .load_current_word()
                .and_then(|word| word.out_parameter_slot())
                .is_none()
        {
            return Ok(false);
        }
        let selected = self.read_resident_word();
        match self.transition_resident_word(selected, self.create_source_control_sequences)? {
            super::ResidentColdOutcome::Retry => Ok(true),
            _ => Err(CommandError::input_invariant()),
        }
    }

    #[inline(always)]
    pub(super) fn read_resident_word(&mut self) -> ResidentWordRead {
        match Self::read_resident_run(self.command, |_, _| ResidentAdmission::Boundary) {
            ControlFlow::Continue(read) => read,
            ControlFlow::Break(()) => unreachable!("single-word admission cannot stop"),
        }
    }

    /// Borrows the exposed semantic frame's reader. The frame owns both its
    /// logical position and physical cursor across nested input and rollback;
    /// no parallel storage selector needs refresh or invalidation.
    #[inline(always)]
    pub(super) fn read_resident_run(
        command_state: &mut CommandState,
        mut admit: impl FnMut(TokenWord, OriginId) -> ResidentAdmission,
    ) -> ControlFlow<(), ResidentWordRead> {
        let Some(resident_index) = command_state.roots.input.levels.rows.len().checked_sub(1)
        else {
            return ControlFlow::Continue(ResidentWordRead::NoResident);
        };
        let row = match &mut command_state.roots.input.levels.rows[resident_index] {
            InputLevel::Source(_) => {
                return ControlFlow::Continue(ResidentWordRead::Source { resident_index });
            }
            InputLevel::Resident(row) => row,
        };

        let current = match &mut row.storage {
            ResidentTokenStorage::Replay { replay, cursor } => read_selected_run(
                || {
                    next_word_from_current_frame(&mut row.header.frame, |_position| {
                        command_state
                            .roots
                            .input
                            .replay
                            .advance_sequential(*replay, cursor)
                            .map(|word| (word.token_word(), word.origin()))
                    })
                },
                &mut admit,
            ),
            ResidentTokenStorage::BackedUpWord(word) => {
                let word = *word;
                read_selected_run(
                    || {
                        next_word_from_current_frame(&mut row.header.frame, |position| {
                            (position == 0).then(|| (word.token_word(), word.origin()))
                        })
                    },
                    &mut admit,
                )
            }
            ResidentTokenStorage::Durable(list) => read_selected_run(
                || {
                    next_word_from_current_frame(&mut row.header.frame, |position| {
                        list.word_at(position as usize)
                            .map(|word| (word, tex_state::token::OriginId::UNKNOWN))
                    })
                },
                &mut admit,
            ),
            ResidentTokenStorage::MacroBody(body) => read_selected_run(
                || next_macro_body_word_from_current_frame(&mut row.header.frame, body),
                &mut admit,
            ),
            ResidentTokenStorage::MacroArgument(argument) => read_selected_run(
                || {
                    next_word_from_current_frame(&mut row.header.frame, |position| {
                        argument.advance_delivery(position, &command_state.scratch)
                    })
                },
                &mut admit,
            ),
        };

        let current = match current {
            ControlFlow::Break(()) => return ControlFlow::Break(()),
            ControlFlow::Continue(current) => current,
        };
        let exhausted_identity = row.header.identity();
        let identity = exhausted_identity.0;
        let active_source = row.header.frame.source_context();
        let suppress_expandable = row.header.frame.flags().contains(
            tex_state::packed_input::InputFrameFlags::SUPPRESS_EXPANDABLE_CONTROL_SEQUENCE,
        );
        let Some((word, origin, position)) = current else {
            return ControlFlow::Continue(ResidentWordRead::Exhausted {
                resident_index,
                identity: exhausted_identity,
            });
        };

        if let Some(slot) = word.out_parameter_slot() {
            let arguments = match &row.storage {
                ResidentTokenStorage::MacroBody(body) => Some(body.arguments),
                ResidentTokenStorage::MacroArgument(_) => None,
                ResidentTokenStorage::Replay { .. }
                | ResidentTokenStorage::BackedUpWord(_)
                | ResidentTokenStorage::Durable(_) => Some(None),
            };
            if let Some(arguments) = arguments {
                return ControlFlow::Continue(ResidentWordRead::Parameter {
                    slot,
                    arguments,
                    active_source,
                });
            }
        }
        ControlFlow::Continue(ResidentWordRead::Word(ResidentWord {
            word,
            origin,
            identity,
            position: u64::from(position),
            active_source,
            suppress_expandable,
            site: ReadSite::Resident,
        }))
    }
}
