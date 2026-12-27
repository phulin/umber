//! Operation-scoped command scratch and explicit-root promotion.
//!
//! Values in this module are coordinates, never owners. One [`AttemptArena`]
//! owns all backing storage and can be truncated to a fixed-size mark or moved
//! intact through one synchronous command operation.

use core::marker::PhantomData;
use core::num::NonZeroU64;
use std::sync::atomic::{AtomicU64, Ordering};

use tex_state::token::{TokenWord, TracedTokenWord};
use tex_state::{
    DefinitionBuildError, DefinitionBuilder, DefinitionRef, PromotionError, TokenListId, Universe,
};

mod token_lane;

use token_lane::{TokenLane, TokenLaneView, TokenSink};

#[cfg(test)]
#[path = "attempt/tests.rs"]
mod tests;

static NEXT_ATTEMPT_KEY: AtomicU64 = AtomicU64::new(1);
static NEXT_ATTEMPT_SERIAL: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
struct AttemptScopeSerial(NonZeroU64);

impl AttemptScopeSerial {
    const ROOT: Self = Self(NonZeroU64::MIN);

    fn checked_successor(self) -> Result<Self, AttemptError> {
        self.0
            .get()
            .checked_add(1)
            .and_then(NonZeroU64::new)
            .map(Self)
            .ok_or(AttemptError::CapacityOverflow)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct AttemptKey(NonZeroU64);

impl AttemptKey {
    fn fresh() -> Self {
        loop {
            if let Some(key) = NonZeroU64::new(NEXT_ATTEMPT_KEY.fetch_add(1, Ordering::Relaxed)) {
                return Self(key);
            }
        }
    }
}

/// Checked non-owning identity paired with one logical scope owner.
///
/// The private [`OwnedAttemptScope`] is the sole linear owner. This identity
/// may align cloneable command semantics with that move-only owner, but it
/// cannot close a scope or address storage by itself.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct AttemptScopeCoordinate {
    key: NonZeroU64,
    serial: AttemptScopeSerial,
}

/// Linear capability owning one synchronous attempt scope.
///
/// Construction is arena-private, the value is neither `Copy` nor `Clone`,
/// and exact close consumes it.
#[derive(Debug, Eq, Hash, PartialEq)]
#[must_use = "an owned attempt scope must be closed before the operation returns"]
pub(crate) struct OwnedAttemptScope {
    key: NonZeroU64,
    serial: AttemptScopeSerial,
    parent: AttemptScopeSerial,
    opening: AttemptMark,
    close_through_serial: AttemptScopeSerial,
    close_through: AttemptMark,
}

impl OwnedAttemptScope {
    pub(crate) const fn coordinate(&self) -> AttemptScopeCoordinate {
        AttemptScopeCoordinate {
            key: self.key,
            serial: self.serial,
        }
    }

    pub(crate) fn is_direct_child_of(&self, parent: &Self) -> bool {
        self.key == parent.key && self.parent == parent.serial
    }
}

macro_rules! attempt_id {
    ($name:ident) => {
        #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
        pub struct $name {
            key: NonZeroU64,
            row: u32,
            serial: NonZeroU64,
        }

        impl $name {
            const fn index(self) -> usize {
                self.row as usize
            }
        }
    };
}

macro_rules! attempt_id_constructor {
    ($name:ident) => {
        impl $name {
            fn new(key: AttemptKey, row: usize) -> Result<Self, AttemptError> {
                Ok(Self {
                    key: key.0,
                    row: u32::try_from(row).map_err(|_| AttemptError::CapacityOverflow)?,
                    serial: NonZeroU64::new(NEXT_ATTEMPT_SERIAL.fetch_add(1, Ordering::Relaxed))
                        .ok_or(AttemptError::CapacityOverflow)?,
                })
            }
        }
    };
}

attempt_id!(AttemptTokenListId);
attempt_id!(AttemptDefinitionId);
attempt_id!(AttemptTokenBufferId);

attempt_id_constructor!(AttemptTokenListId);
attempt_id_constructor!(AttemptDefinitionId);
attempt_id_constructor!(AttemptTokenBufferId);

/// Resident fields whose attempt-local roots cross one atomic promotion.
///
/// The destination remains at one caller-owned address for the complete
/// transition. Indexed access exposes its current attempt roots in stable
/// field order during preflight. Each `settle_*` call replaces every field
/// which names that source with the supplied durable owner and must not fail:
/// source validation and destination reservation have already completed.
/// Repeated roots therefore create only legitimate semantic aliases, never a
/// relocation table or duplicate aggregate receipt.
pub trait AttemptPromotionDestination<G> {
    fn token_root_count(&self) -> usize;
    fn token_root(&self, index: usize) -> AttemptTokenListId;
    fn next_token_root(&self) -> AttemptTokenListId;
    fn settle_token_root(&mut self, source: AttemptTokenListId, tokens: TokenListId<G>);

    fn definition_root_count(&self) -> usize;
    fn definition_root(&self, index: usize) -> AttemptDefinitionId;
    fn next_definition_root(&self) -> AttemptDefinitionId;
    fn settle_definition_root(&mut self, source: AttemptDefinitionId, definition: DefinitionRef<G>);
}

/// A typed open token-builder cursor. It names no allocation of its own.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct AttemptTokenBuilder {
    key: NonZeroU64,
    start: u32,
    depth: u32,
    serial: NonZeroU64,
}

/// Fixed-size rollback coordinates for every command-attempt table.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct AttemptMark {
    key: NonZeroU64,
    traced_words: u32,
    token_scratch: u32,
    token_builders: u32,
    token_lists: u32,
    definitions: u32,
    token_buffers: u32,
}

impl AttemptMark {
    pub(crate) const fn is_empty(self) -> bool {
        self.traced_words == 0
            && self.token_scratch == 0
            && self.token_builders == 0
            && self.token_lists == 0
            && self.definitions == 0
            && self.token_buffers == 0
    }
}

/// Invalid foreign coordinates or bounded-capacity failure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AttemptError {
    ForeignAttempt,
    InvalidCoordinate,
    CapacityOverflow,
    AllocationFailed,
    Definition(DefinitionBuildError),
    Promotion(PromotionError),
}

