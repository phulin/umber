//! Reusable command execution scratch for macro argument matching and
//! bounded expression stacks.
//!
//! Macro matchers append directly into one reusable `Vec<TracedTokenWord>`
//! backed by a LIFO stack of sealed `MacroFrame`s and at most one pending
//! child match. Retirement truncates the shared word buffer back to the
//! frame's reclaim mark once no pending child sits above it.

use core::cell::Cell;
use core::num::NonZeroU64;

use tex_state::token::{Catcode, OriginId, TokenWord, TracedTokenWord};

use crate::command::HotCommand;
#[cfg(any(test, feature = "profiling"))]
use crate::token_collector::ClassifiedToken;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct ArgumentSetId(NonZeroU64);

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct MacroArgumentRange {
    frame: ArgumentSetId,
    start: u32,
    end: u32,
}

impl MacroArgumentRange {
    pub(crate) const fn len(self) -> u32 {
        self.end - self.start
    }

    pub(crate) const fn start(self) -> u32 {
        self.start
    }

    pub(crate) const fn end(self) -> u32 {
        self.end
    }
}

/// Exact coordinate of the one synchronous, unpublished argument set.
#[derive(Debug)]
pub(crate) struct PendingArgumentSet {
    frame: ArgumentSetId,
}

/// Exact TeX82 §394 facts established while one argument is collected.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct MacroArgumentFacts {
    rejects_non_long_paragraph: bool,
    removable_outer_group: bool,
}

impl MacroArgumentFacts {
    #[cfg(test)]
    pub(crate) const fn rejects_non_long_paragraph(self) -> bool {
        self.rejects_non_long_paragraph
    }

    pub(crate) const fn removable_outer_group(self) -> bool {
        self.removable_outer_group
    }
}

/// Stack-local writer for one pending macro argument.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct MacroArgumentWriter {
    owner: ArgumentSetId,
    slot: u8,
    start: u32,
    /// End of the published argument prefix. A delimiter candidate is
    /// already resident in the same buffer after this coordinate until it is
    /// revealed or truncated.
    visible_end: u32,
    cursor: crate::scanner_kernel::ScannerCursor,
    end_trim: u8,
    holdback_start: u32,
    holdback_len: u32,
}

impl MacroArgumentWriter {
    pub(crate) const fn brace_depth(&self) -> u32 {
        self.cursor.brace_depth()
    }

    pub(crate) const fn facts(&self) -> MacroArgumentFacts {
        MacroArgumentFacts {
            rejects_non_long_paragraph: self.cursor.rejects_non_long_paragraph(),
            removable_outer_group: self.cursor.removable_outer_group(),
        }
    }

    pub(crate) fn visible_len(&self) -> Result<usize, ScratchError> {
        self.visible_end
            .checked_sub(self.start)
            .and_then(|len| len.checked_sub(u32::from(self.end_trim)))
            .map(|len| len as usize)
            .ok_or(ScratchError::InvalidCoordinate)
    }

    pub(crate) fn strip_outer_group(&mut self) -> Result<(), ScratchError> {
        let collected = self
            .visible_end
            .checked_sub(self.start)
            .and_then(|len| len.checked_sub(u32::from(self.end_trim)))
            .ok_or(ScratchError::InvalidCoordinate)?;
        if collected < 2 {
            return Err(ScratchError::InvalidCoordinate);
        }
        self.start = self
            .start
            .checked_add(1)
            .ok_or(ScratchError::CapacityOverflow)?;
        self.end_trim = self
            .end_trim
            .checked_add(1)
            .ok_or(ScratchError::CapacityOverflow)?;
        Ok(())
    }

    fn end(&self) -> Result<u32, ScratchError> {
        if self.holdback_len == 0 {
            Ok(self.visible_end)
        } else {
            self.holdback_start
                .checked_add(self.holdback_len)
                .ok_or(ScratchError::CapacityOverflow)
        }
    }

