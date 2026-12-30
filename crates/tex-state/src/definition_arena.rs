//! Immutable macro-definition storage backed by `Rc<StoredDefinition>` entries.

use core::num::{NonZeroU32, NonZeroU64};
use std::rc::Rc;

use crate::macro_definition::{
    MacroParameterPattern, MacroParameterPatternBuilder, MacroParameterProgramError,
};
use crate::memory_accounting::MemoryAccounting;
use crate::state_hash::StateHasher;
use crate::token::TokenWord;

#[cfg(test)]
#[path = "definition_arena/tests.rs"]
mod tests;

const DEFINITION_IDENTITY_V2_DOMAIN: u64 = 0x6465_6669_6e69_7432;
const PARAMETER_START: u8 = 0;
const PARAMETER_END: u8 = 1;
const REPLACEMENT_START: u8 = 2;
const REPLACEMENT_END: u8 = 3;
const DEFINITION_HEADER_WORDS: usize = 4;

/// Monotonic mutable phase of an unpublished definition.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DefinitionBuildPhase {
    OpenParameters,
    OpenReplacement,
    Sealed,
    Published,
}

/// Failure while constructing mutable definition attempt data.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DefinitionBuildError {
    AllocationFailed,
    CapacityOverflow,
    InvalidPhase,
    InvalidProgram(MacroParameterProgramError),
}

impl From<MacroParameterProgramError> for DefinitionBuildError {
    fn from(error: MacroParameterProgramError) -> Self {
        match error {
            MacroParameterProgramError::CapacityOverflow => Self::CapacityOverflow,
            error => Self::InvalidProgram(error),
        }
    }
}

#[derive(Debug)]
struct DefinitionData {
    words: Vec<TokenWord>,
    parameter_len: u32,
    replacement_len: u32,
    pattern: MacroParameterPatternBuilder,
    phase: DefinitionBuildPhase,
    #[cfg(test)]
    fail_next_reserve: bool,
}

impl DefinitionData {
    fn new() -> Self {
        Self {
            words: Vec::new(),
            parameter_len: 0,
            replacement_len: 0,
            pattern: MacroParameterPatternBuilder::new(),
            phase: DefinitionBuildPhase::OpenParameters,
            #[cfg(test)]
            fail_next_reserve: false,
        }
    }

    fn reset(&mut self) {
        self.words.clear();
        self.parameter_len = 0;
        self.replacement_len = 0;
        self.pattern = MacroParameterPatternBuilder::new();
        self.phase = DefinitionBuildPhase::OpenParameters;
        #[cfg(test)]
        {
            self.fail_next_reserve = false;
        }
    }
}

/// Detached staging builder for imported and replayed definitions.
#[derive(Debug)]
pub struct DefinitionBuilder {
    data: DefinitionData,
}

impl Default for DefinitionBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl DefinitionBuilder {
    #[must_use]
    pub fn new() -> Self {
        Self {
            data: DefinitionData::new(),
        }
    }

    pub fn reset(&mut self) {
        self.data.reset();
    }

    pub fn push_parameter(&mut self, word: TokenWord) -> Result<(), DefinitionBuildError> {
        let data = &mut self.data;
        if data.phase != DefinitionBuildPhase::OpenParameters {
            return Err(DefinitionBuildError::InvalidPhase);
        }
        let mut pattern = data.pattern;
        pattern.push_parameter(word)?;
        let parameter_len = data
            .parameter_len
            .checked_add(1)
            .ok_or(DefinitionBuildError::CapacityOverflow)?;
        Self::reserve_word(data)?;
        data.parameter_len = parameter_len;
        data.pattern = pattern;
        data.words.push(word);
        Ok(())
    }

    pub fn finish_parameters(&mut self) -> Result<(), DefinitionBuildError> {
        if self.data.phase != DefinitionBuildPhase::OpenParameters {
            return Err(DefinitionBuildError::InvalidPhase);
        }
        self.data.phase = DefinitionBuildPhase::OpenReplacement;
        Ok(())
    }

    pub fn push_replacement(&mut self, word: TokenWord) -> Result<(), DefinitionBuildError> {
        let data = &mut self.data;
        if data.phase != DefinitionBuildPhase::OpenReplacement {
            return Err(DefinitionBuildError::InvalidPhase);
        }
        data.pattern.validate_replacement(word)?;
        let replacement_len = data
            .replacement_len
            .checked_add(1)
            .ok_or(DefinitionBuildError::CapacityOverflow)?;
        Self::reserve_word(data)?;
        data.words.push(word);
        data.replacement_len = replacement_len;
        Ok(())
    }