impl From<DefinitionBuildError> for AttemptError {
    fn from(error: DefinitionBuildError) -> Self {
        Self::Definition(error)
    }
}

impl From<PromotionError> for AttemptError {
    fn from(error: PromotionError) -> Self {
        Self::Promotion(error)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct AttemptRange {
    start: u32,
    len: u32,
}

impl AttemptRange {
    fn checked(start: usize, len: usize) -> Result<Self, AttemptError> {
        let start = u32::try_from(start).map_err(|_| AttemptError::CapacityOverflow)?;
        let len = u32::try_from(len).map_err(|_| AttemptError::CapacityOverflow)?;
        start
            .checked_add(len)
            .ok_or(AttemptError::CapacityOverflow)?;
        Ok(Self { start, len })
    }

    fn resolve<T>(self, values: &[T]) -> Result<&[T], AttemptError> {
        let start = self.start as usize;
        let end = start
            .checked_add(self.len as usize)
            .ok_or(AttemptError::InvalidCoordinate)?;
        values
            .get(start..end)
            .ok_or(AttemptError::InvalidCoordinate)
    }
}

struct AttemptDefinition {
    builder: Option<DefinitionBuilder>,
}

/// Borrowed words from one operation-local token list.
///
/// The representation is deliberately opaque: ordinary attempt lists are
/// contiguous, while scanner destinations are fixed-chunk branches in the
/// attempt's shared lane. Consumers iterate or index without materializing a
/// second list.
#[derive(Clone, Copy)]
pub struct AttemptTokenListView<'arena> {
    storage: AttemptTokenListViewStorage<'arena>,
}

#[derive(Clone, Copy)]
enum AttemptTokenListViewStorage<'arena> {
    Contiguous(&'arena [TracedTokenWord]),
    Scanner(TokenLaneView<'arena>),
}

impl<'arena> AttemptTokenListView<'arena> {
    #[must_use]
    pub fn len(self) -> usize {
        match self.storage {
            AttemptTokenListViewStorage::Contiguous(words) => words.len(),
            AttemptTokenListViewStorage::Scanner(words) => words.len(),
        }
    }

    #[must_use]
    pub fn is_empty(self) -> bool {
        self.len() == 0
    }

    #[must_use]
    pub fn get(self, index: usize) -> Option<&'arena TracedTokenWord> {
        match self.storage {
            AttemptTokenListViewStorage::Contiguous(words) => words.get(index),
            AttemptTokenListViewStorage::Scanner(words) => words.get(index),
        }
    }

    #[must_use]
    pub fn first(self) -> Option<&'arena TracedTokenWord> {
        self.get(0)
    }

    pub fn iter(self) -> AttemptTokenListIter<'arena> {
        AttemptTokenListIter {
            storage: match self.storage {
                AttemptTokenListViewStorage::Contiguous(words) => {
                    AttemptTokenListIterStorage::Contiguous(words.iter())
                }
                AttemptTokenListViewStorage::Scanner(words) => {
                    AttemptTokenListIterStorage::Scanner(words.iter())
                }
            },
        }
    }

    #[must_use]
    pub fn to_vec(self) -> Vec<TracedTokenWord> {
        self.iter().copied().collect()
    }
}

enum AttemptTokenListIterStorage<'arena> {
    Contiguous(core::slice::Iter<'arena, TracedTokenWord>),
    Scanner(token_lane::TokenLaneIter<'arena>),
}

pub struct AttemptTokenListIter<'arena> {
    storage: AttemptTokenListIterStorage<'arena>,
}

impl<'arena> Iterator for AttemptTokenListIter<'arena> {
    type Item = &'arena TracedTokenWord;

    fn next(&mut self) -> Option<Self::Item> {
        match &mut self.storage {
            AttemptTokenListIterStorage::Contiguous(words) => words.next(),
            AttemptTokenListIterStorage::Scanner(words) => words.next(),
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        match &self.storage {
            AttemptTokenListIterStorage::Contiguous(words) => words.size_hint(),
            AttemptTokenListIterStorage::Scanner(words) => words.size_hint(),
        }
    }
}

impl ExactSizeIterator for AttemptTokenListIter<'_> {}

impl<'arena> IntoIterator for AttemptTokenListView<'arena> {
    type Item = &'arena TracedTokenWord;
    type IntoIter = AttemptTokenListIter<'arena>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl core::fmt::Debug for AttemptTokenListView<'_> {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.debug_list().entries(self.iter()).finish()
    }
}

impl PartialEq for AttemptTokenListView<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && self.iter().eq(other.iter())
    }
}

impl Eq for AttemptTokenListView<'_> {}

impl PartialEq<&[TracedTokenWord]> for AttemptTokenListView<'_> {
    fn eq(&self, other: &&[TracedTokenWord]) -> bool {
        self.len() == other.len() && self.iter().eq(other.iter())
    }
}

impl<const N: usize> PartialEq<&[TracedTokenWord; N]> for AttemptTokenListView<'_> {
    fn eq(&self, other: &&[TracedTokenWord; N]) -> bool {
        self.len() == N && self.iter().eq(other.iter())
    }
}