    #[cfg(test)]
    fn set_end_trim(&mut self, trim: u8) {
        self.end_trim = trim;
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct PackedRange {
    start: u32,
    len: u32,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct PackedArgument {
    range: PackedRange,
    facts: MacroArgumentFacts,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct MacroFrame {
    id: ArgumentSetId,
    /// Word buffer cursor at which this match began.
    lane_mark: u32,
    /// Earliest word buffer cursor this frame may truncate to on retirement.
    /// Precedes `lane_mark` when a parent retires beneath a pending child.
    reclaim_mark: u32,
    arguments: [PackedArgument; 9],
    argument_count: u8,
    current_argument: Option<u8>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ScratchError {
    InvalidCoordinate,
    CapacityOverflow,
    AllocationFailed,
}

#[derive(Clone)]
pub(crate) struct MacroWords<'a> {
    words: core::slice::Iter<'a, TracedTokenWord>,
}

impl Iterator for MacroWords<'_> {
    type Item = TracedTokenWord;

    fn next(&mut self) -> Option<Self::Item> {
        self.words.next().copied()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.words.size_hint()
    }
}

impl ExactSizeIterator for MacroWords<'_> {}

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct ExecutionScratch {
    frames: Vec<MacroFrame>,
    pending: Option<MacroFrame>,
    words: Vec<TracedTokenWord>,
    next_serial: u64,
    transient_depth: u32,
    transient_retired_reclaim: Option<u32>,
    expression_frames: Vec<crate::scanners::ExpressionFrame>,
    #[cfg(test)]
    match_writer_admissions: u64,
    #[cfg(test)]
    match_writer_finalizations: u64,
    #[cfg(test)]
    match_writer_appends: u64,
    #[cfg(test)]
    match_writer_fact_updates: u64,
    #[cfg(test)]
    match_writer_slot_validations: u64,
    /// Successful matching should append and classify, never read its stored
    /// words back for paragraph or outer-group decisions.
    #[cfg(any(test, feature = "profiling"))]
    match_word_reads: Cell<u64>,
}

impl Default for ExecutionScratch {
    fn default() -> Self {
        Self {
            frames: Vec::new(),
            pending: None,
            words: Vec::new(),
            next_serial: 1,
            transient_depth: 0,
            transient_retired_reclaim: None,
            expression_frames: Vec::new(),
            #[cfg(test)]
            match_writer_admissions: 0,
            #[cfg(test)]
            match_writer_finalizations: 0,
            #[cfg(test)]
            match_writer_appends: 0,
            #[cfg(test)]
            match_writer_fact_updates: 0,
            #[cfg(test)]
            match_writer_slot_validations: 0,
            #[cfg(any(test, feature = "profiling"))]
            match_word_reads: Cell::new(0),
        }
    }
}

#[derive(Debug)]
pub(crate) struct ExecutionScratchTransientMark {
    depth: u32,
    frames: Vec<MacroFrame>,
    pending: Option<MacroFrame>,
    words_len: usize,
    next_serial: u64,
    transient_retired_reclaim: Option<u32>,
}

impl ExecutionScratch {
    /// Discards the bounded expression stack after a resource miss.
    pub(crate) fn unwind_resource_failure(&mut self) -> Result<(), ScratchError> {
        self.expression_frames.clear();
        Ok(())
    }

    pub(crate) fn expression_stack_len(&self) -> usize {
        self.expression_frames.len()
    }

    pub(crate) fn push_expression_frame(
        &mut self,
        frame: crate::scanners::ExpressionFrame,
    ) -> Result<(), ScratchError> {
        self.expression_frames
            .try_reserve(1)
            .map_err(|_| ScratchError::AllocationFailed)?;
        self.expression_frames.push(frame);
        Ok(())
    }

    pub(crate) fn pop_expression_frame(
        &mut self,
        mark: usize,
    ) -> Result<Option<crate::scanners::ExpressionFrame>, ScratchError> {
        if self.expression_frames.len() < mark {
            return Err(ScratchError::InvalidCoordinate);
        }
        Ok((self.expression_frames.len() > mark)
            .then(|| self.expression_frames.pop())
            .flatten())
    }

    pub(crate) fn truncate_expression_stack(&mut self, mark: usize) -> Result<(), ScratchError> {
        if self.expression_frames.len() < mark {
            return Err(ScratchError::InvalidCoordinate);
        }
        self.expression_frames.truncate(mark);
        Ok(())
    }

    pub(crate) fn begin_macro_match(&mut self) -> Result<PendingArgumentSet, ScratchError> {
        if self.pending.is_some() {
            return Err(ScratchError::InvalidCoordinate);
        }
        let serial = NonZeroU64::new(self.next_serial).ok_or(ScratchError::CapacityOverflow)?;
        let next_serial = self
            .next_serial
            .checked_add(1)
            .ok_or(ScratchError::CapacityOverflow)?;
        let lane_mark = self.words_len()?;
        let id = ArgumentSetId(serial);
        self.next_serial = next_serial;
        self.pending = Some(MacroFrame {
            id,
            lane_mark,
            reclaim_mark: lane_mark,
            arguments: [PackedArgument::default(); 9],
            argument_count: 0,
            current_argument: None,
        });
        Ok(PendingArgumentSet { frame: id })
    }

    pub(crate) fn begin_argument_writer(
        &mut self,
        matching: &PendingArgumentSet,
    ) -> Result<MacroArgumentWriter, ScratchError> {
        let start = self.words_len()?;
        let frame = self.pending_for_mut(matching.frame)?;
        if frame.current_argument.is_some() || frame.argument_count >= 9 {
            return Err(ScratchError::InvalidCoordinate);
        }
        let argument_slot = frame.argument_count;
        frame.current_argument = Some(argument_slot);
        #[cfg(test)]
        {
            self.match_writer_admissions = self.match_writer_admissions.saturating_add(1);
            self.match_writer_slot_validations =
                self.match_writer_slot_validations.saturating_add(1);
        }
        Ok(MacroArgumentWriter {
            owner: matching.frame,
            slot: argument_slot,
            start,
            visible_end: start,
            cursor: crate::scanner_kernel::ScannerCursor::default(),
            end_trim: 0,
            holdback_start: start,
            holdback_len: 0,
        })
    }

    #[cfg(any(test, feature = "profiling"))]
    #[inline]
    pub(crate) fn append_argument_token(
        &mut self,
        writer: &mut MacroArgumentWriter,
        token: ClassifiedToken,
        paragraph_checked: bool,
    ) -> Result<u32, ScratchError> {
        if writer.holdback_len != 0 {
            return Err(ScratchError::InvalidCoordinate);
        }
        let next_end = self.push_word(token.word())?;
        let brace_depth = writer.cursor.settle_argument(token, paragraph_checked);
        writer.visible_end = next_end;
        #[cfg(test)]
        {
            self.match_writer_appends = self.match_writer_appends.saturating_add(1);
            self.match_writer_fact_updates = self.match_writer_fact_updates.saturating_add(1);
        }
        Ok(brace_depth)
    }

    #[inline(always)]
    pub(crate) fn append_hot_delivery(
        &mut self,
        writer: &mut MacroArgumentWriter,
        delivery: &HotCommand,
        paragraph_checked: bool,
        paragraph_token: Option<TokenWord>,
    ) -> Result<u32, ScratchError> {
        if writer.holdback_len != 0 {
            return Err(ScratchError::InvalidCoordinate);
        }
        let spelling = delivery.spelling();
        debug_assert_eq!(spelling.origin(), delivery.origin());
        let next_end = self.push_word(spelling)?;
        let brace_depth = writer.cursor.settle_argument_word(
            delivery.spelling_word(),
            paragraph_checked && delivery.is_paragraph_spelling(paragraph_token),
        );
        writer.visible_end = next_end;
        #[cfg(test)]
        {
            self.match_writer_appends = self.match_writer_appends.saturating_add(1);
            self.match_writer_fact_updates = self.match_writer_fact_updates.saturating_add(1);
        }
        Ok(brace_depth)
    }

    pub(crate) fn append_plain_argument_cell_span(
        &mut self,
        writer: &mut MacroArgumentWriter,
        words: &[Cell<TokenWord>],
        origin: OriginId,
    ) -> Result<(), ScratchError> {
        if writer.holdback_len != 0 {
            return Err(ScratchError::InvalidCoordinate);
        }
        self.reserve_words(words.len())?;
        for word in words {
            let token_word = word.get();
            self.words
                .push(TracedTokenWord::from_parts(token_word, origin));
            writer.cursor.settle_argument_word(token_word, false);
        }
        writer.visible_end = self.words_len()?;
        Ok(())
    }

    pub(crate) fn append_plain_from_argument_span(
        &mut self,
        source: MacroArgumentRange,
        position: u32,
        _origin_run: &mut u32,
        writer: &mut MacroArgumentWriter,
        limit: usize,
        admission: &mut ArgumentRunAdmission<'_, '_>,
    ) -> Result<u32, ScratchError> {
        if writer.holdback_len != 0 {
            return Err(ScratchError::InvalidCoordinate);
        }
        let start = source
            .start
            .checked_add(position)
            .ok_or(ScratchError::CapacityOverflow)?;
        let limit = u32::try_from(limit).unwrap_or(u32::MAX);
        let mut consumed = 0_u32;
        while consumed < limit {
            let absolute = start
                .checked_add(consumed)
                .ok_or(ScratchError::CapacityOverflow)?;
            if absolute >= source.end {
                break;
            }
            let traced = *self
                .words
                .get(absolute as usize)
                .ok_or(ScratchError::InvalidCoordinate)?;
            let word = traced.token_word();
            if !admission.admits(word) {
                break;
            }
            self.push_word(traced)?;
            writer.cursor.settle_argument_word(word, false);
            consumed += 1;
        }
        writer.visible_end = self.words_len()?;
        Ok(consumed)
    }

    pub(crate) fn visit_plain_from_argument_span<E>(
        &self,
        source: MacroArgumentRange,
        position: u32,
        _origin_run: &mut u32,
        limit: usize,
        admission: &mut ArgumentRunAdmission<'_, '_>,
        mut visit: impl FnMut(TokenWord) -> Result<(), E>,
    ) -> Result<u32, ScratchError> {
        let start = source
            .start
            .checked_add(position)
            .ok_or(ScratchError::CapacityOverflow)?;
        let limit = u32::try_from(limit).unwrap_or(u32::MAX);
        let mut consumed = 0_u32;
        while consumed < limit {
            let absolute = start
                .checked_add(consumed)
                .ok_or(ScratchError::CapacityOverflow)?;
            if absolute >= source.end {
                break;
            }
            let word = self
                .words
                .get(absolute as usize)
                .ok_or(ScratchError::InvalidCoordinate)?
                .token_word();
            if !admission.admits(word) {
                break;
            }
            visit(word).map_err(|_| ScratchError::InvalidCoordinate)?;
            consumed += 1;
        }
        Ok(consumed)
    }

    #[inline(always)]
    pub(crate) fn append_delimiter_word(
        &mut self,
        writer: &mut MacroArgumentWriter,
        spelling: TracedTokenWord,
    ) -> Result<(), ScratchError> {
        if writer.holdback_len == 0 {
            writer.holdback_start = writer.visible_end;
        }
        self.push_word(spelling)?;
        writer.holdback_len = writer
            .holdback_len
            .checked_add(1)
            .ok_or(ScratchError::CapacityOverflow)?;
        #[cfg(test)]
        {
            self.match_writer_appends = self.match_writer_appends.saturating_add(1);
        }
        Ok(())
    }

    pub(crate) fn reveal_delimiter_words(
        &mut self,
        writer: &mut MacroArgumentWriter,
        count: u32,
    ) -> Result<(), ScratchError> {
        if count > writer.holdback_len {
            return Err(ScratchError::InvalidCoordinate);
        }
        let end = writer
            .holdback_start
            .checked_add(count)
            .ok_or(ScratchError::CapacityOverflow)?;
        let mut absolute = writer.visible_end;
        while absolute < end {
            let spelling = self
                .words
                .get(absolute as usize)
                .copied()
                .ok_or(ScratchError::InvalidCoordinate)?;
            // A delimiter prefix is deliberately not reclassified as a
            // paragraph after a mismatch (TeX82 `paragraph delimiter prefix`).
            writer
                .cursor
                .settle_argument_word(spelling.token_word(), false);
            absolute += 1;
            #[cfg(test)]
            {
                self.match_writer_fact_updates = self.match_writer_fact_updates.saturating_add(1);
            }
        }
        writer.visible_end = end;
        writer.holdback_start = end;
        writer.holdback_len -= count;
        Ok(())
    }

    pub(crate) fn truncate_delimiter_suffix(
        &mut self,
        writer: &mut MacroArgumentWriter,
    ) -> Result<(), ScratchError> {
        let holdback_end = writer
            .holdback_start
            .checked_add(writer.holdback_len)
            .ok_or(ScratchError::CapacityOverflow)?;
        if holdback_end != self.words_len()? {
            return Err(ScratchError::InvalidCoordinate);
        }
        self.words.truncate(writer.holdback_start as usize);
        writer.visible_end = writer.holdback_start;
        writer.holdback_len = 0;
        Ok(())
    }

    pub(crate) fn match_words(
        &self,
        writer: &MacroArgumentWriter,
    ) -> Result<MacroWords<'_>, ScratchError> {
        let visible_end = writer
            .visible_end
            .checked_sub(u32::from(writer.end_trim))
            .ok_or(ScratchError::InvalidCoordinate)?;
        let writer_end = writer.end()?;
        if visible_end < writer.start
            || writer.visible_end > writer_end
            || (writer_end as usize) > self.words.len()
        {
            return Err(ScratchError::InvalidCoordinate);
        }
        Ok(MacroWords {
            words: self.words[writer.start as usize..visible_end as usize].iter(),
        })
    }

    pub(crate) fn publish_argument(
        &mut self,
        writer: MacroArgumentWriter,
    ) -> Result<(), ScratchError> {
        let words_len = self.words_len()?;
        let frame = self.pending_for_mut(writer.owner)?;
        if frame.current_argument != Some(writer.slot) || frame.argument_count != writer.slot {
            return Err(ScratchError::InvalidCoordinate);
        }
        if writer.holdback_len != 0 || writer.visible_end != words_len {
            return Err(ScratchError::InvalidCoordinate);
        }
        let range_len = writer
            .visible_end
            .checked_sub(writer.start)
            .and_then(|len| len.checked_sub(u32::from(writer.end_trim)))
            .ok_or(ScratchError::InvalidCoordinate)?;
        frame.arguments[usize::from(writer.slot)] = PackedArgument {
            range: PackedRange {
                start: writer.start,
                len: range_len,
            },
            facts: writer.facts(),
        };
        frame.current_argument = None;
        frame.argument_count += 1;
        #[cfg(test)]
        {
            self.match_writer_finalizations = self.match_writer_finalizations.saturating_add(1);
            self.match_writer_slot_validations =
                self.match_writer_slot_validations.saturating_add(1);
        }
        Ok(())
    }

    pub(crate) fn delimiter_prefix_len(
        &self,
        writer: &MacroArgumentWriter,
    ) -> Result<usize, ScratchError> {
        usize::try_from(writer.holdback_len).map_err(|_| ScratchError::CapacityOverflow)
    }

    pub(crate) fn delimiter_prefix_word(
        &self,
        writer: &MacroArgumentWriter,
        index: usize,
    ) -> Result<TracedTokenWord, ScratchError> {
        if index
            >= usize::try_from(writer.holdback_len).map_err(|_| ScratchError::CapacityOverflow)?
        {
            return Err(ScratchError::InvalidCoordinate);
        }
        let absolute = writer
            .holdback_start
            .checked_add(u32::try_from(index).map_err(|_| ScratchError::CapacityOverflow)?)
            .ok_or(ScratchError::CapacityOverflow)?;
        self.words
            .get(absolute as usize)
            .copied()
            .ok_or(ScratchError::InvalidCoordinate)
    }

    pub(crate) fn delimiter_prefix_words<'a>(
        &'a self,
        writer: &'a MacroArgumentWriter,
    ) -> Result<MacroWords<'a>, ScratchError> {
        let end = writer
            .holdback_start
            .checked_add(writer.holdback_len)
            .ok_or(ScratchError::CapacityOverflow)?;
        let slice = self
            .words
            .get(writer.holdback_start as usize..end as usize)
            .ok_or(ScratchError::InvalidCoordinate)?;
        Ok(MacroWords {
            words: slice.iter(),
        })
    }

