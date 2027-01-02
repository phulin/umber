//! TeX group-save journal.
//!
//! The group-save lane is one fixed-chunk sequence of ordered records. A
//! group keeps only a scalar mark into that sequence; entering a group does
//! not allocate an entry-sized owner and an ordinary lookup maps an absolute
//! save index directly to a chunk and slot. Checkpoints are copy-on-write
//! snapshots of the dense state banks rather than journal deltas.

#[cfg(test)]
use std::cell::Cell;

use crate::env::group::GroupFrame;
use crate::env::{StateCell, StateWord};

#[path = "journal/cell.rs"]
mod cell;
use cell::JournalCell;

#[cfg(test)]
#[path = "journal/tests.rs"]
mod tests;

/// Number of slots in one reusable group-save chunk.
///
/// The slot size is deliberately fixed. A chunk is allocated only when an
/// append crosses this boundary, and truncation leaves the chunk available for
/// the next append in the same generation.
const SAVE_CHUNK_SLOTS: usize = 64;

/// A lightweight version token for one generation's dense-state mutations.
pub struct JournalCursor {
    owner: u64,
    mutation_version: u64,
}

impl Clone for JournalCursor {
    fn clone(&self) -> Self {
        *self
    }
}

impl Copy for JournalCursor {}

impl core::fmt::Debug for JournalCursor {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str("JournalCursor(..)")
    }
}

impl PartialEq for JournalCursor {
    fn eq(&self, other: &Self) -> bool {
        self.owner == other.owner && self.mutation_version == other.mutation_version
    }
}

impl Eq for JournalCursor {}

impl JournalCursor {
    pub(crate) const fn new(owner: u64, mutation_version: u64) -> Self {
        Self {
            owner,
            mutation_version,
        }
    }
}

/// One exact prior cell value for TeX group restoration.
pub(crate) struct Mutation {
    cell: JournalCell,
    pub(crate) before: StateWord,
    pub(crate) before_level: u32,
    /// The TeX group level whose save record this assignment represents.
    /// `None` means TeX would not push a restore record for this write.
    saved_at: u32,
}

impl Mutation {
    pub(crate) fn new(
        cell: StateCell,
        before: StateWord,
        before_level: u32,
        saved_at: Option<u32>,
    ) -> Self {
        debug_assert!(saved_at != Some(0));
        Self {
            cell: JournalCell::pack(cell),
            before,
            before_level,
            saved_at: saved_at.unwrap_or(0),
        }
    }

    pub(crate) fn cell(&self) -> StateCell {
        self.cell.unpack()
    }

    pub(crate) fn saved_at(&self) -> Option<u32> {
        (self.saved_at != 0).then_some(self.saved_at)
    }
}

impl Clone for Mutation {
    fn clone(&self) -> Self {
        Self {
            cell: self.cell,
            before: self.before.clone(),
            before_level: self.before_level,
            saved_at: self.saved_at,
        }
    }
}

impl core::fmt::Debug for Mutation {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("Mutation")
            .field("cell", &self.cell())
            .field("before_level", &self.before_level)
            .field("saved_at", &self.saved_at())
            .finish_non_exhaustive()
    }
}

/// One entry in the exact ordered group-save timeline.
pub(crate) enum JournalEntry {
    Mutation(Mutation),
    GroupEnter(GroupFrame),
    #[allow(dead_code)]
    GroupExit(GroupFrame),
}

impl Clone for JournalEntry {
    fn clone(&self) -> Self {
        match self {
            Self::Mutation(mutation) => Self::Mutation(mutation.clone()),
            Self::GroupEnter(frame) => Self::GroupEnter(*frame),
            Self::GroupExit(frame) => Self::GroupExit(*frame),
        }
    }
}

impl core::fmt::Debug for JournalEntry {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Mutation(mutation) => mutation.fmt(formatter),
            Self::GroupEnter(frame) => formatter.debug_tuple("GroupEnter").field(frame).finish(),
            Self::GroupExit(frame) => formatter.debug_tuple("GroupExit").field(frame).finish(),
        }
    }
}

/// Scalar active-group metadata. All saved values live in the shared chunk
/// sequence, never in a group-owned `Vec`.
#[derive(Clone, Copy)]
struct GroupMark {
    frame: GroupFrame,
    /// Absolute slot of the fixed group-enter marker.
    start: usize,
    /// Number of mutation records belonging to this group.
    entries: usize,
    /// First sparse-array mutation in this segment. Keeping this boundary
    /// lets one reverse walk produce TeX's dense-then-sparse restoration order.
    sparse_start: Option<usize>,
}

#[derive(Clone)]
struct SaveChunk {
    entries: Vec<JournalEntry>,
}

/// Reusable fixed-chunk storage for one append/truncate sequence.
#[derive(Clone, Default)]
struct SaveSequence {
    chunks: Vec<SaveChunk>,
    len: usize,
    capacity_bytes: usize,
}

impl SaveSequence {
    #[inline]
    fn entry(&self, index: usize) -> Option<&JournalEntry> {
        let chunk = index / SAVE_CHUNK_SLOTS;
        let slot = index % SAVE_CHUNK_SLOTS;
        self.chunks
            .get(chunk)
            .and_then(|chunk| chunk.entries.get(slot))
    }