impl PartialEq<AttemptTokenListView<'_>> for &[TracedTokenWord] {
    fn eq(&self, other: &AttemptTokenListView<'_>) -> bool {
        other == self
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AttemptTokenStorage {
    Range(AttemptRange),
    /// A scanner result row is reserved with its parent-owned mutable sink.
    /// Finalization points at that nonmoving sink without copying its words or
    /// adding another heap owner.
    Buffer(AttemptTokenBufferId),
    PendingBuffer,
    ConsumedBuffer,
}

#[derive(Debug, Eq, PartialEq)]
struct AttemptTokenBuffer {
    sink: TokenSink,
    result: AttemptTokenListId,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct AttemptRow<T> {
    serial: NonZeroU64,
    value: T,
}

/// All command-side storage which shares one operation lifetime.
pub(crate) struct AttemptArena<G> {
    key: AttemptKey,
    top_scope: AttemptScopeSerial,
    next_scope: AttemptScopeSerial,
    traced_words: Vec<TracedTokenWord>,
    token_scratch: Vec<TracedTokenWord>,
    token_builders: Vec<AttemptTokenBuilder>,
    token_lists: Vec<AttemptRow<AttemptTokenStorage>>,
    definitions: Vec<AttemptRow<AttemptDefinition>>,
    recycled_definition_builders: Vec<DefinitionBuilder>,
    #[cfg(test)]
    fail_next_definition_builder_allocation: bool,
    #[cfg(test)]
    fail_next_definition_finalization: bool,
    token_lane: TokenLane,
    token_buffers: Vec<AttemptRow<AttemptTokenBuffer>>,
    _generation: PhantomData<fn(&G) -> &G>,
}

impl<G> Default for AttemptArena<G> {
    fn default() -> Self {
        Self {
            key: AttemptKey::fresh(),
            top_scope: AttemptScopeSerial::ROOT,
            next_scope: AttemptScopeSerial::ROOT
                .checked_successor()
                .expect("the root attempt scope has a successor"),
            traced_words: Vec::new(),
            token_scratch: Vec::new(),
            token_builders: Vec::new(),
            token_lists: Vec::new(),
            definitions: Vec::new(),
            recycled_definition_builders: Vec::new(),
            #[cfg(test)]
            fail_next_definition_builder_allocation: false,
            #[cfg(test)]
            fail_next_definition_finalization: false,
            token_lane: TokenLane::default(),
            token_buffers: Vec::new(),
            _generation: PhantomData,
        }
    }
}

impl<G> AttemptArena<G> {
    /// Opens one dynamic child of the exact currently active scope.
    ///
    /// The returned linear capability remains local to the active operation.
    /// No row, side table, or heap owner is allocated.
    pub(crate) fn begin_owned_scope(&mut self) -> Result<OwnedAttemptScope, AttemptError> {
        let serial = self.next_scope;
        let next_scope = serial.checked_successor()?;
        let opening = self.mark();
        let owned = OwnedAttemptScope {
            key: self.key.0,
            serial,
            parent: self.top_scope,
            opening,
            close_through_serial: serial,
            close_through: opening,
        };
        self.next_scope = next_scope;
        self.top_scope = serial;
        Ok(owned)
    }

    /// Closes exactly the active LIFO suffix and restores its surviving
    /// parent. Validation completes before any table or scope scalar mutates.
    pub(crate) fn close_owned_scope(
        &mut self,
        owner: OwnedAttemptScope,
    ) -> Result<(), AttemptError> {
        self.validate_top_owner(&owner)?;
        self.validate_mark(owner.close_through)?;
        self.truncate(owner.close_through)?;
        self.top_scope = owner.parent;
        Ok(())
    }

    /// Transfers a retired logical parent into its still-live direct child.
    ///
    /// Both capabilities remain inline. No arena row is allocated or searched,
    /// and the child will eventually close through the parent's opening mark.
    pub(crate) fn handoff_owned_parent(
        &self,
        parent: OwnedAttemptScope,
        child: &mut OwnedAttemptScope,
    ) -> Result<(), AttemptError> {
        self.validate_owner(&parent)?;
        self.validate_owner(child)?;
        if child.parent != parent.serial {
            return Err(AttemptError::InvalidCoordinate);
        }
        child.parent = parent.parent;
        child.close_through_serial = parent.close_through_serial;
        child.close_through = parent.close_through;
        Ok(())
    }

    fn validate_owner(&self, owner: &OwnedAttemptScope) -> Result<(), AttemptError> {
        if owner.key != self.key.0 {
            return Err(AttemptError::ForeignAttempt);
        }
        if owner.serial >= self.next_scope || owner.parent >= owner.serial {
            return Err(AttemptError::InvalidCoordinate);
        }
        Ok(())
    }

    fn validate_top_owner(&self, owner: &OwnedAttemptScope) -> Result<(), AttemptError> {
        self.validate_owner(owner)?;
        if self.top_scope != owner.serial {
            return Err(AttemptError::InvalidCoordinate);
        }
        Ok(())
    }

    #[must_use]
    pub(crate) fn mark(&self) -> AttemptMark {
        AttemptMark {
            key: self.key.0,
            traced_words: u32::try_from(self.traced_words.len())
                .expect("attempt traced-word length is bounded"),
            token_scratch: u32::try_from(self.token_scratch.len())
                .expect("attempt token-scratch length is bounded"),
            token_builders: u32::try_from(self.token_builders.len())
                .expect("attempt token-builder length is bounded"),
            token_lists: u32::try_from(self.token_lists.len())
                .expect("attempt token-list length is bounded"),
            definitions: u32::try_from(self.definitions.len())
                .expect("attempt definition length is bounded"),
            token_buffers: u32::try_from(self.token_buffers.len())
                .expect("attempt token-buffer length is bounded"),
        }
    }

    /// Whether every table sits exactly at `mark`, compared directly on the
    /// raw lengths so the per-command roll needs no mark capture.
    #[inline]
    fn is_at(&self, mark: &AttemptMark) -> bool {
        self.traced_words.len() == mark.traced_words as usize
            && self.token_scratch.len() == mark.token_scratch as usize
            && self.token_builders.len() == mark.token_builders as usize
            && self.token_lists.len() == mark.token_lists as usize
            && self.definitions.len() == mark.definitions as usize
            && self.token_buffers.len() == mark.token_buffers as usize
    }

    pub(crate) fn validate_mark(&self, mark: AttemptMark) -> Result<(), AttemptError> {
        if mark.key != self.key.0 {
            return Err(AttemptError::ForeignAttempt);
        }
        let lengths = [
            (mark.traced_words as usize, self.traced_words.len()),
            (mark.token_scratch as usize, self.token_scratch.len()),
            (mark.token_builders as usize, self.token_builders.len()),
            (mark.token_lists as usize, self.token_lists.len()),
            (mark.definitions as usize, self.definitions.len()),
            (mark.token_buffers as usize, self.token_buffers.len()),
        ];
        if lengths.iter().any(|(mark, live)| mark > live) {
            return Err(AttemptError::InvalidCoordinate);
        }
        Ok(())
    }

    /// Rejects a suffix by truncating tables and returning whole scanner chunks.
    ///
    /// Work is constant per table plus the number of retired scanner chunks;
    /// packed token words are never visited, copied, or dropped individually.
    pub(crate) fn truncate(&mut self, mark: AttemptMark) -> Result<(), AttemptError> {
        self.validate_mark(mark)?;
        while self.token_buffers.len() > mark.token_buffers as usize {
            let buffer = self
                .token_buffers
                .pop()
                .expect("attempt token-buffer suffix is nonempty")
                .value;
            self.token_lane.release(buffer.sink)?;
        }
        while self.definitions.len() > mark.definitions as usize {
            let builder = self
                .definitions
                .pop()
                .expect("attempt definition suffix is nonempty")
                .value
                .builder;
            if let Some(builder) = builder {
                self.recycled_definition_builders.push(builder);
            }
        }
        self.token_lists.truncate(mark.token_lists as usize);
        self.token_builders.truncate(mark.token_builders as usize);
        self.token_scratch.truncate(mark.token_scratch as usize);
        self.traced_words.truncate(mark.traced_words as usize);
        Ok(())
    }

    pub(crate) fn begin_token_list(&mut self) -> Result<AttemptTokenBuilder, AttemptError> {
        #[cfg(feature = "profiling")]
        let _allocation_scope = tex_state::measurement::hot_core_allocation_scope(
            tex_state::measurement::HotCoreAllocationOwner::AttemptScratch,
        );
        let builder = AttemptTokenBuilder {
            key: self.key.0,
            start: u32::try_from(self.token_scratch.len())
                .map_err(|_| AttemptError::CapacityOverflow)?,
            depth: u32::try_from(self.token_builders.len())
                .map_err(|_| AttemptError::CapacityOverflow)?,
            serial: NonZeroU64::new(NEXT_ATTEMPT_SERIAL.fetch_add(1, Ordering::Relaxed))
                .ok_or(AttemptError::CapacityOverflow)?,
        };
        self.token_builders
            .try_reserve(1)
            .map_err(|_| AttemptError::AllocationFailed)?;
        self.token_builders.push(builder);
        Ok(builder)
    }

    pub(crate) fn push_token(
        &mut self,
        builder: AttemptTokenBuilder,
        word: TracedTokenWord,
    ) -> Result<(), AttemptError> {
        #[cfg(feature = "profiling")]
        let _allocation_scope = tex_state::measurement::hot_core_allocation_scope(
            tex_state::measurement::HotCoreAllocationOwner::AttemptScratch,
        );
        self.validate_key(builder.key)?;
        if self.token_builders.last() != Some(&builder)
            || builder.start as usize > self.token_scratch.len()
        {
            return Err(AttemptError::InvalidCoordinate);
        }
        self.token_scratch
            .try_reserve(1)
            .map_err(|_| AttemptError::AllocationFailed)?;
        self.token_scratch.push(word);
        Ok(())
    }

    pub(crate) fn finish_token_list(
        &mut self,
        builder: AttemptTokenBuilder,
    ) -> Result<AttemptTokenListId, AttemptError> {
        #[cfg(feature = "profiling")]
        let _allocation_scope = tex_state::measurement::hot_core_allocation_scope(
            tex_state::measurement::HotCoreAllocationOwner::AttemptScratch,
        );
        self.validate_key(builder.key)?;
        if self.token_builders.last() != Some(&builder) {
            return Err(AttemptError::InvalidCoordinate);
        }
        let start = builder.start as usize;
        let len = self
            .token_scratch
            .len()
            .checked_sub(start)
            .ok_or(AttemptError::InvalidCoordinate)?;
        let range = AttemptRange::checked(self.traced_words.len(), len)?;
        let id = AttemptTokenListId::new(self.key, self.token_lists.len())?;
        self.traced_words
            .try_reserve(len)
            .map_err(|_| AttemptError::AllocationFailed)?;
        self.token_lists
            .try_reserve(1)
            .map_err(|_| AttemptError::AllocationFailed)?;
        self.traced_words
            .extend_from_slice(&self.token_scratch[start..]);
        self.token_scratch.truncate(start);
        self.token_builders.pop();
        self.token_lists.push(AttemptRow {
            serial: id.serial,
            value: AttemptTokenStorage::Range(range),
        });
        Ok(id)
    }

    pub(crate) fn allocate_token_list(
        &mut self,
        words: impl IntoIterator<Item = TracedTokenWord>,
    ) -> Result<AttemptTokenListId, AttemptError> {
        let mark = self.mark();
        let result = (|| {
            let builder = self.begin_token_list()?;
            for word in words {
                self.push_token(builder, word)?;
            }
            self.finish_token_list(builder)
        })();
        if result.is_err() {
            self.truncate(mark)
                .expect("the allocation-local attempt mark is valid");
        }
        result
    }

    pub(crate) fn token_words(
        &self,
        id: AttemptTokenListId,
    ) -> Result<AttemptTokenListView<'_>, AttemptError> {
        self.validate_key(id.key)?;
        let row = self
            .token_lists
            .get(id.index())
            .filter(|row| row.serial == id.serial)
            .ok_or(AttemptError::InvalidCoordinate)?;
        match &row.value {
            AttemptTokenStorage::Range(range) => {
                range
                    .resolve(&self.traced_words)
                    .map(|words| AttemptTokenListView {
                        storage: AttemptTokenListViewStorage::Contiguous(words),
                    })
            }
            AttemptTokenStorage::Buffer(buffer) => self.token_buffer(*buffer),
            AttemptTokenStorage::PendingBuffer | AttemptTokenStorage::ConsumedBuffer => {
                Err(AttemptError::InvalidCoordinate)
            }
        }
    }

    pub(crate) fn token_word(
        &self,
        id: AttemptTokenListId,
        index: usize,
    ) -> Result<TracedTokenWord, AttemptError> {
        self.token_words(id)?
            .get(index)
            .copied()
            .ok_or(AttemptError::InvalidCoordinate)
    }

    /// Reads one word from an already-admitted resident input row.
    ///
    /// Admission validates the attempt key, row serial, and complete list
    /// extent before the input row becomes visible. The row cannot outlive or
    /// truncate its attempt owner, so ordinary delivery indexes that proven
    /// storage directly instead of reconstructing and revalidating a generic
    /// list view for every word.
    #[inline(always)]
    pub(crate) fn resident_token_word(
        &self,
        id: &AttemptTokenListId,
        index: usize,
    ) -> Option<TracedTokenWord> {
        debug_assert_eq!(id.key, self.key.0);
        let row = self.token_lists.get(id.index())?;
        debug_assert_eq!(row.serial, id.serial);
        match row.value {
            AttemptTokenStorage::Range(range) => {
                // TeX82 §357 treats `loc=null` as exhaustion. The attempt
                // lane can hold a later list after this range, so enforce this
                // list's own extent before translating to an arena index.
                (index < range.len as usize)
                    .then(|| range.start as usize + index)
                    .and_then(|index| self.traced_words.get(index))
                    .copied()
            }
            AttemptTokenStorage::Buffer(buffer) => {
                let row = self.token_buffers.get(buffer.index())?;
                debug_assert_eq!(row.serial, buffer.serial);
                self.token_lane.view(&row.value.sink).get(index).copied()
            }
            AttemptTokenStorage::PendingBuffer | AttemptTokenStorage::ConsumedBuffer => None,
        }
    }

    pub(crate) fn allocate_definition_builder(
        &mut self,
    ) -> Result<AttemptDefinitionId, AttemptError> {
        #[cfg(feature = "profiling")]
        let _allocation_scope = tex_state::measurement::hot_core_allocation_scope(
            tex_state::measurement::HotCoreAllocationOwner::AttemptScratch,
        );
        #[cfg(test)]
        if core::mem::take(&mut self.fail_next_definition_builder_allocation) {
            return Err(AttemptError::AllocationFailed);
        }
        let id = AttemptDefinitionId::new(self.key, self.definitions.len())?;
        self.definitions
            .try_reserve(1)
            .map_err(|_| AttemptError::AllocationFailed)?;
        let mut builder = self.recycled_definition_builders.pop().unwrap_or_default();
        builder.reset();
        self.definitions.push(AttemptRow {
            serial: id.serial,
            value: AttemptDefinition {
                builder: Some(builder),
            },
        });
        Ok(id)
    }

    fn definition_builder(
        &self,
        id: AttemptDefinitionId,
    ) -> Result<&DefinitionBuilder, AttemptError> {
        self.validate_key(id.key)?;
        self.definitions
            .get(id.index())
            .filter(|row| row.serial == id.serial)
            .and_then(|row| row.value.builder.as_ref())
            .ok_or(AttemptError::InvalidCoordinate)
    }

    fn definition_builder_mut(
        &mut self,
        id: AttemptDefinitionId,
    ) -> Result<&mut DefinitionBuilder, AttemptError> {
        self.validate_key(id.key)?;
        self.definitions
            .get_mut(id.index())
            .filter(|row| row.serial == id.serial)
            .and_then(|row| row.value.builder.as_mut())
            .ok_or(AttemptError::InvalidCoordinate)
    }

    pub(crate) fn push_definition_parameter(
        &mut self,
        id: AttemptDefinitionId,
        word: TokenWord,
    ) -> Result<(), AttemptError> {
        #[cfg(feature = "profiling")]
        let _allocation_scope = tex_state::measurement::hot_core_allocation_scope(
            tex_state::measurement::HotCoreAllocationOwner::AttemptScratch,
        );
        self.definition_builder_mut(id)?.push_parameter(word)?;
        Ok(())
    }

    pub(crate) fn finish_definition_parameters(
        &mut self,
        id: AttemptDefinitionId,
    ) -> Result<(), AttemptError> {
        self.definition_builder_mut(id)?.finish_parameters()?;
        Ok(())
    }

    pub(crate) fn push_definition_replacement(
        &mut self,
        id: AttemptDefinitionId,
        word: TokenWord,
    ) -> Result<(), AttemptError> {
        #[cfg(feature = "profiling")]
        let _allocation_scope = tex_state::measurement::hot_core_allocation_scope(
            tex_state::measurement::HotCoreAllocationOwner::AttemptScratch,
        );
        self.definition_builder_mut(id)?.push_replacement(word)?;
        Ok(())
    }

    pub(crate) fn finish_definition(
        &mut self,
        id: AttemptDefinitionId,
    ) -> Result<(), AttemptError> {
        #[cfg(test)]
        if core::mem::take(&mut self.fail_next_definition_finalization) {
            return Err(AttemptError::AllocationFailed);
        }
        self.definition_builder_mut(id)?.seal()?;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn inject_definition_builder_allocation_failure(&mut self) {
        self.fail_next_definition_builder_allocation = true;
    }

    #[cfg(test)]
    pub(crate) fn inject_definition_finalization_failure(&mut self) {
        self.fail_next_definition_finalization = true;
    }

    pub(crate) fn definition_parameter_words(
        &self,
        id: AttemptDefinitionId,
    ) -> Result<&[TokenWord], AttemptError> {
        Ok(self.definition_builder(id)?.parameter_text())
    }

    pub(crate) fn definition_replacement_words(
        &self,
        id: AttemptDefinitionId,
    ) -> Result<&[TokenWord], AttemptError> {
        Ok(self.definition_builder(id)?.replacement_text())
    }

    /// Allocates one mutable scanner buffer owned by this attempt.
    pub(crate) fn allocate_token_buffer(&mut self) -> Result<AttemptTokenBufferId, AttemptError> {
        #[cfg(feature = "profiling")]
        let _allocation_scope = tex_state::measurement::hot_core_allocation_scope(
            tex_state::measurement::HotCoreAllocationOwner::AttemptScratch,
        );
        let id = AttemptTokenBufferId::new(self.key, self.token_buffers.len())?;
        let result = AttemptTokenListId::new(self.key, self.token_lists.len())?;
        self.token_buffers
            .try_reserve(1)
            .map_err(|_| AttemptError::AllocationFailed)?;
        self.token_lists
            .try_reserve(1)
            .map_err(|_| AttemptError::AllocationFailed)?;
        self.token_lists.push(AttemptRow {
            serial: result.serial,
            value: AttemptTokenStorage::PendingBuffer,
        });
        self.token_buffers.push(AttemptRow {
            serial: id.serial,
            value: AttemptTokenBuffer {
                sink: TokenSink::default(),
                result,
            },
        });
        Ok(id)
    }

    pub(crate) fn token_buffer(
        &self,
        id: AttemptTokenBufferId,
    ) -> Result<AttemptTokenListView<'_>, AttemptError> {
        self.validate_key(id.key)?;
        let sink = &self
            .token_buffers
            .get(id.index())
            .filter(|row| row.serial == id.serial)
            .ok_or(AttemptError::InvalidCoordinate)?
            .value
            .sink;
        Ok(AttemptTokenListView {
            storage: AttemptTokenListViewStorage::Scanner(self.token_lane.view(sink)),
        })
    }

    pub(crate) fn push_buffer_token(
        &mut self,
        id: AttemptTokenBufferId,
        word: TracedTokenWord,
    ) -> Result<(), AttemptError> {
        #[cfg(feature = "profiling")]
        let _allocation_scope = tex_state::measurement::hot_core_allocation_scope(
            tex_state::measurement::HotCoreAllocationOwner::AttemptScratch,
        );
        self.validate_key(id.key)?;
        let Self {
            token_lane,
            token_buffers,
            ..
        } = self;
        let sink = &mut token_buffers
            .get_mut(id.index())
            .filter(|row| row.serial == id.serial)
            .ok_or(AttemptError::InvalidCoordinate)?
            .value
            .sink;
        token_lane.push(sink, word)
    }

    /// Moves a completed child scanner list into a live parent scanner sink.
    ///
    /// This is the direct-splice ownership boundary used by `\unexpanded`.
    /// The source list is consumed and its fixed-chunk chain becomes part of
    /// the destination without rereading or copying any token word.
    pub(crate) fn consume_token_list_into_buffer(
        &mut self,
        source: AttemptTokenListId,
        destination: AttemptTokenBufferId,
    ) -> Result<u32, AttemptError> {
        self.validate_key(source.key)?;
        self.validate_key(destination.key)?;
        let source_buffer = match self
            .token_lists
            .get(source.index())
            .filter(|row| row.serial == source.serial)
            .map(|row| row.value)
        {
            Some(AttemptTokenStorage::Buffer(buffer)) => buffer,
            _ => return Err(AttemptError::InvalidCoordinate),
        };
        if source_buffer == destination {
            return Err(AttemptError::InvalidCoordinate);
        }
        let destination_index = destination.index();
        let source_index = source_buffer.index();
        let destination_serial = self
            .token_buffers
            .get(destination_index)
            .filter(|row| row.serial == destination.serial)
            .map(|row| row.serial)
            .ok_or(AttemptError::InvalidCoordinate)?;
        let source_serial = self
            .token_buffers
            .get(source_index)
            .filter(|row| row.serial == source_buffer.serial)
            .map(|row| row.serial)
            .ok_or(AttemptError::InvalidCoordinate)?;
        debug_assert_eq!(destination_serial, destination.serial);
        debug_assert_eq!(source_serial, source_buffer.serial);

        let (destination_sink, source_sink) = if destination_index < source_index {
            let (before_source, source_and_after) = self.token_buffers.split_at_mut(source_index);
            (
                &mut before_source[destination_index].value.sink,
                &mut source_and_after[0].value.sink,
            )
        } else {
            let (before_destination, destination_and_after) =
                self.token_buffers.split_at_mut(destination_index);
            (
                &mut destination_and_after[0].value.sink,
                &mut before_destination[source_index].value.sink,
            )
        };
        let moved = source_sink.len();
        self.token_lane.append_sink(destination_sink, source_sink)?;
        self.token_lists[source.index()].value = AttemptTokenStorage::ConsumedBuffer;
        Ok(moved)
    }

    pub(crate) fn finish_token_buffer(
        &mut self,
        id: AttemptTokenBufferId,
    ) -> Result<AttemptTokenListId, AttemptError> {
        #[cfg(feature = "profiling")]
        let _allocation_scope = tex_state::measurement::hot_core_allocation_scope(
            tex_state::measurement::HotCoreAllocationOwner::AttemptScratch,
        );
        self.validate_key(id.key)?;
        let result = self
            .token_buffers
            .get(id.index())
            .filter(|row| row.serial == id.serial)
            .map(|row| row.value.result)
            .ok_or(AttemptError::InvalidCoordinate)?;
        let storage = &self
            .token_lists
            .get(result.index())
            .filter(|row| row.serial == result.serial)
            .ok_or(AttemptError::InvalidCoordinate)?
            .value;
        if !matches!(storage, AttemptTokenStorage::PendingBuffer) {
            return Err(AttemptError::InvalidCoordinate);
        }
        self.token_lists
            .get_mut(result.index())
            .filter(|row| row.serial == result.serial)
            .expect("validated token-list row remains live")
            .value = AttemptTokenStorage::Buffer(id);
        Ok(result)
    }

    /// Publishes every attempt root directly into one resident destination.
    ///
    /// Complete source and destination traversal precedes reservation. On
    /// success the durable publishers settle each final field before
    /// advancing to the next source; no builder batch, relocation table, or
    /// aggregate owner receipt exists. Definition builders remain in their
    /// authoritative attempt rows through preflight and become vacant only at
    /// their exact successful publication.
    pub(crate) fn promote_into<D>(
        &mut self,
        universe: &mut Universe<G>,
        destination: &mut D,
    ) -> Result<(), AttemptError>
    where
        D: AttemptPromotionDestination<G>,
    {
        for index in 0..destination.token_root_count() {
            let id = destination.token_root(index);
            self.validate_key(id.key)?;
            self.token_words(id)?;
        }
        for index in 0..destination.definition_root_count() {
            let id = destination.definition_root(index);
            self.validate_key(id.key)?;
            self.definition_builder(id)?;
        }

        let definition_count = unique_count_by(destination.definition_root_count(), |index| {
            destination.definition_root(index)
        });
        self.recycled_definition_builders
            .try_reserve(definition_count)
            .map_err(|_| AttemptError::AllocationFailed)?;
        let mut batch = AttemptResidentPromotion {
            arena: self,
            destination,
        };
        universe.promote_resident_batch(&mut batch)?;
        Ok(())
    }

    /// Promotes one macro definition without arena-sized relocation tables,
    /// temporary semantic-word vectors, or a heap-allocated receipt.
    pub(crate) fn promote_definition(
        &mut self,
        universe: &mut Universe<G>,
        id: AttemptDefinitionId,
    ) -> Result<DefinitionRef<G>, AttemptError> {
        self.validate_key(id.key)?;
        let definition = self
            .definitions
            .get_mut(id.index())
            .filter(|row| row.serial == id.serial)
            .and_then(|row| row.value.builder.as_mut())
            .ok_or(AttemptError::InvalidCoordinate)?;
        universe
            .promote_definition_builder(definition)
            .map_err(AttemptError::from)
    }

    fn validate_key(&self, key: NonZeroU64) -> Result<(), AttemptError> {
        if key == self.key.0 {
            Ok(())
        } else {
            Err(AttemptError::ForeignAttempt)
        }
    }
}

fn unique_count_by<T>(len: usize, mut at: impl FnMut(usize) -> T) -> usize
where
    T: Copy + PartialEq,
{
    (0..len)
        .filter(|&index| (0..index).all(|prior| at(prior) != at(index)))
        .count()
}

struct AttemptResidentPromotion<'a, G, D> {
    arena: &'a mut AttemptArena<G>,
    destination: &'a mut D,
}

