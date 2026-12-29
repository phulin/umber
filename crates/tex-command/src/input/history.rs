//! Authoritative input stack and resident delivery helpers.

use core::hash::{Hash, Hasher};
use core::ops::{Deref, Index};
use core::slice::SliceIndex;

use crate::observation::{
    AlignmentRecord, CommandObservation, CommandObserver, InputReason, InputRecord, InputTransition,
};

use super::{CompactSourceTokenizationStep, InputLevel, InputLevelId, SourceLevel, SourceSlot};

/// Profiling-only proof that active-source delivery is independent of input
/// depth. Shipping builds contain neither the counters nor their updates.
#[cfg(any(test, feature = "profiling"))]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct InputSourceContextCounters {
    pub(crate) top_reads: u64,
    pub(crate) ancestry_rows: u64,
    pub(crate) owner_slot_lookups: u64,
    pub(crate) source_lex_slot_borrows: u64,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct InputCursorMutationCounters {
    pub(crate) typed_top_accesses: u64,
    pub(crate) source_branch_entries: u64,
    pub(crate) stored_token_branch_entries: u64,
    pub(crate) macro_argument_branch_entries: u64,
    pub(crate) replay_domain_dispatches: u64,
    pub(crate) durable_domain_dispatches: u64,
    pub(crate) macro_body_domain_dispatches: u64,
    pub(crate) exposure_captures: u64,
    pub(crate) closure_dispatches: u64,
}

pub(crate) struct ResidentSourceTop<'a> {
    pub(crate) source: &'a mut SourceLevel,
}

pub(crate) enum ResidentSourceAdvance {
    Delivered(
        tex_state::token::TokenWord,
        tex_state::token::OriginId,
        super::SourceLocation,
    ),
    InvalidCharacter,
    NeedLine(InputLevelId),
    Exhausted(InputLevelId),
}

impl ResidentSourceTop<'_> {
    /// File position remembered by the §342 diagnostic observer. Terminal
    /// and `\read` levels have `name<=17`, so they leave its prior site alone.
    pub(crate) fn diagnostic_location(
        &self,
        location: super::SourceLocation,
    ) -> Option<super::DiagnosticLocation> {
        let line = self.source.slot.cursor.line.as_ref()?;
        let source = match self.source.slot.name_class {
            super::SourceNameClass::File | super::SourceNameClass::Scantokens(_) => {
                self.source.slot.cursor.backing.id
            }
            super::SourceNameClass::Terminal | super::SourceNameClass::ReadStream(_) => {
                return None;
            }
        };
        Some(line.diagnostic_location(source, location))
    }

    #[inline(always)]
    pub(crate) fn force_eof(&self, requested: bool) -> bool {
        requested && self.source.slot.name_class == super::SourceNameClass::File
    }

    #[inline(never)]
    pub(crate) fn advance(
        &mut self,
        profile: crate::CommandProfile,
        force_eof: bool,
        state: &mut tex_state::CommandContext<'_>,
        create_control_sequences: bool,
    ) -> Result<ResidentSourceAdvance, ()> {
        record_source_lex_slot_borrow();
        if state.tracked_region_is_active() {
            super::observe_immutable_source(state, self.source, &self.source.slot);
        }
        let identity = self.source.identity();
        let step = {
            let mut queries = super::stack::LiveSourceQueries {
                state,
                create_control_sequences,
            };
            match profile.character_mode() {
                crate::CharacterMode::EightBitExact => self
                    .source
                    .slot
                    .cursor
                    .next_compact_exact_byte_step(force_eof, &mut queries),
                crate::CharacterMode::UnicodeExtended => self
                    .source
                    .slot
                    .cursor
                    .next_compact_unicode_step(force_eof, &mut queries),
            }
        };
        match step {
            CompactSourceTokenizationStep::Token(token) => {
                if self.source.frame.identity() != identity.0
                    || self.source.frame.advance().is_none()
                {
                    Err(())
                } else {
                    if let tex_state::token::Token::Char {
                        ch,
                        cat: tex_state::token::Catcode::Active,
                    } = token.word.semantic_token()
                    {
                        state.intern_active_character(ch);
                    }
                    let range = token.provenance.range();
                    let origin = if range.end().saturating_sub(range.start()) == 1 {
                        state.source_token_origin(range.source(), range.start(), range.end())
                    } else {
                        state.source_range_origin(range.source(), range.start(), range.end())
                    };
                    Ok(ResidentSourceAdvance::Delivered(
                        token.word,
                        origin,
                        token.provenance.location(),
                    ))
                }
            }
            CompactSourceTokenizationStep::InvalidCharacter => {
                Ok(ResidentSourceAdvance::InvalidCharacter)
            }
            CompactSourceTokenizationStep::NeedLine => {
                Ok(ResidentSourceAdvance::NeedLine(identity))
            }
            CompactSourceTokenizationStep::End => Ok(ResidentSourceAdvance::Exhausted(identity)),
        }
    }
}