    pub(crate) fn commit_macro_match(
        &mut self,
        matching: PendingArgumentSet,
    ) -> Result<ArgumentSetId, ScratchError> {
        let frame = self.pending_for(matching.frame)?;
        if frame.current_argument.is_some() {
            return Err(ScratchError::InvalidCoordinate);
        }
        self.frames
            .try_reserve(1)
            .map_err(|_| ScratchError::AllocationFailed)?;
        let frame = self.pending.take().expect("validated pending frame exists");
        self.frames.push(frame);
        Ok(matching.frame)
    }

    pub(crate) fn discard_macro_match(
        &mut self,
        matching: PendingArgumentSet,
    ) -> Result<(), ScratchError> {
        self.pending_for(matching.frame)?;
        let frame = self.pending.take().expect("validated pending frame exists");
        self.reclaim_words_to(frame.reclaim_mark);
        Ok(())
    }

    pub(crate) fn release_argument_set(
        &mut self,
        frame: ArgumentSetId,
    ) -> Result<(), ScratchError> {
        if self.frames.last().is_none_or(|top| top.id != frame) {
            return Err(ScratchError::InvalidCoordinate);
        }
        let popped = self.frames.pop().expect("validated top frame exists");
        if let Some(pending) = self.pending.as_mut() {
            pending.reclaim_mark = pending.reclaim_mark.min(popped.reclaim_mark);
        } else {
            self.reclaim_words_to(popped.reclaim_mark);
        }
        Ok(())
    }

    pub(crate) fn argument_count(&self, frame: ArgumentSetId) -> Result<usize, ScratchError> {
        Ok(self.sealed_frame(frame)?.argument_count as usize)
    }