impl<G, D> tex_state::ResidentPromotionBatch<G> for AttemptResidentPromotion<'_, G, D>
where
    D: AttemptPromotionDestination<G>,
{
    fn definition_source_count(&self) -> usize {
        self.destination.definition_root_count()
    }

    fn definition_count(&self) -> usize {
        unique_count_by(self.destination.definition_root_count(), |index| {
            self.destination.definition_root(index)
        })
    }

    fn definition(&self, index: usize) -> &DefinitionBuilder {
        let id = self.destination.definition_root(index);
        self.arena
            .definition_builder(id)
            .expect("the complete definition source set was validated")
    }

    fn next_definition_mut(&mut self) -> &mut DefinitionBuilder {
        let id = self.destination.next_definition_root();
        self.arena
            .definitions
            .get_mut(id.index())
            .filter(|row| row.serial == id.serial)
            .and_then(|row| row.value.builder.as_mut())
            .expect("the next preflighted definition source remains resident")
    }

    fn settle_next_definition(&mut self, definition: DefinitionRef<G>) {
        let source = self.destination.next_definition_root();
        self.destination.settle_definition_root(source, definition);
        let builder = self
            .arena
            .definitions
            .get_mut(source.index())
            .filter(|row| row.serial == source.serial)
            .and_then(|row| row.value.builder.take())
            .expect("published definition leaves one vacant resident builder");
        self.arena.recycled_definition_builders.push(builder);
    }

    fn token_list_source_count(&self) -> usize {
        self.destination.token_root_count()
    }

    fn token_list_count(&self) -> usize {
        unique_count_by(self.destination.token_root_count(), |index| {
            self.destination.token_root(index)
        })
    }

    fn token_list_len(&self, index: usize) -> usize {
        let id = self.destination.token_root(index);
        self.arena
            .token_words(id)
            .expect("the complete token source set was validated")
            .len()
    }

    fn token_list_word(&self, index: usize, word: usize) -> TokenWord {
        let id = self.destination.token_root(index);
        self.arena
            .token_words(id)
            .expect("the complete token source set was validated")
            .get(word)
            .expect("preflighted token word is inside the source list")
            .token_word()
    }

    fn next_token_list_words(&self) -> impl ExactSizeIterator<Item = TokenWord> + '_ {
        self.arena
            .token_words(self.destination.next_token_root())
            .expect("the next preflighted token source remains resident")
            .iter()
            .map(|word| word.token_word())
    }

    fn settle_next_token_list(&mut self, tokens: TokenListId<G>) {
        let source = self.destination.next_token_root();
        self.destination.settle_token_root(source, tokens);
    }
}