    pub fn seal(&mut self) -> Result<(), DefinitionBuildError> {
        if self.data.phase != DefinitionBuildPhase::OpenReplacement {
            return Err(DefinitionBuildError::InvalidPhase);
        }
        self.data.phase = DefinitionBuildPhase::Sealed;
        Ok(())
    }

    #[must_use]
    pub fn phase(&self) -> DefinitionBuildPhase {
        self.data.phase
    }

    #[must_use]
    pub fn parameter_text(&self) -> &[TokenWord] {
        &self.data.words[..self.data.parameter_len as usize]
    }

    #[must_use]
    pub fn replacement_text(&self) -> &[TokenWord] {
        &self.data.words[self.data.parameter_len as usize..]
    }

    #[must_use]
    pub fn words(&self) -> &[TokenWord] {
        &self.data.words
    }

    #[must_use]
    pub fn capacity(&self) -> usize {
        self.data.words.capacity()
    }

    fn reserve_word(data: &mut DefinitionData) -> Result<(), DefinitionBuildError> {
        #[cfg(test)]
        if core::mem::take(&mut data.fail_next_reserve) {
            return Err(DefinitionBuildError::AllocationFailed);
        }
        data.words
            .try_reserve(1)
            .map_err(|_| DefinitionBuildError::AllocationFailed)
    }

    #[cfg(test)]
    fn force_next_reserve_failure(&mut self) {
        self.data.fail_next_reserve = true;
    }

    fn validate_completed(&self) -> Result<(), DefinitionAllocationError> {
        let data = &self.data;
        if data.phase != DefinitionBuildPhase::Sealed
            || data.words.len() != data.parameter_len as usize + data.replacement_len as usize
        {
            return Err(DefinitionAllocationError::InvalidDefinition);
        }
        Ok(())
    }
}

/// Compact opaque reference to one immutable macro definition.
#[derive(Clone, Copy, Eq, Hash, PartialEq)]
pub struct DefinitionRef {
    packed: NonZeroU64,
}

#[cfg(any(test, feature = "profiling", feature = "testing"))]
#[must_use]
pub fn definition_retain_count() -> u64 {
    0
}

impl core::fmt::Debug for DefinitionRef {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str("DefinitionRef(..)")
    }
}

impl DefinitionRef {
    pub(crate) const fn runtime_word(self) -> NonZeroU64 {
        self.packed
    }

    pub(crate) const fn from_runtime_word(packed: NonZeroU64) -> Self {
        Self { packed }
    }

    fn from_row(row: NonZeroU32) -> Self {
        Self {
            packed: NonZeroU64::from(row),
        }
    }

    const fn index(self) -> usize {
        (self.packed.get() as u32 - 1) as usize
    }