    pub(crate) fn argument_range(
        &self,
        frame: ArgumentSetId,
        slot: u8,
    ) -> Result<Option<MacroArgumentRange>, ScratchError> {
        if !(1..=9).contains(&slot) {
            return Err(ScratchError::InvalidCoordinate);
        }
        let owner = self.sealed_frame(frame)?;
        if slot > owner.argument_count {
            return Ok(None);
        }
        let range = owner.arguments[usize::from(slot - 1)].range;
        let end = range
            .start
            .checked_add(range.len)
            .filter(|end| (*end as usize) <= self.words.len())
            .ok_or(ScratchError::InvalidCoordinate)?;
        if range.start < owner.lane_mark {
            return Err(ScratchError::InvalidCoordinate);
        }
        Ok(Some(MacroArgumentRange {
            frame,
            start: range.start,
            end,
        }))
    }

    #[cfg(test)]
    pub(crate) fn argument_facts(
        &self,
        range: MacroArgumentRange,
    ) -> Result<MacroArgumentFacts, ScratchError> {
        Ok(self.sealed_argument(range)?.facts)
    }

    #[cfg(test)]
    pub(crate) fn argument_len(&self, range: MacroArgumentRange) -> Result<usize, ScratchError> {
        self.sealed_argument(range)?;
        Ok(range.end.saturating_sub(range.start) as usize)
    }

    #[cfg(test)]
    pub(crate) fn argument_word(
        &self,
        range: MacroArgumentRange,
        index: usize,
    ) -> Result<TracedTokenWord, ScratchError> {
        self.argument_word_ref(range, index)
    }

    #[cfg(test)]
    pub(crate) fn argument_word_ref(
        &self,
        range: MacroArgumentRange,
        index: usize,
    ) -> Result<TracedTokenWord, ScratchError> {
        self.sealed_argument(range)?;
        self.admitted_argument_word(range, index)
    }

    pub(crate) fn admitted_argument_word(
        &self,
        range: MacroArgumentRange,
        index: usize,
    ) -> Result<TracedTokenWord, ScratchError> {
        let absolute = range
            .start
            .checked_add(u32::try_from(index).map_err(|_| ScratchError::CapacityOverflow)?)
            .ok_or(ScratchError::CapacityOverflow)?;
        if absolute >= range.end {
            return Err(ScratchError::InvalidCoordinate);
        }
        self.words
            .get(absolute as usize)
            .copied()
            .ok_or(ScratchError::InvalidCoordinate)
    }

    #[cfg(any(test, feature = "profiling"))]
    pub(crate) fn admitted_argument_word_at(
        &self,
        range: MacroArgumentRange,
        absolute: u32,
    ) -> Result<TracedTokenWord, ScratchError> {
        if absolute < range.start || absolute >= range.end {
            return Err(ScratchError::InvalidCoordinate);
        }
        self.words
            .get(absolute as usize)
            .copied()
            .ok_or(ScratchError::InvalidCoordinate)
    }

    pub(crate) fn admitted_argument_origin_run(
        &self,
        range: MacroArgumentRange,
    ) -> Result<u32, ScratchError> {
        if range.start <= range.end && (range.end as usize) <= self.words.len() {
            Ok(0)
        } else {
            Err(ScratchError::InvalidCoordinate)
        }
    }

    #[inline(always)]
    pub(crate) fn admitted_argument_parts_at_sequential(
        &self,
        absolute: u32,
        _origin_run: &mut u32,
    ) -> Option<(TokenWord, OriginId)> {
        let word = *self.words.get(absolute as usize)?;
        Some((word.token_word(), word.origin()))
    }

    pub(crate) fn argument_word_len(&self) -> usize {
        self.words.len()
    }

    pub(crate) fn frame_len(&self) -> usize {
        self.frames.len()
    }

    pub(crate) fn active_argument_set(&self) -> Option<ArgumentSetId> {
        self.frames.last().map(|frame| frame.id)
    }

    pub(crate) fn begin_transient(&mut self) -> ExecutionScratchTransientMark {
        self.transient_depth = self
            .transient_depth
            .checked_add(1)
            .expect("nested scratch rollback depth is bounded");
        ExecutionScratchTransientMark {
            depth: self.transient_depth,
            frames: self.frames.clone(),
            pending: self.pending.clone(),
            words_len: self.words.len(),
            next_serial: self.next_serial,
            transient_retired_reclaim: self.transient_retired_reclaim,
        }
    }

    pub(crate) fn rollback_transient(
        &mut self,
        mark: ExecutionScratchTransientMark,
    ) -> Result<(), ScratchError> {
        if mark.depth != self.transient_depth || mark.words_len > self.words.len() {
            return Err(ScratchError::InvalidCoordinate);
        }
        self.words.truncate(mark.words_len);
        self.frames = mark.frames;
        self.pending = mark.pending;
        self.next_serial = mark.next_serial;
        self.transient_retired_reclaim = mark.transient_retired_reclaim;
        self.transient_depth -= 1;
        Ok(())
    }