/// Opaque owner for one command operation.
///
/// Individual ids never retain the arena owner. Macro activations use
/// disjoint generation-owned scratch, and a resource miss unwinds this owner
/// before the host replays from a full checkpoint.
pub struct CommandAttempt<G> {
    arena: AttemptArena<G>,
    active_operation: Option<OwnedAttemptScope>,
    active_operation_origin: Option<AttemptScopeCoordinate>,
}

/// Fixed-size rollback coordinate for one command operation.
///
/// Construction is restricted to [`crate::CommandState`]. The coordinate
/// carries no storage owner and is valid only while the matching live attempt
/// remains installed in that state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CommandAttemptMark {
    opening: AttemptMark,
    operation: AttemptScopeCoordinate,
    parent: AttemptScopeSerial,
    macro_depth: u32,
}

/// Move-only caller capability for one active command operation.
///
/// Command state is the sole ordinary-path coordinate owner. The executor
/// consumes this opaque lifecycle edge at the same synchronous boundary that
/// commits or rolls the operation back; a resource miss drops the operation
/// and replays from a full checkpoint.
#[derive(Debug)]
#[must_use = "an active command operation must be finished before the caller returns"]
pub struct CommandAttemptOperation {
    _private: (),
}

impl CommandAttemptOperation {
    pub(crate) const fn new() -> Self {
        Self { _private: () }
    }
}