    #[cfg(any(test, feature = "testing"))]
    #[doc(hidden)]
    pub const fn semantic_owner_count(&self) -> usize {
        0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DefinitionDestination {
    Format,
    Global,
    Local,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub struct DefinitionBuildKey {
    serial: NonZeroU32,
}

impl core::fmt::Debug for DefinitionBuildKey {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str("DefinitionBuildKey(..)")
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DefinitionAllocationError {
    CapacityOverflow,
    AllocationFailed,
    InvalidDefinition,
}

/// Structural work counters for resident macro body reads.
#[cfg(any(test, feature = "testing"))]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ResidentMacroBodyReadCounters {
    pub admission_chunk_lookups: u64,
    pub region_owner_acquisitions: u64,
    pub direct_chunk_slot_reads: u64,
    pub chunk_boundary_transitions: u64,
    pub whole_body_copies: u64,
}

#[cfg(any(test, feature = "testing"))]
#[doc(hidden)]
pub fn reset_resident_macro_body_read_counters() {}

#[cfg(any(test, feature = "testing"))]
#[doc(hidden)]
#[must_use]
pub fn resident_macro_body_read_counters() -> ResidentMacroBodyReadCounters {
    ResidentMacroBodyReadCounters::default()
}

/// Structural work counters for definition build episodes.
#[cfg(any(test, feature = "profiling", feature = "testing"))]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DefinitionBuildWriteCounters {
    pub episode_admissions: u64,
    pub serial_validations: u64,
    pub phase_validations: u64,
    pub region_validations: u64,
    pub replacement_validations: u64,
    pub direct_stores: u64,
    pub chunk_transitions: u64,
    pub episode_releases: u64,
}

#[cfg(any(test, feature = "profiling", feature = "testing"))]
#[doc(hidden)]
pub fn reset_definition_build_write_counters() {}

#[cfg(any(test, feature = "profiling", feature = "testing"))]
#[doc(hidden)]
#[must_use]
pub fn definition_build_write_counters() -> DefinitionBuildWriteCounters {
    DefinitionBuildWriteCounters::default()
}

struct StoredDefinition {
    words: Box<[TokenWord]>,
    parameter_len: u32,
    origin: crate::token::OriginId,
    pattern: MacroParameterPattern,
    accounting: MemoryAccounting,
}

impl StoredDefinition {
    fn new(
        words: Box<[TokenWord]>,
        parameter_len: u32,
        origin: crate::token::OriginId,
        pattern: MacroParameterPattern,
        accounting: MemoryAccounting,
    ) -> Rc<Self> {
        accounting.allocate_shared_dynamic(definition_memory_words(words.len()));
        Rc::new(Self {
            words,
            parameter_len,
            origin,
            pattern,
            accounting,
        })
    }

    #[inline(always)]
    fn parameters(&self) -> &[TokenWord] {
        &self.words[..self.parameter_len as usize]
    }

    #[inline(always)]
    fn replacement(&self) -> &[TokenWord] {
        &self.words[self.parameter_len as usize..]
    }
}

impl Drop for StoredDefinition {
    fn drop(&mut self) {
        self.accounting
            .release_shared_dynamic(definition_memory_words(self.words.len()));
    }
}

/// Shared handle and cursor offset for one executing macro replacement body.
#[derive(Clone)]
pub struct ResidentMacroBody {
    definition: DefinitionRef,
    stored: Rc<StoredDefinition>,
    offset: u32,
}

/// One immutable macro definition admitted for activation.
pub enum AdmittedMacroDefinition {
    SimpleMacro {
        pattern: MacroParameterPattern,
        body: Option<ResidentMacroBody>,
    },
    MatchingMacro {
        pattern: MacroParameterPattern,
        parameter_len: usize,
        body: ResidentMacroBody,
    },
}

impl ResidentMacroBody {
    #[must_use]
    pub const fn definition_ref(&self) -> DefinitionRef {
        self.definition
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.stored.replacement().len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.stored.replacement().is_empty()
    }

    #[must_use]
    pub fn parameter_len(&self) -> usize {
        self.stored.parameter_len as usize
    }

    #[must_use]
    pub fn parameter_word(&self, position: usize) -> Option<TokenWord> {
        self.stored.parameters().get(position).copied()
    }

    #[must_use]
    pub fn word(&self, position: usize) -> Option<TokenWord> {
        self.stored.replacement().get(position).copied()
    }

    #[inline(always)]
    pub fn load_current_word(&self) -> Option<TokenWord> {
        self.stored.replacement().get(self.offset as usize).copied()
    }

    #[inline(always)]
    pub fn advance_current_word(&mut self) -> bool {
        debug_assert!((self.offset as usize) < self.stored.replacement().len());
        self.offset += 1;
        false
    }

    #[inline(always)]
    pub fn read_current_word(&mut self, position: u32) -> Option<(TokenWord, bool)> {
        let word = self.stored.replacement().get(position as usize).copied()?;
        self.offset = position + 1;
        Some((word, false))
    }

    #[inline(always)]
    pub fn advance_current_run(&mut self, count: u32) -> Option<bool> {
        let remaining = self
            .stored
            .replacement()
            .len()
            .saturating_sub(self.offset as usize);
        if count == 0 || (count as usize) > remaining {
            return None;
        }
        self.offset += count;
        Some(false)
    }

    pub fn restore_position(&mut self, position: u32) {
        assert!(
            position as usize <= self.stored.replacement().len(),
            "macro body rollback position is in range"
        );
        self.offset = position;
    }

    pub fn advance_chunk_cold(&mut self, _position: u32) {}

    #[must_use]
    #[inline]
    pub fn with_contiguous_span<R>(&self, consume: impl FnOnce(&[TokenWord]) -> R) -> Option<R> {
        let slice = self.stored.replacement().get(self.offset as usize..)?;
        (!slice.is_empty()).then(|| consume(slice))
    }

    #[cfg(any(test, feature = "profiling", feature = "testing"))]
    #[doc(hidden)]
    #[must_use]
    pub fn profile_region_owner_count(&self) -> usize {
        Rc::strong_count(&self.stored)
    }
}

impl core::fmt::Debug for ResidentMacroBody {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str("ResidentMacroBody(..)")
    }
}

impl PartialEq for ResidentMacroBody {
    fn eq(&self, other: &Self) -> bool {
        self.definition == other.definition && Rc::ptr_eq(&self.stored, &other.stored)
    }
}

impl Eq for ResidentMacroBody {}

impl core::hash::Hash for ResidentMacroBody {
    fn hash<H: core::hash::Hasher>(&self, state: &mut H) {
        self.definition.hash(state);
        (Rc::as_ptr(&self.stored) as usize).hash(state);
    }
}

#[derive(Debug, Eq, PartialEq)]
struct ActiveDefinitionBuild {
    serial: NonZeroU32,
    words: Vec<TokenWord>,
    parameter_len: u32,
    replacement_len: u32,
    pattern: MacroParameterPatternBuilder,
    origin: crate::token::OriginId,
    phase: DefinitionBuildPhase,
}

/// Temporary direct writer for one synchronous definition-scan episode.
#[doc(hidden)]
#[derive(Debug, Eq, PartialEq)]
pub struct DefinitionBuildWriter {
    build: ActiveDefinitionBuild,
}

impl DefinitionBuildWriter {
    #[must_use]
    pub const fn phase(&self) -> DefinitionBuildPhase {
        self.build.phase
    }