    fn append(&mut self, entry: JournalEntry) {
        let chunk_index = self.len / SAVE_CHUNK_SLOTS;
        if chunk_index == self.chunks.len() {
            let before = self.chunks.capacity();
            let chunk = SaveChunk {
                entries: Vec::with_capacity(SAVE_CHUNK_SLOTS),
            };
            self.chunks.push(chunk);
            let after = self.chunks.capacity();
            self.capacity_bytes = self
                .capacity_bytes
                .saturating_add(
                    after
                        .saturating_sub(before)
                        .saturating_mul(core::mem::size_of::<SaveChunk>()),
                )
                .saturating_add(
                    SAVE_CHUNK_SLOTS.saturating_mul(core::mem::size_of::<JournalEntry>()),
                );
        }
        debug_assert_eq!(
            self.chunks[chunk_index].entries.len(),
            self.len % SAVE_CHUNK_SLOTS,
            "truncated save chunks are reused at their exact slot"
        );
        self.chunks
            .get_mut(chunk_index)
            .expect("a group-save chunk was just admitted or reused")
            .entries
            .push(entry);
        self.len = self.len.saturating_add(1);
    }

    fn truncate(&mut self, target: usize) {
        assert!(
            target <= self.len,
            "save sequence truncates only its suffix"
        );
        if target == self.len {
            return;
        }
        let first = target / SAVE_CHUNK_SLOTS;
        let slot = target % SAVE_CHUNK_SLOTS;
        if let Some(chunk) = self.chunks.get_mut(first) {
            chunk.entries.truncate(slot);
        }
        for chunk in self.chunks.iter_mut().skip(first.saturating_add(1)) {
            chunk.entries.clear();
        }
        self.len = target;
    }
}

/// Allocation-free projection of the state-owned part of TeX's save stack.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct SaveStackProjection {
    words: usize,
    latest_push: Option<(u32, usize)>,
}

impl SaveStackProjection {
    fn push(&mut self, entry: &JournalEntry, position: u32) {
        match entry {
            JournalEntry::Mutation(mutation) => {
                let Some(words) = canonical_restore_words(mutation) else {
                    return;
                };
                self.words = self.words.saturating_add(words);
                self.latest_push = Some((position, words));
            }
            JournalEntry::GroupEnter(frame) => {
                debug_assert_eq!(self.words, frame.save_stack_words_before);
                debug_assert_eq!(self.latest_push, frame.latest_save_push_before);
                self.words = self.words.saturating_add(1);
                self.latest_push = Some((position, 1));
            }
            JournalEntry::GroupExit(frame) => {
                self.words = frame.save_stack_words_before;
                self.latest_push = frame.latest_save_push_before;
            }
        }
    }
}

/// Group-save journal for one live revision generation.
#[derive(Clone)]
pub(crate) struct SaveJournal {
    active_sequence: SaveSequence,
    active_groups: Vec<GroupMark>,
    save_stack: SaveStackProjection,
    save_position: u32,
    /// Reusable scratch for sparse-array records deferred to the restore
    /// marker during one group unwind.
    sparse_scratch: Vec<(usize, Mutation)>,
    group_capacity_bytes: usize,
    #[cfg(test)]
    group_entry_visits: Cell<usize>,
}