impl CommandAttemptMark {
    fn new(
        opening: AttemptMark,
        operation: &OwnedAttemptScope,
        macro_depth: usize,
    ) -> Result<Self, AttemptError> {
        Ok(Self {
            opening,
            operation: operation.coordinate(),
            parent: operation.parent,
            macro_depth: u32::try_from(macro_depth).map_err(|_| AttemptError::CapacityOverflow)?,
        })
    }

    pub(crate) const fn macro_depth(self) -> usize {
        self.macro_depth as usize
    }
}

/// Move-only capability for one synchronous child of the active command
/// operation.
///
/// Construction and consumption are restricted to [`crate::CommandState`].
/// The child owns only its exact attempt-arena suffix; semantic command roots
/// remain parent-owned and are not restored when the child closes.
#[derive(Debug)]
pub struct CommandAttemptChildScope {
    owner: OwnedAttemptScope,
}

impl CommandAttemptChildScope {
    pub(crate) const fn new(owner: OwnedAttemptScope) -> Self {
        Self { owner }
    }

    pub(crate) fn into_owner(self) -> OwnedAttemptScope {
        self.owner
    }
}

impl<G> core::fmt::Debug for CommandAttempt<G> {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str("CommandAttempt(..)")
    }
}

impl<G> Default for CommandAttempt<G> {
    fn default() -> Self {
        Self {
            arena: AttemptArena::default(),
            active_operation: None,
            active_operation_origin: None,
        }
    }
}