#[cfg(any(test, feature = "profiling"))]
thread_local! {
    static INPUT_SOURCE_CONTEXT_COUNTERS: core::cell::Cell<InputSourceContextCounters> =
        const { core::cell::Cell::new(InputSourceContextCounters {
            top_reads: 0,
            ancestry_rows: 0,
            owner_slot_lookups: 0,
            source_lex_slot_borrows: 0,
        }) };
}

#[cfg(any(test, feature = "profiling"))]
pub(crate) fn input_source_context_counters() -> InputSourceContextCounters {
    INPUT_SOURCE_CONTEXT_COUNTERS.with(core::cell::Cell::get)
}

#[cfg(any(test, feature = "profiling"))]
pub(crate) fn reset_input_source_context_counters() {
    INPUT_SOURCE_CONTEXT_COUNTERS
        .with(|counters| counters.set(InputSourceContextCounters::default()));
}

#[inline(always)]
fn record_source_context_read() {
    #[cfg(any(test, feature = "profiling"))]
    INPUT_SOURCE_CONTEXT_COUNTERS.with(|slot| {
        let mut counters = slot.get();
        counters.top_reads = counters.top_reads.saturating_add(1);
        slot.set(counters);
    });
}

#[inline(always)]
fn record_source_lex_slot_borrow() {
    #[cfg(any(test, feature = "profiling"))]
    INPUT_SOURCE_CONTEXT_COUNTERS.with(|slot| {
        let mut counters = slot.get();
        counters.source_lex_slot_borrows = counters.source_lex_slot_borrows.saturating_add(1);
        slot.set(counters);
    });
}