    #[inline(always)]
    pub fn push_parameter(&mut self, word: TokenWord) -> Result<(), DefinitionBuildError> {
        if self.build.phase != DefinitionBuildPhase::OpenParameters {
            return Err(DefinitionBuildError::InvalidPhase);
        }
        let mut pattern = self.build.pattern;
        pattern.push_parameter(word)?;
        let parameter_len = self
            .build
            .parameter_len
            .checked_add(1)
            .ok_or(DefinitionBuildError::CapacityOverflow)?;
        self.build
            .words
            .try_reserve(1)
            .map_err(|_| DefinitionBuildError::AllocationFailed)?;
        self.build.words.push(word);
        self.build.parameter_len = parameter_len;
        self.build.pattern = pattern;
        Ok(())
    }

    #[inline(always)]
    pub fn finish_parameters(&mut self) -> Result<(), DefinitionBuildError> {
        if self.build.phase != DefinitionBuildPhase::OpenParameters {
            return Err(DefinitionBuildError::InvalidPhase);
        }
        self.build.phase = DefinitionBuildPhase::OpenReplacement;
        Ok(())
    }

    #[inline(always)]
    pub fn push_replacement(&mut self, word: TokenWord) -> Result<(), DefinitionBuildError> {
        if self.build.phase != DefinitionBuildPhase::OpenReplacement {
            return Err(DefinitionBuildError::InvalidPhase);
        }
        self.build.pattern.validate_replacement(word)?;
        let replacement_len = self
            .build
            .replacement_len
            .checked_add(1)
            .ok_or(DefinitionBuildError::CapacityOverflow)?;
        self.build
            .words
            .try_reserve(1)
            .map_err(|_| DefinitionBuildError::AllocationFailed)?;
        self.build.words.push(word);
        self.build.replacement_len = replacement_len;
        Ok(())
    }

    #[inline(always)]
    pub fn set_origin(&mut self, origin: crate::token::OriginId) {
        self.build.origin = origin;
    }

    #[must_use]
    pub fn replacement_words(&self) -> Vec<TokenWord> {
        self.build.words[self.build.parameter_len as usize..].to_vec()
    }
}

/// Revision-owned append-only store of immutable macro definitions.
pub(crate) struct DefinitionArena {
    entries: Vec<Rc<StoredDefinition>>,
    group_depth: u32,
    next_build_serial: u32,
    active_build: Option<ActiveDefinitionBuild>,
    active_writer: Option<NonZeroU32>,
    accounting: MemoryAccounting,
}

impl DefinitionArena {
    pub(super) fn new(accounting: MemoryAccounting) -> Self {
        Self {
            entries: Vec::new(),
            group_depth: 0,
            next_build_serial: 1,
            active_build: None,
            active_writer: None,
            accounting,
        }
    }

    pub(crate) fn cursor(&self) -> u32 {
        assert!(self.active_writer.is_none());
        u32::try_from(self.entries.len()).expect("definition count fits in u32")
    }

    pub(crate) fn validates_cursor(&self, cursor: u32) -> bool {
        (cursor as usize) <= self.entries.len()
    }

    pub(crate) fn close_open_groups(&mut self) {
        assert!(self.active_writer.is_none());
        self.active_build = None;
        self.group_depth = 0;
    }

    pub(crate) fn admit_macro_definition(
        &self,
        id: DefinitionRef,
    ) -> Option<AdmittedMacroDefinition> {
        let stored = self.entries.get(id.index())?;
        if stored.parameter_len == 0 && stored.words.is_empty() {
            return Some(AdmittedMacroDefinition::SimpleMacro {
                pattern: stored.pattern,
                body: None,
            });
        }
        let body = ResidentMacroBody {
            definition: id,
            stored: Rc::clone(stored),
            offset: 0,
        };
        if stored.parameter_len == 0 {
            Some(AdmittedMacroDefinition::SimpleMacro {
                pattern: stored.pattern,
                body: Some(body),
            })
        } else {
            Some(AdmittedMacroDefinition::MatchingMacro {
                pattern: stored.pattern,
                parameter_len: stored.parameter_len as usize,
                body,
            })
        }
    }