impl<G> CommandAttempt<G> {
    #[cfg(any(test, feature = "profiling"))]
    pub(crate) fn profile_allocate_token_list(
        &mut self,
        words: impl IntoIterator<Item = TracedTokenWord>,
    ) -> Result<AttemptTokenListId, AttemptError> {
        self.arena.allocate_token_list(words)
    }

    pub(crate) fn begin_operation(
        &mut self,
        macro_depth: usize,
    ) -> Result<CommandAttemptMark, AttemptError> {
        if self.active_operation.is_some() || self.active_operation_origin.is_some() {
            return Err(AttemptError::InvalidCoordinate);
        }
        let opening = self.arena.mark();
        let owner = self.arena.begin_owned_scope()?;
        let mark = CommandAttemptMark::new(opening, &owner, macro_depth)?;
        self.active_operation_origin = Some(owner.coordinate());
        self.active_operation = Some(owner);
        Ok(mark)
    }

    /// Settles the active operation and opens its successor.
    ///
    /// An operation whose attempt tables still sit exactly at its opening
    /// mark, and whose scope was never handed to a child, has nothing to
    /// truncate: the same owned scope and mark already describe the
    /// successor's opening. Any other operation takes the ordinary commit
    /// and begin.
    pub(crate) fn roll_operation(
        &mut self,
        mark: &mut CommandAttemptMark,
        macro_depth: usize,
    ) -> Result<(), AttemptError> {
        // Scope serials are unique within an arena key, so a matching
        // coordinate names the owner `mark` was taken from, with the same
        // opening. A scope handed to a child or a changed top scope shows in
        // the two serial comparisons.
        let unchanged = mark.macro_depth as usize == macro_depth
            && self.active_operation.as_ref().is_some_and(|owner| {
                owner.coordinate() == mark.operation
                    && owner.close_through_serial == owner.serial
                    && self.arena.top_scope == owner.serial
            })
            && self.arena.is_at(&mark.opening);
        if unchanged {
            return Ok(());
        }
        self.commit_operation(*mark)?;
        *mark = self
            .begin_operation(macro_depth)
            .expect("command operation scope capacity is bounded");
        Ok(())
    }