/// Allocation-free identity of the one mutable input row that can affect a
/// newly captured TeX82 error context.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct InputStackContextCoordinate {
    restores: u64,
    row_admissions: u64,
    source_owner_swaps: u64,
    top: DiagnosticInputTop,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum DiagnosticInputTop {
    Empty,
    Source {
        frame: super::PackedInputFrame,
        name_class: super::SourceNameClass,
        cursor: DiagnosticSourceCursor,
    },
    Stored {
        frame: super::PackedInputFrame,
        retirement: super::RetirementBehavior,
        position: u32,
    },
    MacroBody {
        identity: InputLevelId,
        position: u32,
    },
    MacroArgument {
        identity: InputLevelId,
        position: u32,
    },
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct DiagnosticSourceCursor {
    physical_backing: DiagnosticBacking,
    current_backing: DiagnosticBacking,
    pending_acquired_line: bool,
    next_physical_offset: u64,
    next_line_number: u64,
    line: Option<DiagnosticSourceLine>,
    end_after_line: bool,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct DiagnosticBacking {
    source: tex_state::SourceId,
    bytes: usize,
    len: usize,
}

impl DiagnosticBacking {
    fn capture(source: &super::RegisteredSource) -> Self {
        Self {
            source: source.id,
            bytes: source.bytes.as_ptr() as usize,
            len: source.bytes.len(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct DiagnosticSourceLine {
    physical: super::PhysicalLine,
    retained_end: u64,
    endline: Option<crate::CharacterCode>,
    cursor: super::lines::SourceLexCursor,
}

impl DiagnosticSourceCursor {
    fn capture(cursor: &super::SourceCursor) -> Self {
        Self {
            physical_backing: DiagnosticBacking::capture(&cursor.backing),
            current_backing: DiagnosticBacking::capture(cursor.current_backing()),
            pending_acquired_line: cursor.pending_acquired_line,
            next_physical_offset: cursor.next_physical_offset,
            next_line_number: cursor.next_line_number,
            line: cursor.line.as_ref().map(|line| DiagnosticSourceLine {
                physical: line.physical,
                retained_end: line.retained_end,
                endline: line.endline,
                cursor: line.cursor,
            }),
            end_after_line: cursor.end_after_line,
        }
    }
}

/// Authoritative input stack backed by a plain `Vec<InputLevel>`.
#[derive(Clone, Default)]
pub(crate) struct InputStack {
    pub(crate) rows: Vec<InputLevel>,
    occupied_source_buffer_slots: usize,
    active_macro_bodies: usize,
    active_macro_parameters: usize,
    row_admissions: u64,
    source_owner_swaps: u64,
    pub(crate) restores: u64,
    #[cfg(test)]
    pub(crate) cursor_mutations: InputCursorMutationCounters,
}

impl core::fmt::Debug for InputStack {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("InputStack")
            .field("rows", &self.rows)
            .finish_non_exhaustive()
    }
}

impl PartialEq for InputStack {
    fn eq(&self, other: &Self) -> bool {
        self.rows == other.rows
    }
}

impl Eq for InputStack {}

impl Hash for InputStack {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.rows.hash(state);
    }
}

impl Deref for InputStack {
    type Target = [InputLevel];

    fn deref(&self) -> &Self::Target {
        &self.rows
    }
}

impl<I> Index<I> for InputStack
where
    I: SliceIndex<[InputLevel]>,
{
    type Output = I::Output;

    fn index(&self, index: I) -> &Self::Output {
        &self.rows[index]
    }
}

impl<'a> IntoIterator for &'a InputStack {
    type Item = &'a InputLevel;
    type IntoIter = core::slice::Iter<'a, InputLevel>;

    fn into_iter(self) -> Self::IntoIter {
        self.rows.iter()
    }
}

impl InputStack {
    pub(crate) const fn active_macro_parameters(&self) -> usize {
        self.active_macro_parameters
    }

    pub(crate) const fn active_macro_bodies(&self) -> usize {
        self.active_macro_bodies
    }

    pub(crate) fn push_macro_body(&mut self, value: InputLevel, parameter_count: usize) {
        debug_assert!(matches!(
            value,
            InputLevel::Resident(super::ResidentTokenRow {
                storage: super::ResidentTokenStorage::MacroBody(_),
                ..
            })
        ));
        self.active_macro_bodies = self
            .active_macro_bodies
            .checked_add(1)
            .expect("macro body stack fits usize");
        self.active_macro_parameters = self
            .active_macro_parameters
            .checked_add(parameter_count)
            .expect("macro parameter stack fits usize");
        self.push_row(value);
    }

    pub(crate) fn retire_macro_body(&mut self, parameter_count: usize) {
        self.active_macro_bodies = self
            .active_macro_bodies
            .checked_sub(1)
            .expect("input macro body count matches live macro rows");
        self.active_macro_parameters = self
            .active_macro_parameters
            .checked_sub(parameter_count)
            .expect("input parameter count matches live macro rows");
    }

    pub(crate) fn diagnostic_context_coordinate(&self) -> InputStackContextCoordinate {
        let top = match self.rows.last() {
            None => DiagnosticInputTop::Empty,
            Some(InputLevel::Source(source)) => DiagnosticInputTop::Source {
                frame: source.frame,
                name_class: source.slot.name_class,
                cursor: DiagnosticSourceCursor::capture(&source.slot.cursor),
            },
            Some(InputLevel::Resident(row)) => match &row.storage {
                super::ResidentTokenStorage::MacroBody(_) => DiagnosticInputTop::MacroBody {
                    identity: row.header.identity(),
                    position: row.header.frame.position(),
                },
                super::ResidentTokenStorage::MacroArgument(_) => {
                    DiagnosticInputTop::MacroArgument {
                        identity: row.header.identity(),
                        position: row.header.frame.position(),
                    }
                }
                _ => DiagnosticInputTop::Stored {
                    frame: row.header.frame,
                    retirement: row.header.retirement(),
                    position: row.header.frame.position(),
                },
            },
        };
        InputStackContextCoordinate {
            restores: self.restores,
            row_admissions: self.row_admissions,
            source_owner_swaps: self.source_owner_swaps,
            top,
        }
    }

    pub(crate) fn validates_diagnostic_context(
        &self,
        coordinate: InputStackContextCoordinate,
    ) -> bool {
        self.diagnostic_context_coordinate() == coordinate
    }

    pub(crate) fn rehome_generated_source(
        &mut self,
        accepted: &[u8],
        bytes: std::sync::Arc<[u8]>,
        old_start: usize,
        old_end: usize,
        new_end: usize,
    ) -> Result<bool, crate::SourceRegistrationError> {
        let offsets = super::source::SourceOffsetMap::new(old_start, old_end, new_end);
        let mut rebound = false;
        let mut replacement = None;
        for level in &mut self.rows {
            let InputLevel::Source(source) = level else {
                continue;
            };
            if !source.slot.cursor.backing.is_editor_backing(accepted) {
                continue;
            }
            if replacement.is_none() {
                replacement = Some(
                    source
                        .slot
                        .cursor
                        .backing
                        .rehome_generated(std::sync::Arc::clone(&bytes).into())?,
                );
            }
            source
                .slot
                .cursor
                .backing
                .clone_from(replacement.as_ref().expect("replacement was prepared"));
            source.slot.cursor.backing_registered = false;
            source.slot.cursor.backing_capability = None;
            source.slot.cursor.rehome_offsets(offsets);
            source.slot.occupied_buffer_slots =
                super::source::occupied_source_buffer_slots(&source.slot.cursor);
            rebound = true;
        }
        if rebound {
            self.source_owner_swaps = self.source_owner_swaps.saturating_add(1);
            self.refresh_occupied_source_buffer_slots();
        }
        Ok(rebound)
    }

    pub(crate) fn push_source(&mut self, frame: super::PackedInputFrame, slot: SourceSlot) {
        self.push_row(InputLevel::Source(SourceLevel {
            frame,
            slot: Box::new(slot),
        }));
    }

    pub(crate) fn source_level_slot<'a>(&self, source: &'a SourceLevel) -> &'a SourceSlot {
        &source.slot
    }

    pub(crate) fn top_source(&self) -> Option<(&SourceLevel, &SourceSlot)> {
        let InputLevel::Source(source) = self.rows.last()? else {
            return None;
        };
        Some((source, &source.slot))
    }

    pub(crate) fn physical_source(
        &self,
        id: tex_state::SourceId,
    ) -> Option<&super::RegisteredSource> {
        self.rows.iter().find_map(|level| {
            let InputLevel::Source(source) = level else {
                return None;
            };
            let backing = &source.slot.cursor.backing;
            (backing.id == id).then_some(backing)
        })
    }

    pub(crate) fn rebind_physical_source(
        &mut self,
        id: tex_state::SourceId,
        replacement: super::RegisteredSource,
    ) -> bool {
        let Some(index) = self.rows.iter().position(|level| {
            let InputLevel::Source(source) = level else {
                return false;
            };
            source.slot.cursor.backing.id == id
        }) else {
            return false;
        };
        let InputLevel::Source(source) = &mut self.rows[index] else {
            unreachable!("physical source lookup returned a token row");
        };
        let prior_buffer_slots = source.slot.occupied_buffer_slots;
        let replacement_id = replacement.id;
        source.slot.cursor.backing = replacement;
        source.slot.cursor.backing_registered = false;
        source.slot.cursor.backing_capability = None;
        let current_buffer_slots = super::source::occupied_source_buffer_slots(&source.slot.cursor);
        source.slot.occupied_buffer_slots = current_buffer_slots;
        for level in &mut self.rows {
            let Some(source_context) = level.source_context() else {
                continue;
            };
            if source_context.source() != id {
                continue;
            }
            level.set_source_context(Some(tex_state::packed_input::SourceContext::new(
                replacement_id,
                source_context.role(),
            )));
        }
        self.source_owner_swaps = self.source_owner_swaps.saturating_add(1);
        self.replace_source_buffer_slots(prior_buffer_slots, current_buffer_slots);
        true
    }

    /// External file or `\scantokens` context of the semantic top.
    #[inline(always)]
    pub(crate) fn current_source_context(&self) -> Option<tex_state::packed_input::SourceContext> {
        record_source_context_read();
        self.rows.last().and_then(InputLevel::source_context)
    }

    /// Mutates only lexer execution state without replacing line ownership.
    pub(crate) fn mutate_top_source_lex<R>(
        &mut self,
        mutate: impl FnOnce(InputLevelId, &mut SourceSlot) -> R,
    ) -> Option<R> {
        let InputLevel::Source(source) = self.rows.last_mut()? else {
            return None;
        };
        record_source_lex_slot_borrow();
        let identity = source.identity();
        Some(mutate(identity, &mut source.slot))
    }

    #[cfg(feature = "profiling")]
    pub(crate) fn set_top_token_retirement(
        &mut self,
        retirement: super::RetirementBehavior,
    ) -> bool {
        let Some(row) = self.rows.last_mut() else {
            return false;
        };
        let Some(cursor) = row.stored_common_mut() else {
            return false;
        };
        cursor.set_retirement(retirement);
        true
    }

    pub(crate) fn retain_top_v_template(&mut self) -> bool {
        let Some(row) = self.rows.last_mut() else {
            return false;
        };
        let Some(cursor) = row.stored_common_mut() else {
            return false;
        };
        cursor.set_retirement(super::RetirementBehavior::AwaitingVTemplateRetirement);
        cursor
            .frame
            .add_flags(tex_state::packed_input::InputFrameFlags::RETAIN_AT_END);
        true
    }

    pub(crate) fn extend_top_token_limit(
        &mut self,
        additional: u32,
        replay_cursor: super::ResidentReplayCursor,
    ) -> Option<bool> {
        let InputLevel::Resident(super::ResidentTokenRow {
            header,
            storage: super::ResidentTokenStorage::Replay { cursor, .. },
        }) = self.rows.last_mut()?
        else {
            return None;
        };
        *cursor = replay_cursor;
        Some(header.frame.extend_limit(additional).is_some())
    }

    #[cfg(feature = "profiling")]
    pub(crate) fn toggle_top_token_retirement(&mut self) -> bool {
        let Some(current) = self
            .rows
            .last()
            .and_then(|row| row.stored_common().map(|cursor| cursor.retirement()))
        else {
            return false;
        };
        let retirement = match current {
            super::RetirementBehavior::Pop => super::RetirementBehavior::StopAtEnd,
            _ => super::RetirementBehavior::Pop,
        };
        self.set_top_token_retirement(retirement)
    }

    pub(crate) fn push(&mut self, value: InputLevel) {
        assert!(
            !matches!(value, InputLevel::Source(_)),
            "source rows are admitted with their sole owner slot"
        );
        self.push_row(value);
    }

    fn push_row(&mut self, value: InputLevel) {
        self.row_admissions = self.row_admissions.saturating_add(1);
        if let InputLevel::Source(source) = &value {
            self.occupied_source_buffer_slots = self
                .occupied_source_buffer_slots
                .saturating_add(source.slot.occupied_buffer_slots);
        }
        self.rows.push(value);
    }

    pub(crate) fn pop_project<R>(
        &mut self,
        project: impl FnOnce(&InputLevel, Option<&SourceSlot>) -> R,
    ) -> Option<R> {
        let retired = self.rows.pop()?;
        let source = match &retired {
            InputLevel::Source(source) => Some(&*source.slot),
            _ => None,
        };
        let result = project(&retired, source);
        if let Some(source) = source {
            self.occupied_source_buffer_slots = self
                .occupied_source_buffer_slots
                .saturating_sub(source.occupied_buffer_slots);
        }
        Some(result)
    }

    /// Pops a non-source row already admitted as the resident semantic top.
    pub(super) fn pop_resident(&mut self, index: usize) {
        debug_assert_eq!(index.checked_add(1), Some(self.rows.len()));
        debug_assert!(!matches!(self.rows[index], InputLevel::Source(_)));
        self.rows.pop();
    }

    pub(super) fn resident_at(&self, index: usize) -> &InputLevel {
        debug_assert_eq!(index.checked_add(1), Some(self.rows.len()));
        &self.rows[index]
    }

    pub(crate) fn mutate_top_source_cursor<R>(
        &mut self,
        mutate: impl FnOnce(InputLevelId, &mut SourceSlot) -> R,
    ) -> Option<R> {
        self.mutate_top_source(|slot| slot.cursor.finish_line(), mutate)
    }

    pub(crate) fn mutate_top_source_every_eof<R>(
        &mut self,
        mutate: impl FnOnce(InputLevelId, &mut SourceSlot) -> R,
    ) -> Option<R> {
        self.mutate_top_source(
            |slot| {
                slot.cursor.finish_line();
                slot.every_eof = None;
            },
            mutate,
        )
    }

    pub(crate) fn mutate_top_source_backing<R>(
        &mut self,
        replacement: super::RegisteredSource,
        mutate: impl FnOnce(InputLevelId, &mut SourceSlot) -> R,
    ) -> Option<R> {
        self.mutate_top_source(
            |slot| {
                slot.cursor.backing = replacement;
                slot.cursor.backing_registered = false;
                slot.cursor.backing_capability = None;
                slot.cursor.finish_line();
            },
            mutate,
        )
    }

    fn mutate_top_source<R>(
        &mut self,
        prepare: impl FnOnce(&mut SourceSlot),
        mutate: impl FnOnce(InputLevelId, &mut SourceSlot) -> R,
    ) -> Option<R> {
        let InputLevel::Source(source) = self.rows.last_mut()? else {
            return None;
        };
        let identity = source.identity();
        let prior_buffer_slots = source.slot.occupied_buffer_slots;
        prepare(&mut source.slot);
        let result = mutate(identity, &mut source.slot);
        let current_buffer_slots = super::source::occupied_source_buffer_slots(&source.slot.cursor);
        source.slot.occupied_buffer_slots = current_buffer_slots;
        self.source_owner_swaps = self.source_owner_swaps.saturating_add(1);
        self.replace_source_buffer_slots(prior_buffer_slots, current_buffer_slots);
        Some(result)
    }

    pub(crate) fn as_slice(&self) -> &[InputLevel] {
        &self.rows
    }

    /// Exact occupied TeX source-buffer slots across all live source levels.
    #[inline(always)]
    pub(crate) const fn occupied_source_buffer_slots(&self) -> usize {
        self.occupied_source_buffer_slots
    }

    /// Exact occupied source-buffer slots below the current semantic top.
    #[inline(always)]
    pub(crate) fn occupied_source_buffer_slots_below_top(&self) -> usize {
        let top = self
            .top_source()
            .map_or(0, |(_, slot)| slot.occupied_buffer_slots);
        self.occupied_source_buffer_slots.saturating_sub(top)
    }

    pub(crate) fn retained_bytes(&self) -> usize {
        let source_slots = self
            .rows
            .iter()
            .filter(|level| matches!(level, InputLevel::Source(_)))
            .count()
            .saturating_mul(std::mem::size_of::<SourceSlot>());
        std::mem::size_of::<Self>()
            .saturating_add(
                self.rows
                    .capacity()
                    .saturating_mul(std::mem::size_of::<InputLevel>()),
            )
            .saturating_add(source_slots)
    }

    #[cfg(test)]
    pub(crate) const fn cursor_mutation_counters(&self) -> InputCursorMutationCounters {
        self.cursor_mutations
    }

    #[cfg(test)]
    pub(crate) fn reset_cursor_mutation_counters(&mut self) {
        self.cursor_mutations = InputCursorMutationCounters::default();
    }

    fn replace_source_buffer_slots(&mut self, prior: usize, current: usize) {
        self.occupied_source_buffer_slots = self
            .occupied_source_buffer_slots
            .saturating_sub(prior)
            .saturating_add(current);
    }

    fn refresh_occupied_source_buffer_slots(&mut self) {
        self.occupied_source_buffer_slots = self.rows.iter().fold(0, |total, level| {
            let InputLevel::Source(source) = level else {
                return total;
            };
            total.saturating_add(source.slot.occupied_buffer_slots)
        });
    }
}

/// The result of one plain resident run.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ResidentRun {
    /// Words admitted and appended.
    pub(crate) consumed: u32,
    /// The run ended at an input transition rather than a refused word: its
    /// frame is exhausted, or the next macro-body word is an out-parameter.
    /// The caller may settle it in place and run again.
    pub(crate) at_transition: bool,
}

impl crate::CommandState {
    /// Consumes the ordinary prefix of the active macro-body or argument span
    /// directly into a macro-argument writer or an open definition.
    pub(crate) fn consume_plain_resident_run(
        &mut self,
        writer: &mut impl crate::execution_scratch::PlainRunSink,
        fuel: &mut crate::fuel::CommandFuel,
        mut admission: crate::execution_scratch::ArgumentRunAdmission<'_, '_>,
    ) -> Result<ResidentRun, crate::CommandError> {
        let Some(InputLevel::Resident(row)) = self.roots.input.levels.rows.last_mut() else {
            return Ok(ResidentRun::default());
        };
        let scratch = &mut self.scratch;
        let position = row.header.frame.position();
        if position >= row.header.frame.limit() {
            return Ok(ResidentRun {
                consumed: 0,
                at_transition: true,
            });
        }
        let frame_remaining = (row.header.frame.limit() - position) as usize;
        admission = if row.header.frame.flags().contains(
            tex_state::packed_input::InputFrameFlags::SUPPRESS_EXPANDABLE_CONTROL_SEQUENCE,
        ) {
            admission.characters_only()
        } else {
            admission
        };
        let available = fuel.remaining().min(u64::from(u32::MAX)) as usize;
        if available == 0 {
            fuel.charge()?;
            unreachable!("zero remaining fuel must fail")
        }
        let mut body_run = false;
        let mut parameter_next = false;
        let (consumed, argument_source) = match &mut row.storage {
            super::ResidentTokenStorage::MacroBody(body) => {
                let mut append_error = None;
                let consumed = body.body.with_contiguous_span(|span| {
                    let bound = available.min(frame_remaining);
                    let count = span
                        .iter()
                        .take(bound)
                        .take_while(|word| admission.admits(word.get()))
                        .count();
                    parameter_next = count < bound
                        && span
                            .get(count)
                            .is_some_and(|word| word.get().out_parameter_slot().is_some());
                    if count != 0
                        && let Err(error) = writer.append_body_span(scratch, &span[..count])
                    {
                        append_error = Some(error);
                    }
                    count as u32
                });
                if append_error.is_some() {
                    return Err(crate::CommandError::input_invariant());
                }
                let consumed = consumed.unwrap_or(0);
                if consumed != 0 {
                    body_run = true;
                }
                (consumed, false)
            }
            super::ResidentTokenStorage::MacroArgument(argument) => {
                let consumed = writer
                    .append_argument_span(
                        scratch,
                        argument.range,
                        position,
                        &mut argument.origin_run,
                        available,
                        &mut admission,
                    )
                    .map_err(|_| crate::CommandError::input_invariant())?;
                (consumed, true)
            }
            _ => return Ok(ResidentRun::default()),
        };
        #[cfg(not(any(test, feature = "profiling")))]
        let _ = argument_source;
        if consumed == 0 {
            return Ok(ResidentRun {
                consumed: 0,
                at_transition: parameter_next,
            });
        }
        row.header
            .frame
            .advance_resident_run(consumed)
            .ok_or_else(crate::CommandError::input_invariant)?;
        if body_run {
            let super::ResidentTokenStorage::MacroBody(body) = &mut row.storage else {
                return Err(crate::CommandError::input_invariant());
            };
            let boundary = body
                .body
                .advance_current_run(consumed)
                .ok_or_else(crate::CommandError::input_invariant)?;
            if boundary && row.header.frame.position() < row.header.frame.limit() {
                body.body.advance_chunk_cold(row.header.frame.position());
            }
        }
        let exhausted = row.header.frame.position() >= row.header.frame.limit();
        if admission.brace_delta() != 0 {
            self.roots.alignment.align_state += admission.brace_delta();
        }
        fuel.charge_run(consumed)?;
        #[cfg(feature = "profiling")]
        fuel.record_raw_run(
            true,
            if argument_source {
                crate::fuel::RawDeliveryKind::MacroArgument
            } else {
                crate::fuel::RawDeliveryKind::StoredToken
            },
            consumed,
        );
        #[cfg(test)]
        {
            if argument_source {
                self.macro_kernel_counters.argument_words = self
                    .macro_kernel_counters
                    .argument_words
                    .saturating_add(u64::from(consumed));
                self.macro_kernel_counters.argument_cursor_advances = self
                    .macro_kernel_counters
                    .argument_cursor_advances
                    .saturating_add(1);
            } else {
                self.macro_kernel_counters.body_words = self
                    .macro_kernel_counters
                    .body_words
                    .saturating_add(u64::from(consumed));
                self.macro_kernel_counters.body_frame_advances = self
                    .macro_kernel_counters
                    .body_frame_advances
                    .saturating_add(1);
            }
        }
        Ok(ResidentRun {
            consumed,
            at_transition: parameter_next || exhausted,
        })
    }

    #[inline(always)]
    pub(crate) fn push_resident_parameter_cursor(
        &mut self,
        slot: u8,
        arguments: Option<crate::execution_scratch::ArgumentSetId>,
        active_source: Option<tex_state::packed_input::SourceContext>,
        observer: &mut Option<&mut dyn CommandObserver>,
    ) -> Result<(), ()> {
        if !(1..=9).contains(&slot) {
            return Err(());
        }
        let owner = arguments.ok_or(())?;
        let range = self
            .scratch
            .argument_range(owner, slot)
            .map_err(|_| ())?
            .ok_or(())?;
        let identity = InputLevelId(self.roots.input.next_level_identity);
        self.roots.input.next_level_identity = self.roots.input.next_level_identity.wrapping_add(1);
        let origin_run = self
            .scratch
            .admitted_argument_origin_run(range)
            .map_err(|_| ())?;
        self.stack_usage.input_stack = self
            .stack_usage
            .input_stack
            .max(self.roots.input.levels.len());
        let behavior = super::TokenBehavior::Parameter;
        let retirement = super::RetirementBehavior::Pop;
        let trace = super::ReplayTrace::MacroParameter { slot };
        let mut frame = super::packed_token_frame(
            identity,
            range.len() as usize,
            &behavior,
            retirement,
            &trace,
        );
        frame.set_source_context(active_source);
        self.roots
            .input
            .levels
            .push(InputLevel::Resident(super::ResidentTokenRow {
                header: super::TokenRowHeader::new(behavior, retirement, trace, frame),
                storage: super::ResidentTokenStorage::MacroArgument(
                    super::MacroArgumentCursor::new(range, slot, origin_run),
                ),
            }));
        if let Some(sink) = observer.as_deref_mut() {
            sink.committed(CommandObservation::Input(InputRecord {
                transition: InputTransition::Push,
                reason: InputReason::Parameter,
                source_name: None,
                source: None,
                level: identity.0,
                position: 0,
            }));
        }
        Ok(())
    }

    #[inline(always)]
    pub(crate) fn finish_resident_exhaustion(
        &mut self,
        resident_index: usize,
        identity: InputLevelId,
        observer: &mut Option<&mut dyn CommandObserver>,
        immediate_write_retirement: &mut Option<InputLevelId>,
    ) -> Result<Option<super::ResidentBoundary>, ()> {
        let retirement = self
            .retire_resident_ordinary_input(resident_index, observer, immediate_write_retirement)
            .map_err(|_| ())?;
        if self.input.levels.len() == resident_index + 1 {
            return Ok(Some(super::ResidentBoundary::TokenExhausted { identity }));
        }
        Ok(retirement.map(super::ResidentBoundary::ReplayCompleted))
    }

    pub(crate) fn settle_input_retirement(
        &mut self,
        retirement: super::InputRetirement,
        observer: &mut Option<&mut dyn CommandObserver>,
        immediate_write_retirement: &mut Option<InputLevelId>,
    ) -> Option<crate::CommandReplayEpisode> {
        self.settle_retirement(
            retirement.identity,
            retirement.action,
            Some(retirement.reason),
            retirement.name_class.zip(retirement.source),
            observer,
            immediate_write_retirement,
        )
    }

    #[inline(always)]
    pub(super) fn settle_resident_retirement(
        &mut self,
        identity: InputLevelId,
        action: super::InputRetirementAction,
        reason: Option<super::InputRetirementReason>,
        observer: &mut Option<&mut dyn CommandObserver>,
        immediate_write_retirement: &mut Option<InputLevelId>,
    ) -> Option<crate::CommandReplayEpisode> {
        debug_assert!(matches!(
            action,
            super::InputRetirementAction::TokenListPopped
                | super::InputRetirementAction::VTemplatePopped
        ));
        self.settle_retirement(
            identity,
            action,
            reason,
            None,
            observer,
            immediate_write_retirement,
        )
    }

    #[inline(always)]
    fn settle_retirement(
        &mut self,
        identity: InputLevelId,
        action: super::InputRetirementAction,
        retirement_reason: Option<super::InputRetirementReason>,
        source_context: Option<(super::SourceNameClass, tex_state::SourceId)>,
        observer: &mut Option<&mut dyn CommandObserver>,
        immediate_write_retirement: &mut Option<InputLevelId>,
    ) -> Option<crate::CommandReplayEpisode> {
        debug_assert!(observer.is_none() || retirement_reason.is_some());
        let write = *immediate_write_retirement == Some(identity);
        if write {
            *immediate_write_retirement = None;
        }
        if !matches!(action, super::InputRetirementAction::VTemplateRetained)
            && let Some(sink) = observer.as_deref_mut()
            && let Some(retirement_reason) = retirement_reason
        {
            let reason = if write {
                InputReason::Write
            } else {
                observed_retirement_reason(action, retirement_reason)
            };
            sink.committed(CommandObservation::Input(InputRecord {
                transition: if matches!(action, super::InputRetirementAction::TerminalStop) {
                    InputTransition::Stop
                } else {
                    InputTransition::Retire
                },
                reason,
                source_name: source_context.map(|(name, _)| name),
                source: source_context.map(|(_, source)| source),
                level: identity.0,
                position: 0,
            }));
        }
        if let Some(transition) = match retirement_reason {
            _ if matches!(action, super::InputRetirementAction::VTemplateRetained) => None,
            Some(super::InputRetirementReason::AlignmentUTemplate) => Some("u_template_retire"),
            Some(super::InputRetirementReason::AlignmentVTemplate) => Some("v_template_retire"),
            Some(super::InputRetirementReason::AlignmentOmitTemplate) => {
                Some("omit_template_retire")
            }
            _ => None,
        } && let Some(sink) = observer.as_deref_mut()
        {
            sink.committed(CommandObservation::Alignment(AlignmentRecord {
                transition,
                alignment: self
                    .roots
                    .alignment
                    .active_alignment
                    .map(|alignment| alignment.raw()),
                nesting: self.alignment_observation_nesting(),
                align_state: self.roots.alignment.align_state,
                delimiter: None,
                previous_align_state: None,
            }));
        }
        let popped = matches!(
            action,
            super::InputRetirementAction::SourcePopped
                | super::InputRetirementAction::TokenListPopped
                | super::InputRetirementAction::VTemplatePopped
        );
        if popped {
            let previous_align_state = self.roots.alignment.align_state;
            if self.roots.alignment.finish_u_template(identity)
                && let Some(sink) = observer.as_deref_mut()
            {
                sink.committed(CommandObservation::Alignment(AlignmentRecord {
                    transition: "state_change",
                    alignment: self
                        .roots
                        .alignment
                        .active_alignment
                        .map(|alignment| alignment.raw()),
                    nesting: self.alignment_observation_nesting(),
                    align_state: self.roots.alignment.align_state,
                    delimiter: None,
                    previous_align_state: Some(previous_align_state),
                }));
            }
        }
        popped.then(|| self.complete_replay(identity)).flatten()
    }
}

pub(crate) fn observed_retirement_reason(
    action: super::InputRetirementAction,
    reason: super::InputRetirementReason,
) -> InputReason {
    match (action, reason) {
        (
            super::InputRetirementAction::SourcePopped
            | super::InputRetirementAction::TerminalStop
            | super::InputRetirementAction::ReadLineEnded,
            _,
        ) => InputReason::Source,
        (_, super::InputRetirementReason::Backup) => InputReason::Backup,
        (_, super::InputRetirementReason::Macro) => InputReason::Macro,
        (_, super::InputRetirementReason::Parameter) => InputReason::Parameter,
        (_, super::InputRetirementReason::AlignmentUTemplate) => InputReason::AlignmentUTemplate,
        (
            _,
            super::InputRetirementReason::AlignmentVTemplate
            | super::InputRetirementReason::AlignmentOmitTemplate,
        ) => InputReason::AlignmentVTemplate,
        (_, super::InputRetirementReason::Recovery) => InputReason::Recovery,
        (_, super::InputRetirementReason::TokenList(stored)) => {
            crate::processor::stored_input_reason(stored)
        }
        (_, super::InputRetirementReason::Source) => InputReason::Source,
    }
}