    pub(crate) fn admit_macro_body(
        &self,
        id: DefinitionRef,
    ) -> Option<(MacroParameterPattern, usize, ResidentMacroBody)> {
        let stored = self.entries.get(id.index())?;
        let body = ResidentMacroBody {
            definition: id,
            stored: Rc::clone(stored),
            offset: 0,
        };
        Some((stored.pattern, stored.parameter_len as usize, body))
    }

    pub(crate) fn contents_equal(&self, left: DefinitionRef, right: DefinitionRef) -> bool {
        if left == right {
            return true;
        }
        let Some(left) = self.entries.get(left.index()) else {
            return false;
        };
        let Some(right) = self.entries.get(right.index()) else {
            return false;
        };
        left.pattern == right.pattern
            && left.parameter_len == right.parameter_len
            && left.words == right.words
    }

    pub(crate) fn allocate(
        &mut self,
        parameter_text: &[TokenWord],
        replacement_text: &[TokenWord],
    ) -> Result<DefinitionRef, DefinitionAllocationError> {
        if self.active_build.is_some() || self.active_writer.is_some() {
            return Err(DefinitionAllocationError::InvalidDefinition);
        }
        self.allocate_from_iter(
            parameter_text.iter().copied(),
            replacement_text.iter().copied(),
        )
    }

    pub(crate) fn allocate_from_iter<Parameters, Replacement>(
        &mut self,
        parameter_text: Parameters,
        replacement_text: Replacement,
    ) -> Result<DefinitionRef, DefinitionAllocationError>
    where
        Parameters: ExactSizeIterator<Item = TokenWord>,
        Replacement: ExactSizeIterator<Item = TokenWord>,
    {
        if self.active_build.is_some() || self.active_writer.is_some() {
            return Err(DefinitionAllocationError::InvalidDefinition);
        }
        let mut builder = DefinitionBuilder::new();
        for word in parameter_text {
            builder.push_parameter(word).map_err(map_build_error)?;
        }
        builder.finish_parameters().map_err(map_build_error)?;
        for word in replacement_text {
            builder.push_replacement(word).map_err(map_build_error)?;
        }
        builder.seal().map_err(map_build_error)?;
        self.publish(&mut builder)
    }

    pub(crate) fn publish(
        &mut self,
        builder: &mut DefinitionBuilder,
    ) -> Result<DefinitionRef, DefinitionAllocationError> {
        if self.active_build.is_some() || self.active_writer.is_some() {
            return Err(DefinitionAllocationError::InvalidDefinition);
        }
        self.validate_builder(builder)?;
        self.reserve_batch(1, builder.words().len())?;
        Ok(self.publish_prevalidated(builder))
    }

    pub(crate) fn publish_prevalidated(
        &mut self,
        builder: &mut DefinitionBuilder,
    ) -> DefinitionRef {
        let words = builder.data.words.clone().into_boxed_slice();
        let parameter_len = builder.data.parameter_len;
        let pattern = builder.data.pattern.finish();
        builder.data.phase = DefinitionBuildPhase::Published;
        self.push_stored(
            words,
            parameter_len,
            crate::token::OriginId::UNKNOWN,
            pattern,
        )
    }

    pub(crate) fn publish_format_row(
        &mut self,
        row: &crate::format::schema::FormatDefinition,
    ) -> Result<DefinitionRef, DefinitionAllocationError> {
        if self.active_build.is_some() || self.active_writer.is_some() {
            return Err(DefinitionAllocationError::InvalidDefinition);
        }
        let parameter_len = u32::try_from(row.parameter_text.len())
            .map_err(|_| DefinitionAllocationError::CapacityOverflow)?;
        let word_len = row
            .parameter_text
            .len()
            .checked_add(row.replacement_text.len())
            .ok_or(DefinitionAllocationError::CapacityOverflow)?;
        let mut pattern = MacroParameterPatternBuilder::new();
        let mut words = Vec::new();
        words
            .try_reserve_exact(word_len)
            .map_err(|_| DefinitionAllocationError::AllocationFailed)?;
        for &raw in &row.parameter_text {
            let word = TokenWord::from_raw(raw);
            pattern
                .push_parameter(word)
                .map_err(DefinitionBuildError::from)
                .map_err(map_build_error)?;
            words.push(word);
        }
        for &raw in &row.replacement_text {
            let word = TokenWord::from_raw(raw);
            pattern
                .validate_replacement(word)
                .map_err(DefinitionBuildError::from)
                .map_err(map_build_error)?;
            words.push(word);
        }
        self.reserve_batch(1, 0)?;
        Ok(self.push_stored(
            words.into_boxed_slice(),
            parameter_len,
            crate::token::OriginId::UNKNOWN,
            pattern.finish(),
        ))
    }