    pub(crate) fn commit_transient(
        &mut self,
        mark: ExecutionScratchTransientMark,
    ) -> Result<(), ScratchError> {
        if mark.depth != self.transient_depth {
            return Err(ScratchError::InvalidCoordinate);
        }
        self.transient_depth -= 1;
        if self.transient_depth == 0
            && let Some(reclaim_mark) = self.transient_retired_reclaim.take()
            && self
                .frames
                .iter()
                .chain(&self.pending)
                .all(|frame| frame.lane_mark < reclaim_mark)
        {
            self.words.truncate(reclaim_mark as usize);
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn retained_slot_len(&self) -> usize {
        self.frames.len() + usize::from(self.pending.is_some())
    }

    #[cfg(all(test, feature = "profiling"))]
    pub(crate) fn retained_word_capacity(&self) -> usize {
        self.words.capacity()
    }

    pub(crate) fn is_quiescent(&self) -> bool {
        self.frames.is_empty() && self.pending.is_none()
    }

    #[cfg(test)]
    pub(crate) const fn physical_macro_word_copies(&self) -> u64 {
        0
    }

    #[cfg(test)]
    pub(crate) const fn match_writer_operations(&self) -> (u64, u64, u64, u64, u64) {
        (
            self.match_writer_admissions,
            self.match_writer_appends,
            self.match_writer_fact_updates,
            self.match_writer_finalizations,
            self.match_writer_slot_validations,
        )
    }

    #[cfg(any(test, feature = "profiling"))]
    pub(crate) fn match_word_reads(&self) -> u64 {
        self.match_word_reads.get()
    }

    fn words_len(&self) -> Result<u32, ScratchError> {
        u32::try_from(self.words.len()).map_err(|_| ScratchError::CapacityOverflow)
    }

    fn reserve_words(&mut self, additional: usize) -> Result<(), ScratchError> {
        let next_len = self
            .words
            .len()
            .checked_add(additional)
            .ok_or(ScratchError::CapacityOverflow)?;
        u32::try_from(next_len).map_err(|_| ScratchError::CapacityOverflow)?;
        self.words
            .try_reserve(additional)
            .map_err(|_| ScratchError::AllocationFailed)
    }

    #[inline(always)]
    fn push_word(&mut self, word: TracedTokenWord) -> Result<u32, ScratchError> {
        let next_len = self
            .words
            .len()
            .checked_add(1)
            .and_then(|len| u32::try_from(len).ok())
            .ok_or(ScratchError::CapacityOverflow)?;
        if self.words.len() == self.words.capacity() {
            self.words
                .try_reserve(1)
                .map_err(|_| ScratchError::AllocationFailed)?;
        }
        self.words.push(word);
        Ok(next_len)
    }

    fn reclaim_words_to(&mut self, mark: u32) {
        if self.transient_depth == 0 {
            self.words.truncate(mark as usize);
        } else {
            self.transient_retired_reclaim = Some(
                self.transient_retired_reclaim
                    .map_or(mark, |prev| prev.min(mark)),
            );
        }
    }

    fn pending_for(&self, frame: ArgumentSetId) -> Result<&MacroFrame, ScratchError> {
        self.pending
            .as_ref()
            .filter(|pending| pending.id == frame)
            .ok_or(ScratchError::InvalidCoordinate)
    }

    fn pending_for_mut(&mut self, frame: ArgumentSetId) -> Result<&mut MacroFrame, ScratchError> {
        self.pending
            .as_mut()
            .filter(|pending| pending.id == frame)
            .ok_or(ScratchError::InvalidCoordinate)
    }

    fn sealed_frame(&self, frame: ArgumentSetId) -> Result<&MacroFrame, ScratchError> {
        self.frames
            .iter()
            .rev()
            .find(|candidate| candidate.id == frame)
            .ok_or(ScratchError::InvalidCoordinate)
    }

    #[cfg(test)]
    fn sealed_argument(&self, range: MacroArgumentRange) -> Result<&PackedArgument, ScratchError> {
        let frame = self.sealed_frame(range.frame)?;
        frame.arguments[..usize::from(frame.argument_count)]
            .iter()
            .find(|argument| {
                argument.range.start == range.start
                    && argument.range.start.checked_add(argument.range.len) == Some(range.end)
            })
            .ok_or(ScratchError::InvalidCoordinate)
    }
}

/// Destination of one batched run of plain resident words.
pub(crate) trait PlainRunSink {
    fn append_body_span(
        &mut self,
        scratch: &mut ExecutionScratch,
        words: &[Cell<TokenWord>],
    ) -> Result<(), ScratchError>;

    fn append_argument_span(
        &mut self,
        scratch: &mut ExecutionScratch,
        source: MacroArgumentRange,
        position: u32,
        origin_run: &mut u32,
        limit: usize,
        admission: &mut ArgumentRunAdmission<'_, '_>,
    ) -> Result<u32, ScratchError>;
}

impl PlainRunSink for MacroArgumentWriter {
    fn append_body_span(
        &mut self,
        scratch: &mut ExecutionScratch,
        words: &[Cell<TokenWord>],
    ) -> Result<(), ScratchError> {
        scratch.append_plain_argument_cell_span(self, words, OriginId::UNKNOWN)
    }

    fn append_argument_span(
        &mut self,
        scratch: &mut ExecutionScratch,
        source: MacroArgumentRange,
        position: u32,
        origin_run: &mut u32,
        limit: usize,
        admission: &mut ArgumentRunAdmission<'_, '_>,
    ) -> Result<u32, ScratchError> {
        scratch
            .append_plain_from_argument_span(source, position, origin_run, self, limit, admission)
    }
}

/// Writes a plain run into an open definition's replacement text and tracks
/// the net brace depth the run's interior groups leave behind.
pub(crate) struct DefinitionReplacementSink<'w> {
    pub(crate) writer: &'w mut tex_state::DefinitionBuildWriter,
    pub(crate) depth_delta: i32,
}

impl DefinitionReplacementSink<'_> {
    #[inline(always)]
    fn push(&mut self, word: TokenWord) -> Result<(), tex_state::DefinitionBuildError> {
        self.depth_delta += match word.literal_catcode() {
            Some(Catcode::BeginGroup) => 1,
            Some(Catcode::EndGroup) => -1,
            _ => 0,
        };
        self.writer.push_replacement(word)
    }
}

impl PlainRunSink for DefinitionReplacementSink<'_> {
    fn append_body_span(
        &mut self,
        _: &mut ExecutionScratch,
        words: &[Cell<TokenWord>],
    ) -> Result<(), ScratchError> {
        words
            .iter()
            .try_for_each(|word| self.push(word.get()))
            .map_err(|_| ScratchError::InvalidCoordinate)
    }

    fn append_argument_span(
        &mut self,
        scratch: &mut ExecutionScratch,
        source: MacroArgumentRange,
        position: u32,
        origin_run: &mut u32,
        limit: usize,
        admission: &mut ArgumentRunAdmission<'_, '_>,
    ) -> Result<u32, ScratchError> {
        scratch.visit_plain_from_argument_span(
            source,
            position,
            origin_run,
            limit,
            admission,
            |word| self.push(word),
        )
    }
}

/// Appends a plain run of literal characters to a `\csname` name.
pub(crate) struct CsnameNameSink<'n> {
    pub(crate) name: &'n mut String,
}

impl CsnameNameSink<'_> {
    #[inline(always)]
    fn push(&mut self, word: TokenWord) -> Result<(), ScratchError> {
        self.name
            .push(word.literal_char().ok_or(ScratchError::InvalidCoordinate)?);
        Ok(())
    }
}

impl PlainRunSink for CsnameNameSink<'_> {
    fn append_body_span(
        &mut self,
        _: &mut ExecutionScratch,
        words: &[Cell<TokenWord>],
    ) -> Result<(), ScratchError> {
        words.iter().try_for_each(|word| self.push(word.get()))
    }

    fn append_argument_span(
        &mut self,
        scratch: &mut ExecutionScratch,
        source: MacroArgumentRange,
        position: u32,
        origin_run: &mut u32,
        limit: usize,
        admission: &mut ArgumentRunAdmission<'_, '_>,
    ) -> Result<u32, ScratchError> {
        scratch.visit_plain_from_argument_span(
            source,
            position,
            origin_run,
            limit,
            admission,
            |word| self.push(word),
        )
    }
}

#[derive(Clone, Copy)]
pub(crate) struct ArgumentRunAdmission<'a, 'admission> {
    state: Option<&'a tex_state::CommandContext<'admission>>,
    paragraph_token: Option<TokenWord>,
    stop_word: Option<TokenWord>,
    depth: u32,
    /// The lowest depth a closing brace may leave: 1 inside an undelimited
    /// argument's group, whose final brace ends the argument, and 0 for a
    /// delimited argument.
    close_floor: u32,
    brace_delta: i32,
    /// A macro definition's replacement text gives §479 meaning to parameter
    /// characters, so its runs stop before them.
    stop_at_parameter: bool,
    /// An undelimited argument's run may admit the word that completes the
    /// argument: its sole token at depth zero, or the brace closing its
    /// group. `closed` then refuses every later word.
    completes_undelimited: bool,
    closed: bool,
}

impl<'a, 'admission> ArgumentRunAdmission<'a, 'admission> {
    pub(crate) const fn with_commands(
        state: &'a tex_state::CommandContext<'admission>,
        paragraph_token: Option<TokenWord>,
        stop_word: Option<TokenWord>,
        depth: u32,
        close_floor: u32,
    ) -> Self {
        Self {
            state: Some(state),
            paragraph_token,
            stop_word,
            depth,
            close_floor,
            brace_delta: 0,
            stop_at_parameter: false,
            completes_undelimited: false,
            closed: false,
        }
    }