impl SaveJournal {
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            active_sequence: SaveSequence::default(),
            active_groups: Vec::new(),
            save_stack: SaveStackProjection::default(),
            save_position: 0,
            sparse_scratch: Vec::new(),
            group_capacity_bytes: 0,
            #[cfg(test)]
            group_entry_visits: Cell::new(0),
        }
    }

    #[must_use]
    pub(crate) fn checkpoint_eligible(&self) -> bool {
        self.active_groups.is_empty() && self.active_sequence.len == 0
    }

    pub(crate) fn reset_groups(&mut self) {
        self.active_sequence.truncate(0);
        self.active_groups.clear();
        self.save_stack = SaveStackProjection::default();
        self.save_position = 0;
        self.refresh_group_capacity_bytes();
    }

    pub(crate) fn record_mutation(&mut self, mutation: Mutation) {
        let cell = mutation.cell();
        debug_assert!(mutation.saved_at().is_some());
        let position = self
            .active_sequence
            .len
            .checked_add(1)
            .and_then(|position| u32::try_from(position).ok())
            .expect("group save stack exceeds u32 entries");
        let entry = JournalEntry::Mutation(mutation);
        self.save_stack.push(&entry, position);
        self.active_sequence.append(entry);
        let group = self
            .active_groups
            .last_mut()
            .expect("a TeX save has an active group");
        group.entries = group.entries.saturating_add(1);
        let index = self.active_sequence.len.saturating_sub(1);
        if group.sparse_start.is_none() && is_extended_register_cell(cell) {
            group.sparse_start = Some(index);
        }
        self.save_position = position;
        self.refresh_group_capacity_bytes();
    }

    pub(crate) fn take_sparse_scratch(&mut self) -> Vec<(usize, Mutation)> {
        std::mem::take(&mut self.sparse_scratch)
    }

    pub(crate) fn return_sparse_scratch(&mut self, mut scratch: Vec<(usize, Mutation)>) {
        scratch.clear();
        self.sparse_scratch = scratch;
        self.refresh_group_capacity_bytes();
    }

    pub(crate) fn record_group_enter(&mut self, frame: GroupFrame) {
        let marker = self.active_sequence.len;
        self.active_sequence.append(JournalEntry::GroupEnter(frame));
        self.active_groups.push(GroupMark {
            frame,
            start: marker,
            entries: 0,
            sparse_start: None,
        });
        self.save_stack.push(
            &JournalEntry::GroupEnter(frame),
            u32::try_from(marker.saturating_add(1)).expect("group save stack exceeds u32 entries"),
        );
        self.save_position =
            u32::try_from(marker.saturating_add(1)).expect("group save stack exceeds u32 entries");
        self.refresh_group_capacity_bytes();
    }

    #[cfg(test)]
    pub(crate) fn record_group_exit(&mut self, frame: GroupFrame) {
        self.record_group_exit_with_records(frame);
    }

    pub(crate) fn record_group_exit_with_records(&mut self, frame: GroupFrame) {
        let mark = self
            .active_groups
            .pop()
            .expect("group exit has a save segment");
        self.active_sequence.truncate(mark.start);
        self.save_stack = SaveStackProjection {
            words: frame.save_stack_words_before,
            latest_push: frame.latest_save_push_before,
        };
        self.save_position =
            u32::try_from(self.active_sequence.len).expect("group save stack exceeds u32 entries");
        self.refresh_group_capacity_bytes();
    }

    #[must_use]
    pub(crate) const fn save_stack_projection(&self) -> (usize, Option<(u32, usize)>) {
        (self.save_stack.words, self.save_stack.latest_push)
    }

    #[must_use]
    pub(crate) fn len(&self) -> usize {
        self.active_sequence.len
    }

    #[must_use]
    pub(crate) fn retained_len(&self) -> usize {
        self.group_save_len()
    }

    #[must_use]
    pub(crate) const fn retained_bytes(&self) -> usize {
        self.group_capacity_bytes
    }

    pub(crate) fn entry(&self, index: usize) -> JournalEntry {
        #[cfg(test)]
        self.group_entry_visits
            .set(self.group_entry_visits.get().saturating_add(1));
        self.active_sequence
            .entry(index)
            .cloned()
            .unwrap_or_else(|| panic!("group save entry index {index} out of bounds"))
    }

    #[cfg(test)]
    pub(crate) const fn group_entry_visits(&self) -> usize {
        self.group_entry_visits.get()
    }

    pub(crate) fn group_entry_count(&self, frame: GroupFrame) -> usize {
        self.active_groups
            .last()
            .filter(|group| group.frame == frame)
            .map_or(0, |group| group.entries)
    }

    pub(crate) fn group_sparse_start(&self, frame: GroupFrame) -> Option<usize> {
        self.active_groups
            .last()
            .filter(|group| group.frame == frame)
            .and_then(|group| group.sparse_start)
    }

    pub(crate) fn group_save_len(&self) -> usize {
        self.active_sequence.len
    }

    #[cfg(test)]
    fn retained_bytes_census(&self) -> usize {
        self.group_capacity_bytes_census()
    }

    #[cfg(test)]
    fn group_capacity_bytes_census(&self) -> usize {
        self.active_sequence
            .capacity_bytes
            .saturating_add(
                self.active_groups
                    .capacity()
                    .saturating_mul(core::mem::size_of::<GroupMark>()),
            )
            .saturating_add(
                self.sparse_scratch
                    .capacity()
                    .saturating_mul(core::mem::size_of::<(usize, Mutation)>()),
            )
    }

    fn refresh_group_capacity_bytes(&mut self) {
        self.group_capacity_bytes = self
            .active_sequence
            .capacity_bytes
            .saturating_add(
                self.active_groups
                    .capacity()
                    .saturating_mul(core::mem::size_of::<GroupMark>()),
            )
            .saturating_add(
                self.sparse_scratch
                    .capacity()
                    .saturating_mul(core::mem::size_of::<(usize, Mutation)>()),
            );
    }
}

fn canonical_restore_words(mutation: &Mutation) -> Option<usize> {
    mutation.saved_at()?;
    Some(
        if mutation.before_level == crate::env::banks::LEVEL_ZERO
            || matches!(
                (mutation.cell(), &mutation.before),
                (
                    crate::env::StateCell::TokenParameter(_),
                    crate::env::StateWord::TokenList(None)
                )
            )
        {
            1
        } else {
            2
        },
    )
}

fn is_extended_register_cell(cell: StateCell) -> bool {
    match cell {
        StateCell::Count(index)
        | StateCell::Dimension(index)
        | StateCell::TokenRegister(index)
        | StateCell::GlueRegister(index)
        | StateCell::BoxRegister(index)
        | StateCell::MuGlueRegister(index) => index > u8::MAX.into(),
        _ => false,
    }
}

impl Default for SaveJournal {
    fn default() -> Self {
        Self::new()
    }
}