    pub(crate) fn validate_builder(
        &self,
        builder: &DefinitionBuilder,
    ) -> Result<(), DefinitionAllocationError> {
        builder.validate_completed()?;
        u32::try_from(builder.words().len())
            .map_err(|_| DefinitionAllocationError::CapacityOverflow)?;
        Ok(())
    }

    pub(crate) fn reserve_batch(
        &mut self,
        rows: usize,
        _words: usize,
    ) -> Result<(), DefinitionAllocationError> {
        self.entries
            .len()
            .checked_add(rows)
            .and_then(|len| u32::try_from(len).ok())
            .ok_or(DefinitionAllocationError::CapacityOverflow)?;
        self.entries
            .try_reserve(rows)
            .map_err(|_| DefinitionAllocationError::AllocationFailed)
    }

    pub(crate) fn reserve_format_batch(
        &mut self,
        rows: usize,
        words: usize,
    ) -> Result<(), DefinitionAllocationError> {
        self.reserve_batch(rows, words)
    }

    pub(crate) fn begin_group(&mut self) -> Result<(), DefinitionAllocationError> {
        if self.active_build.is_some() || self.active_writer.is_some() {
            return Err(DefinitionAllocationError::InvalidDefinition);
        }
        self.group_depth = self
            .group_depth
            .checked_add(1)
            .ok_or(DefinitionAllocationError::CapacityOverflow)?;
        Ok(())
    }

    pub(crate) fn end_group(&mut self) {
        assert!(
            self.active_build.is_none() && self.active_writer.is_none(),
            "definition scan crosses group exit"
        );
        self.group_depth = self
            .group_depth
            .checked_sub(1)
            .expect("definition group stack matches TeX groups");
    }

    pub(crate) fn begin_build(
        &mut self,
        destination: DefinitionDestination,
        origin: crate::token::OriginId,
    ) -> Result<DefinitionBuildKey, DefinitionAllocationError> {
        if self.active_build.is_some() || self.active_writer.is_some() {
            return Err(DefinitionAllocationError::InvalidDefinition);
        }
        if destination == DefinitionDestination::Local && self.group_depth == 0 {
            return Err(DefinitionAllocationError::InvalidDefinition);
        }
        let serial = NonZeroU32::new(self.next_build_serial)
            .ok_or(DefinitionAllocationError::CapacityOverflow)?;
        self.next_build_serial = self
            .next_build_serial
            .checked_add(1)
            .ok_or(DefinitionAllocationError::CapacityOverflow)?;
        self.active_build = Some(ActiveDefinitionBuild {
            serial,
            words: Vec::new(),
            parameter_len: 0,
            replacement_len: 0,
            pattern: MacroParameterPatternBuilder::new(),
            origin,
            phase: DefinitionBuildPhase::OpenParameters,
        });
        Ok(DefinitionBuildKey { serial })
    }

    pub(crate) fn admit_build_writer(
        &mut self,
        key: DefinitionBuildKey,
        phase: DefinitionBuildPhase,
    ) -> Result<DefinitionBuildWriter, DefinitionBuildError> {
        if self.active_writer.is_some() {
            return Err(DefinitionBuildError::InvalidPhase);
        }
        let Some(build) = self.active_build.take() else {
            return Err(DefinitionBuildError::InvalidPhase);
        };
        if build.serial != key.serial || build.phase != phase {
            self.active_build = Some(build);
            return Err(DefinitionBuildError::InvalidPhase);
        }
        self.active_writer = Some(build.serial);
        Ok(DefinitionBuildWriter { build })
    }

    pub(crate) fn release_build_writer(
        &mut self,
        writer: DefinitionBuildWriter,
    ) -> Result<DefinitionBuildKey, DefinitionBuildError> {
        let build = writer.build;
        if self.active_writer != Some(build.serial) || self.active_build.is_some() {
            self.active_writer = None;
            self.active_build = Some(build);
            return Err(DefinitionBuildError::InvalidPhase);
        }
        self.active_writer = None;
        let serial = build.serial;
        self.active_build = Some(build);
        Ok(DefinitionBuildKey { serial })
    }

    fn active_build_mut(
        &mut self,
        key: DefinitionBuildKey,
    ) -> Result<&mut ActiveDefinitionBuild, DefinitionBuildError> {
        self.active_build
            .as_mut()
            .filter(|build| build.serial == key.serial)
            .ok_or(DefinitionBuildError::InvalidPhase)
    }