    pub(crate) fn validate_operation(&self, mark: CommandAttemptMark) -> Result<(), AttemptError> {
        self.arena.validate_mark(mark.opening)?;
        if mark.operation.key != self.arena.key.0 {
            return Err(AttemptError::InvalidCoordinate);
        }
        let owns_operation =
            self.active_operation.is_some() && self.active_operation_origin == Some(mark.operation);
        owns_operation
            .then_some(())
            .ok_or(AttemptError::InvalidCoordinate)
    }

    pub(crate) fn commit_operation(
        &mut self,
        mark: CommandAttemptMark,
    ) -> Result<(), AttemptError> {
        self.validate_operation(mark)?;
        let operation = self
            .active_operation
            .take()
            .ok_or(AttemptError::InvalidCoordinate)?;
        self.active_operation_origin = None;
        self.arena.close_owned_scope(operation)
    }

    pub(crate) fn rollback_operation(
        &mut self,
        mark: CommandAttemptMark,
    ) -> Result<(), AttemptError> {
        self.validate_operation(mark)?;
        let _operation = self
            .active_operation
            .take()
            .ok_or(AttemptError::InvalidCoordinate)?;
        self.active_operation_origin = None;
        self.arena.validate_mark(mark.opening)?;
        self.arena.truncate(mark.opening)?;
        self.arena.top_scope = mark.parent;
        Ok(())
    }

    pub(crate) fn abandon_operation(&mut self) {
        self.active_operation = None;
        self.active_operation_origin = None;
        self.arena.top_scope = AttemptScopeSerial::ROOT;
    }

    pub(crate) fn begin_child_scope(&mut self) -> Result<OwnedAttemptScope, AttemptError> {
        self.arena.begin_owned_scope()
    }

    pub(crate) fn close_child_scope(
        &mut self,
        owner: OwnedAttemptScope,
    ) -> Result<(), AttemptError> {
        self.arena.close_owned_scope(owner)
    }

    pub(crate) fn child_scope_is_direct_operation_child(&self, child: &OwnedAttemptScope) -> bool {
        self.active_operation
            .as_ref()
            .is_some_and(|operation| child.is_direct_child_of(operation))
    }

    pub(crate) fn validate_child_retirement(
        &self,
        child: &OwnedAttemptScope,
    ) -> Result<(), AttemptError> {
        self.arena.validate_top_owner(child)?;
        if self.child_scope_is_direct_operation_child(child) {
            let parent = self
                .active_operation
                .as_ref()
                .ok_or(AttemptError::InvalidCoordinate)?;
            self.arena.validate_owner(parent)?;
            if !child.is_direct_child_of(parent) {
                return Err(AttemptError::InvalidCoordinate);
            }
        } else {
            self.arena.validate_mark(child.close_through)?;
        }
        Ok(())
    }

    pub(crate) fn defer_child_to_operation(
        &mut self,
        mut child: OwnedAttemptScope,
    ) -> Result<(), AttemptError> {
        self.arena.validate_top_owner(&child)?;
        let parent = self
            .active_operation
            .as_ref()
            .ok_or(AttemptError::InvalidCoordinate)?;
        self.arena.validate_owner(parent)?;
        if !child.is_direct_child_of(parent) {
            return Err(AttemptError::InvalidCoordinate);
        }
        let parent = self
            .active_operation
            .take()
            .ok_or(AttemptError::InvalidCoordinate)?;
        self.arena.handoff_owned_parent(parent, &mut child)?;
        self.active_operation = Some(child);
        Ok(())
    }

    pub(crate) const fn arena(&self) -> &AttemptArena<G> {
        &self.arena
    }

    pub(crate) const fn arena_mut(&mut self) -> &mut AttemptArena<G> {
        &mut self.arena
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.arena.mark().is_empty()
            && self.arena.top_scope == AttemptScopeSerial::ROOT
            && self.active_operation.is_none()
            && self.active_operation_origin.is_none()
    }
}