    pub(crate) const fn characters() -> Self {
        Self {
            state: None,
            paragraph_token: None,
            stop_word: None,
            depth: 0,
            close_floor: 0,
            brace_delta: 0,
            stop_at_parameter: false,
            completes_undelimited: false,
            closed: false,
        }
    }

    pub(crate) const fn completing_undelimited(self) -> Self {
        Self {
            completes_undelimited: true,
            ..self
        }
    }

    pub(crate) const fn stopping_at_parameters(self, stop: bool) -> Self {
        Self {
            stop_at_parameter: stop,
            ..self
        }
    }

    pub(crate) const fn characters_only(self) -> Self {
        Self {
            state: None,
            ..self
        }
    }

    pub(crate) const fn brace_delta(&self) -> i32 {
        self.brace_delta
    }

    #[inline(always)]
    pub(crate) fn admits(&mut self, word: TokenWord) -> bool {
        if self.closed || (self.depth == 0 && Some(word) == self.stop_word) {
            return false;
        }
        let admitted = match word.literal_catcode() {
            Some(Catcode::BeginGroup) if self.state.is_some() => {
                self.depth += 1;
                self.brace_delta += 1;
                return true;
            }
            Some(Catcode::EndGroup)
                if self.state.is_some()
                    && (self.depth > self.close_floor
                        || (self.completes_undelimited && self.depth == 1)) =>
            {
                self.depth -= 1;
                self.brace_delta -= 1;
                true
            }
            Some(Catcode::Space) if self.completes_undelimited && self.depth == 0 => false,
            Some(Catcode::BeginGroup | Catcode::EndGroup | Catcode::AlignmentTab) => false,
            Some(Catcode::Parameter) => !self.stop_at_parameter,
            Some(Catcode::Active) => self.admits_command(word),
            Some(_) => true,
            None => {
                word.is_control_sequence()
                    && Some(word) != self.paragraph_token
                    && self.admits_command(word)
            }
        };
        self.closed = admitted && self.completes_undelimited && self.depth == 0;
        admitted
    }

    #[inline(always)]
    fn admits_command(&self, word: TokenWord) -> bool {
        let Some(state) = self.state else {
            return false;
        };
        let mut probe = OuterMeaningProbe { outer: false };
        state.write_packed_token_command_into(word, &mut probe);
        !probe.outer
    }
}

/// Records only whether a resolved meaning is §336's outer class.
struct OuterMeaningProbe {
    outer: bool,
}

impl tex_state::token::PackedCommandTarget for OuterMeaningProbe {
    #[inline(always)]
    fn write_control_sequence(&mut self, _: Option<tex_state::interner::Symbol>) {}

    #[inline(always)]
    fn write_static_meaning_word(&mut self, word: u64) {
        self.outer = word == tex_state::meaning::Meaning::END_TEMPLATE_WORD;
    }

    #[inline(always)]
    fn write_font_meaning(&mut self, _: tex_state::ids::FontId) {
        self.outer = false;
    }