    pub(crate) fn push_parameter(
        &mut self,
        key: DefinitionBuildKey,
        word: TokenWord,
    ) -> Result<(), DefinitionBuildError> {
        let build = self.active_build_mut(key)?;
        if build.phase != DefinitionBuildPhase::OpenParameters {
            return Err(DefinitionBuildError::InvalidPhase);
        }
        let mut pattern = build.pattern;
        pattern.push_parameter(word)?;
        let parameter_len = build
            .parameter_len
            .checked_add(1)
            .ok_or(DefinitionBuildError::CapacityOverflow)?;
        build
            .words
            .try_reserve(1)
            .map_err(|_| DefinitionBuildError::AllocationFailed)?;
        build.words.push(word);
        build.parameter_len = parameter_len;
        build.pattern = pattern;
        Ok(())
    }

    pub(crate) fn finish_parameters(
        &mut self,
        key: DefinitionBuildKey,
    ) -> Result<(), DefinitionBuildError> {
        let build = self.active_build_mut(key)?;
        if build.phase != DefinitionBuildPhase::OpenParameters {
            return Err(DefinitionBuildError::InvalidPhase);
        }
        build.phase = DefinitionBuildPhase::OpenReplacement;
        Ok(())
    }

    pub(crate) fn set_build_origin(
        &mut self,
        key: DefinitionBuildKey,
        origin: crate::token::OriginId,
    ) -> Result<(), DefinitionBuildError> {
        self.active_build_mut(key)?.origin = origin;
        Ok(())
    }

    pub(crate) fn push_replacement(
        &mut self,
        key: DefinitionBuildKey,
        word: TokenWord,
    ) -> Result<(), DefinitionBuildError> {
        let build = self.active_build_mut(key)?;
        if build.phase != DefinitionBuildPhase::OpenReplacement {
            return Err(DefinitionBuildError::InvalidPhase);
        }
        build.pattern.validate_replacement(word)?;
        let replacement_len = build
            .replacement_len
            .checked_add(1)
            .ok_or(DefinitionBuildError::CapacityOverflow)?;
        build
            .words
            .try_reserve(1)
            .map_err(|_| DefinitionBuildError::AllocationFailed)?;
        build.words.push(word);
        build.replacement_len = replacement_len;
        Ok(())
    }

    pub(crate) fn seal_build(
        &mut self,
        key: DefinitionBuildKey,
    ) -> Result<DefinitionRef, DefinitionBuildError> {
        let Some(build) = self
            .active_build
            .as_ref()
            .filter(|build| build.serial == key.serial)
        else {
            return Err(DefinitionBuildError::InvalidPhase);
        };
        if build.phase != DefinitionBuildPhase::OpenReplacement {
            return Err(DefinitionBuildError::InvalidPhase);
        }
        self.entries
            .len()
            .checked_add(1)
            .and_then(|len| u32::try_from(len).ok())
            .ok_or(DefinitionBuildError::CapacityOverflow)?;
        self.entries
            .try_reserve(1)
            .map_err(|_| DefinitionBuildError::AllocationFailed)?;
        let build = self.active_build.take().expect("validated active build");
        Ok(self.push_stored(
            build.words.into_boxed_slice(),
            build.parameter_len,
            build.origin,
            build.pattern.finish(),
        ))
    }

    pub(crate) fn abort_build(&mut self, key: DefinitionBuildKey) {
        if self
            .active_build
            .as_ref()
            .is_some_and(|build| build.serial == key.serial)
        {
            assert!(
                self.active_writer.is_none(),
                "definition writer is still admitted"
            );
            self.active_build = None;
        }
    }

    pub(crate) fn promote_global(
        &mut self,
        id: DefinitionRef,
    ) -> Result<DefinitionRef, DefinitionAllocationError> {
        if self.active_build.is_some() || self.active_writer.is_some() {
            return Err(DefinitionAllocationError::InvalidDefinition);
        }
        if id.index() >= self.entries.len() {
            return Err(DefinitionAllocationError::InvalidDefinition);
        }
        Ok(id)
    }

    #[must_use]
    #[inline(always)]
    pub(crate) fn get(&self, id: DefinitionRef) -> DefinitionView<'_> {
        let stored = self
            .entries
            .get(id.index())
            .expect("definition entry is live");
        DefinitionView { stored }
    }

    #[must_use]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    #[must_use]
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn push_stored(
        &mut self,
        words: Box<[TokenWord]>,
        parameter_len: u32,
        origin: crate::token::OriginId,
        pattern: MacroParameterPattern,
    ) -> DefinitionRef {
        let row = NonZeroU32::new(
            u32::try_from(self.entries.len() + 1).expect("definition row fits in u32"),
        )
        .expect("definition row is nonzero");
        let stored = StoredDefinition::new(
            words,
            parameter_len,
            origin,
            pattern,
            self.accounting.clone(),
        );
        self.entries.push(stored);
        DefinitionRef::from_row(row)
    }
}