    #[inline(always)]
    fn write_macro_meaning(
        &mut self,
        flags: tex_state::meaning::MeaningFlags,
        _: tex_state::DefinitionRef,
    ) {
        self.outer = flags.contains(tex_state::meaning::MeaningFlags::OUTER);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tex_state::token::{Catcode, OriginId, Token, TokenWord};

    const LARGE_ARGUMENT_WORDS: usize = 4_096;

    fn word(ch: char) -> TracedTokenWord {
        TracedTokenWord::pack(
            Token::Char {
                ch,
                cat: Catcode::Other,
            },
            OriginId::UNKNOWN,
        )
    }

    fn brace(ch: char, cat: Catcode) -> TracedTokenWord {
        TracedTokenWord::pack(Token::Char { ch, cat }, OriginId::UNKNOWN)
    }

    fn seal_argument(
        scratch: &mut ExecutionScratch,
        words: impl IntoIterator<Item = TracedTokenWord>,
    ) -> ArgumentSetId {
        let matching = scratch.begin_macro_match().expect("macro match");
        let mut buffer = scratch
            .begin_argument_writer(&matching)
            .expect("argument buffer");
        for word in words {
            scratch
                .append_argument_token(&mut buffer, ClassifiedToken::from_word(word, None), true)
                .expect("argument word");
        }
        scratch.publish_argument(buffer).expect("argument range");
        scratch.commit_macro_match(matching).expect("sealed frame")
    }

    #[test]
    fn foreign_pending_handle_is_rejected_without_mutating_the_pending_frame() {
        let mut foreign_scratch = ExecutionScratch::default();
        let first_foreign = foreign_scratch
            .begin_macro_match()
            .expect("first foreign match");
        foreign_scratch
            .discard_macro_match(first_foreign)
            .expect("first foreign discard");
        let foreign = foreign_scratch
            .begin_macro_match()
            .expect("second foreign match");

        let mut scratch = ExecutionScratch::default();
        let matching = scratch.begin_macro_match().expect("local match");
        let before = scratch.pending.clone();
        assert_eq!(
            scratch.commit_macro_match(foreign),
            Err(ScratchError::InvalidCoordinate)
        );
        assert_eq!(scratch.pending, before);
        scratch
            .discard_macro_match(matching)
            .expect("local discard");
    }

    #[test]
    fn unfinished_argument_rejects_commit_before_sealing_or_depth_change() {
        let mut scratch = ExecutionScratch::default();
        let matching = scratch.begin_macro_match().expect("macro match");
        let _writer = scratch
            .begin_argument_writer(&matching)
            .expect("unfinished argument writer");
        let before = scratch.pending.clone();
        assert_eq!(
            scratch.commit_macro_match(matching),
            Err(ScratchError::InvalidCoordinate)
        );
        assert_eq!(scratch.pending, before);
        assert_eq!(scratch.frame_len(), 0);
    }

    #[test]
    fn large_argument_seals_and_replays_sequentially() {
        let mut scratch = ExecutionScratch::default();
        let expected = (0..(LARGE_ARGUMENT_WORDS * 2 + 3))
            .map(|index| word(char::from(b'a' + (index % 26) as u8)))
            .collect::<Vec<_>>();
        let frame = seal_argument(&mut scratch, expected.iter().copied());
        let range = scratch
            .argument_range(frame, 1)
            .expect("live frame")
            .expect("first argument");
        for (index, expected) in expected.into_iter().enumerate() {
            assert_eq!(scratch.argument_word(range, index), Ok(expected));
        }
        assert!(
            scratch
                .argument_word(range, LARGE_ARGUMENT_WORDS * 2 + 3)
                .is_err()
        );
        scratch
            .release_argument_set(frame)
            .expect("frame retirement");
        assert!(scratch.is_quiescent());
        assert_eq!(scratch.argument_word_len(), 0);
    }

    #[test]
    fn sealed_argument_coordinates_survive_nested_growth() {
        let mut scratch = ExecutionScratch::default();
        let parent = seal_argument(&mut scratch, [word('p'), word('q')]);
        let parent_range = scratch
            .argument_range(parent, 1)
            .expect("parent frame")
            .expect("parent argument");
        let before = scratch
            .argument_word_ref(parent_range, 1)
            .expect("parent word");

        let child = seal_argument(
            &mut scratch,
            (0..(LARGE_ARGUMENT_WORDS * 3 + 1)).map(|_| word('c')),
        );
        let after = scratch
            .argument_word_ref(parent_range, 1)
            .expect("parent word after growth");
        assert_eq!(after, before);

        scratch
            .release_argument_set(child)
            .expect("child retirement");
        scratch
            .release_argument_set(parent)
            .expect("parent retirement");
        assert!(scratch.is_quiescent());
    }

    #[test]
    fn admitted_brace_delta_drives_nested_depth_and_first_scan_facts_once() {
        let mut scratch = ExecutionScratch::default();
        let matching = scratch.begin_macro_match().expect("macro match");
        let mut buffer = scratch
            .begin_argument_writer(&matching)
            .expect("argument buffer");
        let words = [
            brace('{', Catcode::BeginGroup),
            brace('[', Catcode::BeginGroup),
            word('p'),
            brace(']', Catcode::EndGroup),
            brace('}', Catcode::EndGroup),
        ];
        let paragraph_token = word('p').semantic_token();
        for (word, expected_depth) in words.into_iter().zip([1, 2, 2, 1, 0]) {
            let depth = scratch
                .append_argument_token(
                    &mut buffer,
                    ClassifiedToken::from_word(word, Some(TokenWord::pack(paragraph_token))),
                    true,
                )
                .expect("argument word");
            assert_eq!(depth, expected_depth);
            assert_eq!(buffer.brace_depth(), expected_depth);
        }
        let facts = buffer.facts();
        assert!(facts.rejects_non_long_paragraph());
        assert!(facts.removable_outer_group());
        assert_eq!(scratch.match_word_reads(), 0);

        buffer
            .strip_outer_group()
            .expect("outer group strips by metadata");
        scratch.publish_argument(buffer).expect("argument range");
        let frame = scratch.commit_macro_match(matching).expect("sealed frame");
        let range = scratch
            .argument_range(frame, 1)
            .expect("live frame")
            .expect("first argument");
        assert_eq!(scratch.argument_len(range), Ok(3));
        let sealed = scratch.argument_facts(range).expect("sealed facts");
        assert!(sealed.rejects_non_long_paragraph());
        assert!(sealed.removable_outer_group());
        assert_eq!(scratch.match_word_reads(), 0);

        scratch
            .release_argument_set(frame)
            .expect("frame retirement");
        assert_eq!(
            scratch.argument_facts(range),
            Err(ScratchError::InvalidCoordinate)
        );
    }

    #[test]
    fn trimmed_match_iterator_stops_at_both_stored_range_boundaries() {
        let mut scratch = ExecutionScratch::default();
        let matching = scratch.begin_macro_match().expect("macro match");
        let mut buffer = scratch
            .begin_argument_writer(&matching)
            .expect("argument buffer");
        for token in [
            brace('{', Catcode::BeginGroup),
            word('x'),
            brace('}', Catcode::EndGroup),
            word('z'),
        ] {
            scratch
                .append_argument_token(&mut buffer, ClassifiedToken::from_word(token, None), true)
                .expect("argument word");
        }
        buffer.set_end_trim(1);
        buffer.strip_outer_group().expect("outer group trim");
        let mut words = scratch.match_words(&buffer).expect("trimmed words");
        assert_eq!(words.len(), 1);
        assert_eq!(words.next(), Some(word('x')));
        assert_eq!(words.len(), 0);
        assert_eq!(words.next(), None);
        assert_eq!(words.next(), None);
    }

    #[test]
    fn outer_group_fact_rejects_empty_one_token_and_trailing_material() {
        let cases = [
            (Vec::new(), false),
            (vec![word('x')], false),
            (
                vec![
                    brace('{', Catcode::BeginGroup),
                    word('x'),
                    brace('}', Catcode::EndGroup),
                ],
                true,
            ),
            (
                vec![
                    brace('{', Catcode::BeginGroup),
                    word('x'),
                    brace('}', Catcode::EndGroup),
                    word('y'),
                ],
                false,
            ),
        ];
        for (words, expected) in cases {
            let mut scratch = ExecutionScratch::default();
            let frame = seal_argument(&mut scratch, words);
            let range = scratch
                .argument_range(frame, 1)
                .expect("live frame")
                .expect("first argument");
            assert_eq!(
                scratch
                    .argument_facts(range)
                    .expect("sealed argument facts")
                    .removable_outer_group(),
                expected
            );
        }
    }

    #[test]
    fn repeated_same_depth_replacement_retains_unpublished_child_arguments() {
        let mut scratch = ExecutionScratch::default();
        let mut frame = seal_argument(&mut scratch, [word('a')]);
        for index in 0..8_192 {
            let matching = scratch.begin_macro_match().expect("replacement match");
            let mut buffer = scratch
                .begin_argument_writer(&matching)
                .expect("replacement argument");
            scratch
                .append_argument_token(
                    &mut buffer,
                    ClassifiedToken::from_word(word(if index % 2 == 0 { 'b' } else { 'c' }), None),
                    true,
                )
                .expect("replacement word");
            scratch.publish_argument(buffer).expect("replacement range");
            scratch
                .release_argument_set(frame)
                .expect("tail retirement");
            frame = scratch
                .commit_macro_match(matching)
                .expect("replacement activation");
        }
        assert_eq!(scratch.frame_len(), 1);
        scratch
            .release_argument_set(frame)
            .expect("final retirement");
        assert!(scratch.is_quiescent());
        assert_eq!(scratch.argument_word_len(), 0);
    }

    #[test]
    fn discarded_match_releases_without_touching_parent_output() {
        let mut scratch = ExecutionScratch::default();
        let parent = seal_argument(&mut scratch, [word('p')]);
        let rejected = scratch.begin_macro_match().expect("rejected match");
        let mut buffer = scratch
            .begin_argument_writer(&rejected)
            .expect("rejected argument");
        scratch
            .append_argument_token(
                &mut buffer,
                ClassifiedToken::from_word(word('x'), None),
                true,
            )
            .expect("rejected word");
        scratch
            .discard_macro_match(rejected)
            .expect("rollback releases match");
        let range = scratch
            .argument_range(parent, 1)
            .expect("parent frame")
            .expect("parent argument");
        assert_eq!(scratch.argument_word(range, 0), Ok(word('p')));
        scratch
            .release_argument_set(parent)
            .expect("parent retirement");
        assert!(scratch.is_quiescent());
    }

    #[test]
    fn discarded_tail_match_releases_after_its_parent_retires() {
        let mut scratch = ExecutionScratch::default();
        let parent = seal_argument(&mut scratch, [word('p')]);
        let rejected = scratch.begin_macro_match().expect("rejected tail match");
        let mut buffer = scratch
            .begin_argument_writer(&rejected)
            .expect("rejected tail argument");
        scratch
            .append_argument_token(
                &mut buffer,
                ClassifiedToken::from_word(word('x'), None),
                true,
            )
            .expect("rejected tail word");
        scratch
            .release_argument_set(parent)
            .expect("parent retires beneath pending frame");
        scratch
            .discard_macro_match(rejected)
            .expect("rollback releases canonical pending frame");
        assert!(scratch.is_quiescent());
        assert_eq!(scratch.argument_word_len(), 0);
    }

    #[test]
    fn nested_frames_rewind_strictly_and_reject_stale_argument_slots() {
        let mut scratch = ExecutionScratch::default();
        let parent = seal_argument(&mut scratch, [word('p')]);
        let parent_range = scratch
            .argument_range(parent, 1)
            .expect("parent frame")
            .expect("parent argument");
        let child = seal_argument(
            &mut scratch,
            (0..(LARGE_ARGUMENT_WORDS + 1)).map(|_| word('c')),
        );
        assert_eq!(
            scratch.release_argument_set(parent),
            Err(ScratchError::InvalidCoordinate)
        );
        assert_eq!(scratch.argument_word(parent_range, 0), Ok(word('p')));
        scratch
            .release_argument_set(child)
            .expect("child retirement");
        scratch
            .release_argument_set(parent)
            .expect("parent retirement");
        assert_eq!(
            scratch.argument_word(parent_range, 0),
            Err(ScratchError::InvalidCoordinate)
        );

        let replacement = seal_argument(&mut scratch, [word('r')]);
        assert_ne!(replacement, parent);
        assert_eq!(
            scratch.argument_word(parent_range, 0),
            Err(ScratchError::InvalidCoordinate)
        );
        scratch
            .release_argument_set(replacement)
            .expect("replacement retirement");
    }

    #[cfg(feature = "profiling")]
    #[test]
    fn warmed_empty_one_64_and_large_writers_allocate_zero() {
        let mut scratch = ExecutionScratch::default();
        let write = |scratch: &mut ExecutionScratch, token_count: usize| {
            let matching = scratch.begin_macro_match().expect("macro match");
            let mut writer = scratch
                .begin_argument_writer(&matching)
                .expect("resident match writer");
            for index in 0..token_count {
                let token_word = match index % 4 {
                    0 => word('w'),
                    1 => brace('{', Catcode::BeginGroup),
                    2 => word('p'),
                    _ => brace('}', Catcode::EndGroup),
                };
                scratch
                    .append_argument_token(
                        &mut writer,
                        ClassifiedToken::from_word(token_word, Some(word('p').token_word())),
                        true,
                    )
                    .expect("fused classified-token settlement");
            }
            scratch
                .publish_argument(writer)
                .expect("single writer finalization");
            let frame = scratch.commit_macro_match(matching).expect("sealed frame");
            scratch
                .release_argument_set(frame)
                .expect("frame retirement");
        };
        write(&mut scratch, LARGE_ARGUMENT_WORDS + 1);
        let owner = tex_state::measurement::HotCoreAllocationOwner::AttemptScratch;
        let before = tex_state::measurement::hot_core_thread_allocation_measurement(owner);
        {
            let _scope = tex_state::measurement::hot_core_allocation_scope(owner);
            write(&mut scratch, 0);
            write(&mut scratch, 1);
            write(&mut scratch, 64);
            write(&mut scratch, LARGE_ARGUMENT_WORDS);
            write(&mut scratch, LARGE_ARGUMENT_WORDS + 1);
        }
        let after = tex_state::measurement::hot_core_thread_allocation_measurement(owner);
        assert_eq!(after.calls - before.calls, 0);
        assert_eq!(after.requested_bytes - before.requested_bytes, 0);
    }

    #[cfg(feature = "profiling")]
    #[test]
    fn warmed_8192_same_depth_replacements_allocate_zero_heap() {
        let mut scratch = ExecutionScratch::default();
        let warm = seal_argument(
            &mut scratch,
            (0..(LARGE_ARGUMENT_WORDS * 2 + 1)).map(|_| word('w')),
        );
        scratch
            .release_argument_set(warm)
            .expect("warm lane retirement");
        let mut frame = seal_argument(&mut scratch, [word('a')]);
        let replace = |scratch: &mut ExecutionScratch, frame: ArgumentSetId| {
            let matching = scratch.begin_macro_match().expect("replacement match");
            let mut buffer = scratch
                .begin_argument_writer(&matching)
                .expect("replacement buffer");
            scratch
                .append_argument_token(
                    &mut buffer,
                    ClassifiedToken::from_word(word('b'), None),
                    true,
                )
                .expect("replacement word");
            scratch.publish_argument(buffer).expect("replacement range");
            scratch
                .release_argument_set(frame)
                .expect("prior retirement");
            scratch
                .commit_macro_match(matching)
                .expect("replacement frame")
        };
        for _ in 0..64 {
            frame = replace(&mut scratch, frame);
        }
        let owner = tex_state::measurement::HotCoreAllocationOwner::AttemptScratch;
        let before = tex_state::measurement::hot_core_thread_allocation_measurement(owner);
        {
            let _scope = tex_state::measurement::hot_core_allocation_scope(owner);
            for _ in 0..8_192 {
                frame = replace(&mut scratch, frame);
            }
        }
        let after = tex_state::measurement::hot_core_thread_allocation_measurement(owner);
        assert_eq!(after.calls - before.calls, 0);
        assert_eq!(after.requested_bytes - before.requested_bytes, 0);
        scratch
            .release_argument_set(frame)
            .expect("final retirement");
    }

    #[cfg(feature = "profiling")]
    #[test]
    fn ten_million_warmed_complete_calls_plateau_without_allocation() {
        let mut scratch = ExecutionScratch::default();
        for _ in 0..64 {
            let frame = seal_argument(&mut scratch, [word('a')]);
            scratch
                .release_argument_set(frame)
                .expect("warm retirement");
        }
        let capacity = scratch.retained_word_capacity();
        let owner = tex_state::measurement::HotCoreAllocationOwner::AttemptScratch;
        let before = tex_state::measurement::hot_core_thread_allocation_measurement(owner);
        {
            let _scope = tex_state::measurement::hot_core_allocation_scope(owner);
            for _ in 0..10_000_000 {
                let frame = seal_argument(&mut scratch, [word('b')]);
                let range = scratch
                    .argument_range(frame, 1)
                    .expect("live frame")
                    .expect("argument");
                let _ = scratch.argument_word_ref(range, 0).expect("direct word");
                scratch
                    .release_argument_set(frame)
                    .expect("call retirement");
            }
        }
        let after = tex_state::measurement::hot_core_thread_allocation_measurement(owner);
        assert_eq!(after.calls - before.calls, 0);
        assert_eq!(after.requested_bytes - before.requested_bytes, 0);
        assert_eq!(scratch.retained_word_capacity(), capacity);
        assert!(scratch.is_quiescent());
    }

    #[test]
    fn undelimited_admission_completes_on_its_sole_token_or_closing_brace() {
        crate::test_harness::with_universe(|universe| {
            let context = universe.command_context().expect("command context");
            let char_word = |ch, cat| TokenWord::pack(Token::Char { ch, cat });
            let letter = |ch| char_word(ch, Catcode::Letter);
            let open = char_word('{', Catcode::BeginGroup);
            let close = char_word('}', Catcode::EndGroup);
            let admission = || {
                ArgumentRunAdmission::with_commands(&context, None, None, 0, 1)
                    .completing_undelimited()
            };

            let mut run = admission();
            assert!(run.admits(letter('x')));
            assert!(!run.admits(letter('y')), "the argument is already complete");

            let mut run = admission();
            for word in [open, open, letter('a'), close, letter('b'), close] {
                assert!(run.admits(word));
            }
            assert!(!run.admits(letter('c')), "the argument is already complete");
            assert_eq!(run.brace_delta(), 0);

            assert!(!admission().admits(char_word(' ', Catcode::Space)));
            assert!(!admission().admits(close));

            let mut run = ArgumentRunAdmission::with_commands(&context, None, None, 1, 1)
                .completing_undelimited();
            assert!(run.admits(char_word(' ', Catcode::Space)));
            assert!(run.admits(close));
            assert!(!run.admits(letter('d')));
        });
    }
}