fn map_build_error(error: DefinitionBuildError) -> DefinitionAllocationError {
    match error {
        DefinitionBuildError::AllocationFailed => DefinitionAllocationError::AllocationFailed,
        DefinitionBuildError::CapacityOverflow => DefinitionAllocationError::CapacityOverflow,
        DefinitionBuildError::InvalidPhase | DefinitionBuildError::InvalidProgram(_) => {
            DefinitionAllocationError::InvalidDefinition
        }
    }
}

fn definition_memory_words(word_len: usize) -> usize {
    word_len
        .checked_mul(std::mem::size_of::<TokenWord>())
        .and_then(|bytes| bytes.checked_add(std::mem::size_of::<usize>() - 1))
        .map(|bytes| bytes / std::mem::size_of::<usize>())
        .and_then(|words| words.checked_add(DEFINITION_HEADER_WORDS))
        .expect("validated definition length has a canonical word count")
}

pub struct DefinitionView<'a> {
    stored: &'a StoredDefinition,
}

#[derive(Clone, Copy)]
pub struct DefinitionWords<'a> {
    words: &'a [TokenWord],
}

impl<'a> DefinitionWords<'a> {
    #[must_use]
    pub const fn len(self) -> usize {
        self.words.len()
    }

    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.words.is_empty()
    }

    #[must_use]
    pub fn get(self, index: usize) -> Option<TokenWord> {
        self.words.get(index).copied()
    }

    #[must_use]
    pub fn iter(self) -> DefinitionWordIter<'a> {
        DefinitionWordIter {
            words: self.words.iter(),
        }
    }

    #[must_use]
    pub fn to_vec(self) -> Vec<TokenWord> {
        self.words.to_vec()
    }
}

impl core::fmt::Debug for DefinitionWords<'_> {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.debug_list().entries(self.iter()).finish()
    }
}

impl<T> PartialEq<T> for DefinitionWords<'_>
where
    T: AsRef<[TokenWord]> + ?Sized,
{
    fn eq(&self, other: &T) -> bool {
        self.words == other.as_ref()
    }
}

impl PartialEq for DefinitionWords<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.words == other.words
    }
}

impl Eq for DefinitionWords<'_> {}

impl<'a> IntoIterator for DefinitionWords<'a> {
    type Item = TokenWord;
    type IntoIter = DefinitionWordIter<'a>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

pub struct DefinitionWordIter<'a> {
    words: core::slice::Iter<'a, TokenWord>,
}

impl Iterator for DefinitionWordIter<'_> {
    type Item = TokenWord;

    fn next(&mut self) -> Option<Self::Item> {
        self.words.next().copied()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.words.size_hint()
    }
}

impl ExactSizeIterator for DefinitionWordIter<'_> {}

impl DefinitionView<'_> {
    #[must_use]
    pub fn parameter_pattern(&self) -> MacroParameterPattern {
        self.stored.pattern
    }

    #[must_use]
    pub fn parameter_text(&self) -> DefinitionWords<'_> {
        DefinitionWords {
            words: self.stored.parameters(),
        }
    }

    #[must_use]
    pub fn replacement_text(&self) -> DefinitionWords<'_> {
        DefinitionWords {
            words: self.stored.replacement(),
        }
    }

    #[must_use]
    pub fn replacement_word(&self, index: usize) -> Option<TokenWord> {
        self.stored.replacement().get(index).copied()
    }

    pub(crate) fn semantic_identity(&self) -> Option<u64> {
        let mut identity = StateHasher::new(DEFINITION_IDENTITY_V2_DOMAIN);
        identity.tag(PARAMETER_START);
        for word in self.parameter_text().iter() {
            identity.u32(word.raw());
        }
        identity.tag(PARAMETER_END);
        identity.u32(self.parameter_text().len() as u32);
        identity.tag(REPLACEMENT_START);
        for word in self.replacement_text().iter() {
            identity.u32(word.raw());
        }
        identity.tag(REPLACEMENT_END);
        identity.u32(self.replacement_text().len() as u32);
        Some(identity.finish().max(1))
    }

    #[must_use]
    pub fn definition_origin(&self) -> crate::token::OriginId {
        self.stored.origin
    }

    pub(crate) fn capture_format(&self) -> crate::format::schema::FormatDefinition {
        crate::format::schema::FormatDefinition {
            parameter_text: self
                .parameter_text()
                .iter()
                .map(|word| word.raw())
                .collect(),
            replacement_text: self
                .replacement_text()
                .iter()
                .map(|word| word.raw())
                .collect(),
        }
    }
}
