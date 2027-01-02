//! Already-admitted, interpretation-neutral command-state borrow.

use crate::InteractionMode;
use crate::definition_arena::{DefinitionRef, DefinitionView, ResidentMacroBody};
use crate::durable_arena::{DurableAllocationError, GlueId, TokenListId, TokenListView};
use crate::env::banks::IntParam;
use crate::env::{AssignmentScope, CodeTableKind, DurableNodeMetadata, StateError};
use crate::glue::GlueSpec;
#[cfg(test)]
use crate::interner::InternerAccessError;
use crate::interner::{ControlSequenceKind, Symbol, SymbolId};
use crate::meaning::{Meaning, MeaningWord, ResolvedMeaning};
use crate::page_node_arena::PageListId;
use crate::provenance::OriginRecord;
use crate::scaled::Scaled;
use crate::shipout_scratch::ShipoutScratchListId;
use crate::token::TokenWord;
use crate::world::{InputDependency, WorldError};

mod page_material;
mod pdf_commands;
#[cfg(test)]
mod tests;

/// The two line sources reachable by command delivery.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CommandLineSource<'a> {
    Terminal {
        prompt: &'a str,
    },
    /// TeX82 §363: `print_ln`, the buffered file line, then `prompt_input("=>")`.
    PausedFileLine {
        line: &'a str,
    },
    /// TeX82 §484: `print_ln`, `sprint_cs`, then `prompt_input("=")`.
    ReadTarget {
        target: Symbol,
    },
    Stream(crate::world::StreamSlot),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CommandBoxKind {
    Horizontal,
    Vertical,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum BoxDimension {
    Width,
    Height,
    Depth,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum PenaltyArrayKind {
    InterLine,
    Club,
    Widow,
    DisplayWidow,
}

/// A font identifier supplied either as a qualified retained spelling or as
/// an admitted command symbol.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FontIdentifier {
    Symbol(Symbol),
    Qualified(SymbolId),
}

impl From<Symbol> for FontIdentifier {
    fn from(value: Symbol) -> Self {
        Self::Symbol(value)
    }
}

impl From<SymbolId> for FontIdentifier {
    fn from(value: SymbolId) -> Self {
        Self::Qualified(value)
    }
}

impl PenaltyArrayKind {
    const fn storage(self) -> crate::env::banks::TokParam {
        match self {
            Self::InterLine => crate::env::banks::TokParam::INTER_LINE_PENALTIES_INTERNAL,
            Self::Club => crate::env::banks::TokParam::CLUB_PENALTIES_INTERNAL,
            Self::Widow => crate::env::banks::TokParam::WIDOW_PENALTIES_INTERNAL,
            Self::DisplayWidow => crate::env::banks::TokParam::DISPLAY_WIDOW_PENALTIES_INTERNAL,
        }
    }

    /// Identifies the private token-parameter cell which backs one e-TeX
    /// penalty array.
    ///
    /// The cell identity is needed by the synchronous group-restoration
    /// renderer after the journal has restored its live value. The payload
    /// remains private durable storage; callers receive only the semantic
    /// array kind.
    #[must_use]
    pub const fn from_storage_parameter(parameter: crate::env::banks::TokParam) -> Option<Self> {
        match parameter.raw() {
            raw if raw == Self::InterLine.storage().raw() => Some(Self::InterLine),
            raw if raw == Self::Club.storage().raw() => Some(Self::Club),
            raw if raw == Self::Widow.storage().raw() => Some(Self::Widow),
            raw if raw == Self::DisplayWidow.storage().raw() => Some(Self::DisplayWidow),
            _ => None,
        }
    }
}

/// One detached indent/width pair in TeX's current `\parshape` value.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ParagraphShapeLine {
    pub indent: Scaled,
    pub width: Scaled,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PrepareMagDiagnostic {
    IllegalMagnification { attempted: i32 },
    IncompatibleMagnification { attempted: i32, retained: i32 },
}

/// Detached TeX-shaped resource counters for terminal job reporting.
///
/// This value contains no store, generation, or host handle. Execution-owned
/// stack maxima may be filled by the caller after detachment because those
/// stacks do not belong to `tex-state`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EngineUsageStatistics {
    pub capacity_profile: crate::EngineCapacityProfile,
    pub strings: usize,
    pub string_capacity: usize,
    pub string_characters: usize,
    pub string_character_capacity: usize,
    pub memory_words: usize,
    pub memory_word_capacity: usize,
    pub control_sequences: usize,
    pub font_info_words: usize,
    pub fonts: usize,
    pub hyphenation_exceptions: usize,
    pub hyphenation_exception_capacity: usize,
    pub input_stack: usize,
    pub nest_stack: usize,
    pub parameter_stack: usize,
    pub buffer_stack: usize,
    pub save_stack: usize,
}

const TEX82_STRING_BASELINE: usize = 1_027;
const TEX82_CHARACTER_BASELINE: usize = 106_808;
const ETEX26_STRING_BASELINE: usize = 1_082;
const ETEX26_CHARACTER_BASELINE: usize = 107_729;
/// Detached TeX string-pool coordinates serialized at the format boundary.
///
/// Typed owners retain the actual bytes. This record models only the
/// canonical `make_string` transition shared by control sequences, file
/// names, font identifiers, and format identifiers.
#[derive(Clone, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub(crate) struct StringPoolFormatState {
    version: u8,
    strings: usize,
    characters: usize,
    max_strings: usize,
    pool_size: usize,
    recycled: std::collections::BTreeSet<String>,
    memory: MainMemoryFormatState,
}

impl StringPoolFormatState {
    pub(crate) fn capacity_profile(&self) -> Option<crate::EngineCapacityProfile> {
        crate::EngineCapacityProfile::from_string_pool_coordinates(self.max_strings, self.pool_size)
    }
}

/// Aggregate TeX82 main-memory state retained by a dumped format.
///
/// TeX's observable statistics need the live low/high word totals and the
/// persistent allocator extents, but not `mem` addresses, free-list links, or
/// Rust allocation sizes. Keeping only these four coordinates makes the
/// compatibility boundary explicit without recreating TeX's heap layout.
#[derive(Clone, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub(crate) struct MainMemoryFormatState {
    variable_live: usize,
    dynamic_live: usize,
    low_extent: usize,
    high_extent: usize,
}

const TEX82_STATIC_VARIABLE_WORDS: usize = 20;
const TEX82_STATIC_DYNAMIC_WORDS: usize = 14;
const TEX82_INITIAL_LOW_EXTENT: usize = 1_021;
const TEX82_LOW_GROWTH_WORDS: usize = 1_000;

#[derive(Clone, Copy, Debug)]
struct MainMemoryRuntime {
    variable_live: usize,
    dynamic_live: usize,
    low_extent: usize,
    high_extent: usize,
    capacity: usize,
}

impl Default for MainMemoryRuntime {
    fn default() -> Self {
        let capacity = crate::EngineCapacityProfile::Tex82Etex
            .configuration()
            .main_memory_words;
        Self {
            variable_live: TEX82_STATIC_VARIABLE_WORDS,
            dynamic_live: TEX82_STATIC_DYNAMIC_WORDS,
            low_extent: TEX82_INITIAL_LOW_EXTENT,
            high_extent: TEX82_STATIC_DYNAMIC_WORDS,
            capacity,
        }
    }
}

impl MainMemoryRuntime {
    fn allocate(&mut self, variable: usize, dynamic: usize) {
        self.variable_live = self
            .variable_live
            .checked_add(variable)
            .expect("TeX variable-memory accounting overflow");
        self.dynamic_live = self
            .dynamic_live
            .checked_add(dynamic)
            .expect("TeX dynamic-memory accounting overflow");
        let variable_peak = self.variable_live;
        while self.low_extent < variable_peak {
            self.low_extent = self
                .low_extent
                .checked_add(TEX82_LOW_GROWTH_WORDS)
                .expect("TeX low-memory extent overflow");
        }
        self.high_extent = self.high_extent.max(self.dynamic_live);
    }

    fn free(&mut self, variable: usize, dynamic: usize) {
        self.variable_live = self
            .variable_live
            .checked_sub(variable)
            .expect("freed more TeX variable memory than was live");
        self.dynamic_live = self
            .dynamic_live
            .checked_sub(dynamic)
            .expect("freed more TeX dynamic memory than was live");
    }

    fn observe_transient(&mut self, variable: usize, dynamic: usize) {
        self.allocate(variable, dynamic);
        self.free(variable, dynamic);
    }

    fn capture_format_state(
        &self,
        variable_live: usize,
        dynamic_live: usize,
    ) -> MainMemoryFormatState {
        let mut state = Self {
            variable_live,
            dynamic_live,
            low_extent: self.low_extent,
            high_extent: self.high_extent,
            capacity: self.capacity,
        };
        state.observe_transient(0, 0);
        MainMemoryFormatState {
            variable_live: state.variable_live,
            dynamic_live: state.dynamic_live,
            low_extent: state.low_extent,
            high_extent: state.high_extent,
        }
    }

    fn restore_format_state(
        state: MainMemoryFormatState,
        profile: crate::EngineCapacityProfile,
    ) -> Result<Self, String> {
        let capacity = profile.configuration().main_memory_words;
        let memory_words = state.low_extent.checked_add(state.high_extent);
        let failed = if state.variable_live < TEX82_STATIC_VARIABLE_WORDS {
            Some("variable_live<static_variable_words")
        } else if state.dynamic_live < TEX82_STATIC_DYNAMIC_WORDS {
            Some("dynamic_live<static_dynamic_words")
        } else if state.low_extent < TEX82_INITIAL_LOW_EXTENT {
            Some("low_extent<initial_low_extent")
        } else if state.low_extent < state.variable_live {
            Some("low_extent<variable_live")
        } else if state.high_extent < state.dynamic_live {
            Some("high_extent<dynamic_live")
        } else if memory_words.is_none() {
            Some("low_extent+high_extent overflow")
        } else if memory_words.is_some_and(|words| words > capacity) {
            Some("memory_words>capacity")
        } else {
            None
        };
        if let Some(failed) = failed {
            return Err(format!(
                "invalid main-memory format coordinates: variable_live={}, dynamic_live={}, low_extent={}, high_extent={}, memory_words={}, capacity={}, profile={profile:?}, failed={failed}",
                state.variable_live,
                state.dynamic_live,
                state.low_extent,
                state.high_extent,
                memory_words.map_or("overflow".to_owned(), |words| words.to_string()),
                capacity,
            ));
        }
        Ok(Self {
            variable_live: state.variable_live,
            dynamic_live: state.dynamic_live,
            low_extent: state.low_extent,
            high_extent: state.high_extent,
            capacity,
        })
    }

    fn reported_words(&self) -> usize {
        self.low_extent.saturating_add(self.high_extent)
    }
}

#[cfg(test)]
mod main_memory_tests {
    use super::*;

    #[test]
    fn allocation_and_free_preserve_allocator_extents() {
        let mut memory = MainMemoryRuntime::default();
        memory.allocate(1_002, 600);
        assert_eq!((memory.low_extent, memory.high_extent), (2_021, 614));
        memory.free(1_002, 600);
        assert_eq!((memory.variable_live, memory.dynamic_live), (20, 14));
        assert_eq!(memory.reported_words(), 2_635);
    }

    #[test]
    fn format_restore_rejects_impossible_coordinates() {
        let state = MainMemoryFormatState {
            variable_live: 20,
            dynamic_live: 15,
            low_extent: 1_021,
            high_extent: 14,
        };
        assert_eq!(
            MainMemoryRuntime::restore_format_state(
                state,
                crate::EngineCapacityProfile::Tex82Etex,
            )
                .expect_err("high extent cannot trail live dynamic words"),
            "invalid main-memory format coordinates: variable_live=20, dynamic_live=15, low_extent=1021, high_extent=14, memory_words=1035, capacity=250000, profile=Tex82Etex, failed=high_extent<dynamic_live"
        );
    }
}

#[derive(Clone, Debug)]
pub(crate) struct EngineUsageCheckpoint(std::sync::Arc<EngineUsageRuntime>);

#[derive(Clone, Debug)]
pub(crate) struct EngineUsageRuntime {
    profile: crate::EngineCapacityProfile,
    strings: usize,
    characters: usize,
    init_str_ptr: usize,
    init_pool_ptr: usize,
    max_strings: usize,
    pool_size: usize,
    recycled: crate::string_pool::RecycledStringPool,
    memory: MainMemoryRuntime,
}

impl Default for EngineUsageRuntime {
    fn default() -> Self {
        let profile = crate::EngineCapacityProfile::Tex82Etex;
        let capacities = profile.configuration();
        Self {
            profile,
            strings: TEX82_STRING_BASELINE,
            characters: TEX82_CHARACTER_BASELINE,
            init_str_ptr: TEX82_STRING_BASELINE,
            init_pool_ptr: TEX82_CHARACTER_BASELINE,
            max_strings: capacities.max_strings,
            pool_size: capacities.pool_size,
            recycled: crate::string_pool::RecycledStringPool::default(),
            memory: MainMemoryRuntime::default(),
        }
    }
}

impl EngineUsageRuntime {
    pub(crate) fn checkpoint(&self) -> EngineUsageCheckpoint {
        EngineUsageCheckpoint(std::sync::Arc::new(self.clone()))
    }

    pub(crate) fn restore_checkpoint(&mut self, checkpoint: &EngineUsageCheckpoint) {
        *self = checkpoint.0.as_ref().clone();
    }

    pub(crate) fn fork_checkpoint(checkpoint: &EngineUsageCheckpoint) -> Self {
        checkpoint.0.as_ref().clone()
    }

    fn allocate_strings(&mut self, strings: usize, characters: usize) {
        self.strings = self.strings.saturating_add(strings);
        self.characters = self.characters.saturating_add(characters);
    }

    pub(crate) fn make_string(&mut self, value: &str) {
        self.allocate_strings(1, value.len());
        self.recycled.insert(value);
    }

    fn slow_make_string(&mut self, value: &str) {
        if self.recycled.insert(value) {
            self.allocate_strings(1, value.len());
        }
    }

    pub(crate) fn select_etex26_profile(&mut self) {
        self.strings = self
            .strings
            .saturating_add(ETEX26_STRING_BASELINE.saturating_sub(self.init_str_ptr));
        self.characters = self
            .characters
            .saturating_add(ETEX26_CHARACTER_BASELINE.saturating_sub(self.init_pool_ptr));
        self.init_str_ptr = self.init_str_ptr.max(ETEX26_STRING_BASELINE);
        self.init_pool_ptr = self.init_pool_ptr.max(ETEX26_CHARACTER_BASELINE);
    }

    pub(crate) fn select_capacity_profile(&mut self, profile: crate::EngineCapacityProfile) {
        let capacities = profile.configuration();
        let max_strings = capacities.max_strings;
        let pool_size = capacities.pool_size;
        assert!(
            self.max_strings <= max_strings
                && self.pool_size <= pool_size
                && self.strings <= max_strings
                && self.characters <= pool_size,
            "executable string-pool selection cannot shrink the session profile"
        );
        self.max_strings = max_strings;
        self.pool_size = pool_size;
        self.memory.capacity = capacities.main_memory_words;
        self.profile = profile;
    }

    pub(crate) fn capture_format_state(
        &self,
        variable_live: usize,
        dynamic_live: usize,
    ) -> StringPoolFormatState {
        StringPoolFormatState {
            version: 2,
            strings: self.strings,
            characters: self.characters,
            max_strings: self.max_strings,
            pool_size: self.pool_size,
            recycled: self.recycled.to_format_strings(),
            memory: self
                .memory
                .capture_format_state(variable_live, dynamic_live),
        }
    }

    pub(crate) fn restore_format_state(state: &StringPoolFormatState) -> Result<Self, String> {
        if state.version != 2 {
            return Err(format!(
                "unsupported string-pool format state version {}",
                state.version
            ));
        }
        let Some(profile) = crate::EngineCapacityProfile::from_string_pool_coordinates(
            state.max_strings,
            state.pool_size,
        ) else {
            return Err(format!(
                "unsupported string-pool capacity coordinates: max_strings={}, pool_size={}",
                state.max_strings, state.pool_size
            ));
        };
        let recycled_characters = state
            .recycled
            .iter()
            .try_fold(0_usize, |total, value| total.checked_add(value.len()));
        if state.strings < TEX82_STRING_BASELINE
            || state.characters < TEX82_CHARACTER_BASELINE
            || state.strings > state.max_strings
            || state.characters > state.pool_size
            || state.recycled.len() > state.strings
            || recycled_characters.is_none_or(|characters| characters > state.characters)
        {
            return Err(format!(
                "invalid string-pool format coordinates: strings={}, characters={}, max_strings={}, pool_size={}, recycled_strings={}, recycled_characters={}",
                state.strings,
                state.characters,
                state.max_strings,
                state.pool_size,
                state.recycled.len(),
                recycled_characters
                    .map_or("overflow".to_owned(), |characters| characters.to_string())
            ));
        }
        let memory = MainMemoryRuntime::restore_format_state(state.memory.clone(), profile)?;
        Ok(Self {
            profile,
            strings: state.strings,
            characters: state.characters,
            init_str_ptr: state.strings,
            init_pool_ptr: state.characters,
            max_strings: state.max_strings,
            pool_size: state.pool_size,
            recycled: crate::string_pool::RecycledStringPool::from_format_strings(&state.recycled),
            memory,
        })
    }

    pub(crate) fn observe_transient_memory(&mut self, variable: usize, dynamic: usize) {
        self.memory.observe_transient(variable, dynamic);
    }

    pub(crate) fn uses_etex_node_sizes(&self) -> bool {
        self.init_str_ptr >= ETEX26_STRING_BASELINE
    }

    pub(crate) const fn capacity_profile(&self) -> crate::EngineCapacityProfile {
        self.profile
    }

    pub(crate) fn capacities(&self) -> crate::EngineCapacityConfiguration {
        self.profile.configuration()
    }
}

impl crate::Universe {
    pub fn with_input_read_state<T>(
        &mut self,
        operation: impl FnOnce(&mut dyn crate::InputReadState) -> T,
    ) -> T {
        operation(&mut self.world.input_open_context())
    }

    /// Records scanner-owned one-word nodes while their owners coexist.
    pub fn observe_transient_token_words(&mut self, words: usize) {
        self.engine_usage
            .observe_transient_memory(0, words);
    }

    /// Detaches the state-owned portion of TeX82's terminal usage report.
    #[must_use]
    pub fn detach_engine_usage_statistics(&self) -> EngineUsageStatistics {
        let fonts = self.fonts.len();
        let font_parameter_words = self.state.font_parameter_words();
        let font_info_words = self
            .fonts
            .font_info_words(font_parameter_words);
        let hyphenation = self.hyphenation.exception_usage();
        EngineUsageStatistics {
            capacity_profile: self.engine_usage.capacity_profile(),
            strings: self
                .engine_usage
                .strings
                .saturating_sub(self.engine_usage.init_str_ptr),
            string_capacity: self
                .engine_usage
                .max_strings
                .saturating_sub(self.engine_usage.init_str_ptr),
            string_characters: self
                .engine_usage
                .characters
                .saturating_sub(self.engine_usage.init_pool_ptr),
            string_character_capacity: self
                .engine_usage
                .pool_size
                .saturating_sub(self.engine_usage.init_pool_ptr),
            memory_words: self.engine_usage.memory.reported_words(),
            memory_word_capacity: self.engine_usage.memory.capacity,
            control_sequences: self.interner().multiletter_len(),
            font_info_words,
            fonts: fonts.saturating_sub(1),
            hyphenation_exceptions: hyphenation.occupied,
            hyphenation_exception_capacity: hyphenation.capacity,
            input_stack: 0,
            nest_stack: 0,
            parameter_stack: 0,
            buffer_stack: 0,
            save_stack: 0,
        }
    }

    #[cfg(test)]
    pub(crate) fn resolve_symbol(&self, symbol: SymbolId) -> Result<&str, InternerAccessError> {
        self.interner().resolve_id(symbol)
    }

    #[inline(always)]
    pub fn meaning(&self, symbol: Symbol) -> ResolvedMeaning {
        self.compact_control_sequence_meaning_word(symbol).resolve()
    }

    /// Borrows the direct dense meaning row for an already-admitted symbol.
    ///
    /// The returned word remains tied to this immutable command-context
    /// borrow. Static meanings can be decoded in place; a macro caller must
    /// acquire an owner only when constructing the final owned command.
    #[inline(always)]
    pub fn compact_control_sequence_meaning_word(&self, symbol: Symbol) -> &MeaningWord {
        self.state
            .meaning_word(symbol)
            .expect("command symbols are admitted")
    }

    /// Assigns one already-resolved static or generation-local macro meaning.
    pub fn assign_resolved_meaning(
        &mut self,
        symbol: Symbol,
        meaning: ResolvedMeaning,
        scope: AssignmentScope,
    ) -> Result<(), StateError> {
        let word = match meaning {
            ResolvedMeaning::Static(Meaning::Font(font)) => {
                self.validate_font_root(font)?;
                MeaningWord::from_static(Meaning::Font(font))
            }
            ResolvedMeaning::Static(meaning) => MeaningWord::from_static(meaning),
            ResolvedMeaning::Macro { flags, definition } => {
                MeaningWord::macro_definition(flags, definition)
            }
        };
        self.state
            .assign_meaning(symbol, word, scope)
    }

    fn validate_font_root(&self, font: crate::ids::FontId) -> Result<(), StateError> {
        self.fonts
            .contains(font)
            .then_some(())
            .ok_or(StateError::ForeignSession)
    }

    fn assert_live_node_font_roots(&self, node: &crate::node::Node) {
        node.visit_fonts(|font| {
            assert!(
                self.fonts.contains(font),
                "durable node contains a font outside the admitted timeline"
            );
        });
    }

    pub fn resolve(&self, symbol: Symbol) -> &str {
        self.interner()
            .resolve_local(symbol)
            .expect("command symbols belong to the admitted session")
    }

    pub fn control_sequence_kind(&self, symbol: Symbol) -> ControlSequenceKind {
        self.interner()
            .qualify_local(symbol)
            .and_then(|id| self.interner().kind_id(id).ok())
            .expect("command symbols belong to the admitted session")
    }

    #[must_use]
    pub fn active_character_symbol(&self, ch: char) -> Option<Symbol> {
        self.interner()
            .active(ch)
            .map(SymbolId::symbol)
    }

    /// Interns TeX82's `active_base + c` definition cell on first use.
    ///
    /// Raw delivery can resolve an already-defined active character without
    /// allocation. Definition targets are different: `get_r_token` must make
    /// the cell addressable even when the active character has never had a
    /// meaning before.
    pub fn intern_active_character(&mut self, ch: char) -> Symbol {
        let id = self.interner_mut().intern_active(ch);
        self.intern_symbol(id)
    }

    #[must_use]
    pub fn frozen_primitive_meaning(&self, token: crate::token::Token) -> Option<Meaning> {
        match self.frozen_primitive_meaning_word(token)?.resolve() {
            ResolvedMeaning::Static(meaning) => Some(meaning),
            ResolvedMeaning::Macro { .. } => None,
        }
    }

    #[must_use]
    pub(crate) fn frozen_primitive_meaning_word(
        &self,
        token: crate::token::Token,
    ) -> Option<&MeaningWord> {
        let crate::token::Token::Frozen(frozen) = token else {
            return None;
        };
        self.primitive_registry
            .meanings
            .get(usize::from(frozen.primitive_index()?))
    }

    #[must_use]
    pub fn primitive_name(&self, meaning: Meaning) -> Option<&str> {
        self.primitive_registry.meanings
            .iter()
            .position(|candidate| {
                matches!(candidate.resolve(), ResolvedMeaning::Static(value) if value == meaning)
            })
            .map(|index| self.primitive_registry.names[index].as_str())
    }

    #[must_use]
    pub fn primitive_resolved(&self, name: &str) -> Option<ResolvedMeaning> {
        self.primitive_registry
            .names
            .iter()
            .position(|candidate| candidate == name)
            .map(|index| self.primitive_registry.meanings[index].resolve())
    }

    /// Resolves a previously bound immutable primitive by direct indexing.
    #[must_use]
    pub fn resolve_primitive_handle(&self, handle: crate::PrimitiveHandle) -> Option<Meaning> {
        if handle.session_epoch() != self.interner().epoch_identity()
            || handle.registry_len() != self.primitive_registry.meanings.len()
        {
            return None;
        }
        self.primitive_registry
            .meanings
            .get(handle.index())?
            .static_meaning()
    }

    #[inline(always)]
    pub fn definition(&self, id: DefinitionRef) -> DefinitionView {
        self.generation().definitions().get(id)
    }

    #[must_use]
    pub fn definition_contents_equal(&self, left: DefinitionRef, right: DefinitionRef) -> bool {
        self.generation().definitions().contents_equal(left, right)
    }

    /// Resolves one opaque definition reference into the exact resident macro
    /// body state. Header decoding and the optional local-region lease happen
    /// once here, before the input row becomes visible.
    pub fn admit_macro_body(
        &self,
        id: DefinitionRef,
    ) -> Option<(
        crate::macro_definition::MacroParameterPattern,
        usize,
        ResidentMacroBody,
    )> {
        self.generation().definitions().admit_macro_body(id)
    }

    /// Classifies one immutable definition while admitting only the owner an
    /// activation actually needs. Empty parameterless replacements retain no
    /// region owner on the ordinary path.
    pub fn admit_macro_definition(
        &self,
        id: DefinitionRef,
    ) -> Option<crate::AdmittedMacroDefinition> {
        self.generation().definitions().admit_macro_definition(id)
    }

    pub fn begin_definition_build(
        &mut self,
        global: bool,
        origin: crate::token::OriginId,
    ) -> Result<crate::DefinitionBuildKey, crate::DefinitionAllocationError> {
        let destination = if global || self.state.current_level() == 1 {
            crate::DefinitionDestination::Global
        } else {
            crate::DefinitionDestination::Local
        };
        self.generation_mut().definitions_mut().begin_build(destination, origin)
    }

    /// Admits one direct definition writer for the current synchronous scan
    /// episode. The writer must be returned before the caller suspends or
    /// crosses a rollback boundary.
    pub fn admit_definition_build_writer(
        &mut self,
        build: crate::DefinitionBuildKey,
        phase: crate::DefinitionBuildPhase,
    ) -> Result<crate::DefinitionBuildWriter, crate::DefinitionBuildError> {
        self.generation_mut().definitions_mut().admit_build_writer(build, phase)
    }

    /// Returns an episode writer to the semantic definition owner, retaining
    /// only its stable build frontier across a scanner continuation.
    pub fn release_definition_build_writer(
        &mut self,
        writer: crate::DefinitionBuildWriter,
    ) -> Result<crate::DefinitionBuildKey, crate::DefinitionBuildError> {
        self.generation_mut().definitions_mut().release_build_writer(writer)
    }

    pub fn push_definition_parameter(
        &mut self,
        build: crate::DefinitionBuildKey,
        word: TokenWord,
    ) -> Result<(), crate::DefinitionBuildError> {
        self.generation_mut().definitions_mut().push_parameter(build, word)
    }

    pub fn finish_definition_parameters(
        &mut self,
        build: crate::DefinitionBuildKey,
    ) -> Result<(), crate::DefinitionBuildError> {
        self.generation_mut().definitions_mut().finish_parameters(build)
    }

    pub fn push_definition_replacement(
        &mut self,
        build: crate::DefinitionBuildKey,
        word: TokenWord,
    ) -> Result<(), crate::DefinitionBuildError> {
        self.generation_mut().definitions_mut().push_replacement(build, word)
    }

    pub fn seal_definition_build(
        &mut self,
        build: crate::DefinitionBuildKey,
    ) -> Result<DefinitionRef, crate::DefinitionBuildError> {
        self.generation_mut().definitions_mut().seal_build(build)
    }

    pub fn abort_definition_build(&mut self, build: crate::DefinitionBuildKey) {
        self.generation_mut().definitions_mut().abort_build(build);
    }

    pub fn promote_definition_global(
        &mut self,
        definition: DefinitionRef,
    ) -> Result<DefinitionRef, crate::DefinitionAllocationError> {
        self.generation_mut().definitions_mut().promote_global(definition)
    }

    #[inline(always)]
    pub fn token_list(&self, id: TokenListId) -> TokenListView {
        self.generation().token_lists().get(id)
    }

    /// Publishes a copy-only coordinate for a final generation-owned node.
    pub fn node_token_list(&self, id: &TokenListId) -> crate::node::NodeTokenKey {
        self.generation()
            .token_lists()
            .node_key(id)
            .expect("stored token list belongs to the admitted generation")
    }

    /// Resolves a node coordinate through this already-admitted generation.
    #[must_use]
    pub fn node_token_words(
        &self,
        key: crate::node::NodeTokenKey,
    ) -> Option<crate::durable_arena::NodeTokenWords> {
        self.generation().token_lists().node_words_owned(key)
    }

    #[inline(always)]
    pub fn glue(&self, id: GlueId) -> GlueSpec {
        self.generation().glue().get(id)
    }

    pub fn allocate_glue(&mut self, value: GlueSpec) -> Result<GlueId, DurableAllocationError> {
        let id = self.generation_mut().glue_mut().allocate(value)?;
        self.engine_usage
            .observe_transient_memory(4, 0);
        Ok(id)
    }

    pub fn allocate_token_list(
        &mut self,
        words: &[TokenWord],
    ) -> Result<TokenListId, DurableAllocationError> {
        let id = self.generation_mut().token_lists_mut().allocate(words)?;
        self.engine_usage
            .observe_transient_memory(0, words.len().saturating_add(1));
        Ok(id)
    }

    /// Publishes a synthesized node-only immutable list once in this
    /// generation and returns its copy-only node coordinate.
    pub fn allocate_node_token_list(
        &mut self,
        words: &[TokenWord],
    ) -> Result<crate::node::NodeTokenKey, DurableAllocationError> {
        let id = self.allocate_token_list(words)?;
        Ok(self.node_token_list(&id))
    }

    fn resolve_origin_record(&self, origin: crate::token::OriginId) -> Option<OriginRecord> {
        match origin.decode() {
            crate::token::OriginEncoding::Arena(index) => self.generation().provenance().coordinate_at(index)
                .map(|coordinate| self.generation().provenance().get(coordinate)),
            crate::token::OriginEncoding::DirectSource(position) => {
                let region = self
                    .sources
                    .region_for_backed_position(position)?;
                let end = position.raw().checked_add(1)?.min(region.anchor().raw());
                Some(OriginRecord::SourceSpan(
                    self.sources
                        .span(
                            position,
                            crate::source_map::SourcePos::from_raw_for_store(end),
                        )
                        .ok()?,
                ))
            }
            crate::token::OriginEncoding::Unknown
            | crate::token::OriginEncoding::NoExpandFallback => None,
        }
    }

    /// Admits one compact command origin into the generation-typed
    /// provenance domain, then detaches all presentation before returning.
    /// The returned value contains no coordinate, source-map row, or backing
    /// owner and may safely survive rollback of the originating command.
    pub fn detach_diagnostic_origin(
        &mut self,
        origin: crate::token::OriginId,
        request: crate::DiagnosticOriginRequest<'_>,
    ) -> Result<crate::DetachedOriginDiagnostic, DurableAllocationError> {
        let record = self
            .resolve_origin_record(origin)
            .unwrap_or(OriginRecord::UnknownBootstrap);
        let (resolved, generated_origin) = self.detach_origin_source(record, request.demand);
        Ok(
            crate::provenance_resolver::ProvenanceResolver::admitted(request.demand)
                .detach_admitted_origin(request.message, record, resolved, generated_origin),
        )
    }

    /// Detaches the immutable source recipe needed by a committed output
    /// artifact. No source-map coordinate or backing owner escapes admission.
    #[must_use]
    pub fn detach_artifact_source_recipe(
        &self,
        origin: crate::token::OriginId,
    ) -> Option<crate::world::ArtifactSourceRecipe> {
        let record = self.resolve_origin_record(origin)?;
        let (registration, start, end) = match record {
            OriginRecord::Source(source) => {
                let registration = self
                    .sources
                    .registration_for_source(source.source())?;
                let start = source.byte_offset();
                (registration, start, start.saturating_add(1))
            }
            OriginRecord::SourceSpan(span) => {
                let registration = self.sources.registration_for_span(span)?;
                let region = registration.region();
                (
                    registration,
                    span.lo().raw().checked_sub(region.start.raw())?,
                    span.hi().raw().checked_sub(region.start.raw())?,
                )
            }
            _ => return None,
        };
        let (content, logical_path) = match registration.descriptor() {
            crate::source_map::SourceDescriptor::World { input_record, .. } => {
                let input = self.world.input_record(*input_record)?;
                (input.hash(), input.path().to_string_lossy().into_owned())
            }
            crate::source_map::SourceDescriptor::Generated(source) => (
                source.hash(),
                source.logical_path().unwrap_or("<generated>").to_owned(),
            ),
        };
        Some(crate::world::ArtifactSourceRecipe {
            content,
            logical_path,
            start,
            end,
        })
    }

    /// Resolves only the immutable physical range behind one token origin.
    ///
    /// Ordinary delivery keeps the four-byte origin packed beside the token;
    /// backup, observation, and diagnostics call this cold projection only
    /// when they need decoded source geometry.
    #[must_use]
    pub fn origin_source_range(
        &self,
        origin: crate::token::OriginId,
    ) -> Option<crate::provenance::OriginSourceRange> {
        let record = self.resolve_origin_record(origin)?;
        match record {
            OriginRecord::Source(source) => Some(crate::provenance::OriginSourceRange::new(
                source.source(),
                source.byte_offset(),
                source.byte_offset().saturating_add(1),
            )),
            OriginRecord::SourceSpan(span) => {
                let registration = self.sources.registration_for_span(span)?;
                let region = registration.region();
                Some(crate::provenance::OriginSourceRange::new(
                    region.source,
                    span.lo().raw().checked_sub(region.start.raw())?,
                    span.hi().raw().checked_sub(region.start.raw())?,
                ))
            }
            _ => None,
        }
    }

    fn detach_origin_source(
        &self,
        record: OriginRecord,
        demand: crate::ColdProvenanceDemand,
    ) -> (
        Option<crate::ResolvedSourceLocation>,
        Option<crate::DetachedGeneratedSourceSpan>,
    ) {
        let (registration, start, end) = match record {
            OriginRecord::SourceSpan(span) => {
                let Some(registration) = self.sources.registration_for_span(span)
                else {
                    return (None, None);
                };
                let region = registration.region();
                let Some(start) = span.lo().raw().checked_sub(region.start.raw()) else {
                    return (None, None);
                };
                let Some(end) = span.hi().raw().checked_sub(region.start.raw()) else {
                    return (None, None);
                };
                (registration, start, end)
            }
            OriginRecord::Source(source) => {
                let Some(registration) = self
                    .sources
                    .registration_for_source(source.source())
                else {
                    return (None, None);
                };
                let start = source.byte_offset();
                (registration, start, start.saturating_add(1))
            }
            _ => return (None, None),
        };
        let (logical_path, bytes, generated) = match registration.descriptor() {
            crate::source_map::SourceDescriptor::World { input_record, .. } => {
                let Some(record) = self.world.input_record(*input_record) else {
                    return (None, None);
                };
                let Some(bytes) = self.world.input_content(record.hash()) else {
                    return (None, None);
                };
                (
                    record.path().to_string_lossy().into_owned(),
                    bytes.to_vec(),
                    false,
                )
            }
            crate::source_map::SourceDescriptor::Generated(source) => (
                source.logical_path().unwrap_or("<generated>").to_owned(),
                source.bytes().to_vec(),
                true,
            ),
        };
        let span = crate::DetachedGeneratedSourceSpan {
            logical_path,
            bytes,
            start,
            end,
        };
        let resolved = crate::provenance_resolver::ProvenanceResolver::admitted(demand)
            .resolve_generated(&span);
        (resolved, generated.then_some(span))
    }

    #[inline(always)]
    pub fn count(&self, index: u16) -> Result<i32, StateError> {
        self.state.count(index)
    }

    pub fn assign_count(
        &mut self,
        index: u16,
        value: i32,
        scope: AssignmentScope,
    ) -> Result<(), StateError> {
        self.state
            .assign_count(index, value, scope)
    }

    #[inline(always)]
    pub fn dimension(&self, index: u16) -> Result<Scaled, StateError> {
        self.state.dimension(index)
    }

    pub fn assign_dimension(
        &mut self,
        index: u16,
        value: Scaled,
        scope: AssignmentScope,
    ) -> Result<(), StateError> {
        self.state
            .assign_dimension(index, value, scope)
    }

    #[inline(always)]
    pub fn int_param(&self, parameter: IntParam) -> i32 {
        self.state
            .integer_parameter(parameter)
            .expect("command parameters are admitted")
    }

    pub fn assign_int_param(
        &mut self,
        parameter: IntParam,
        value: i32,
        scope: AssignmentScope,
    ) -> Result<(), StateError> {
        self.state
            .assign_integer_parameter(parameter, value, scope)
    }

    #[inline(always)]
    pub fn token_register(&self, index: u16) -> Result<Option<TokenListId>, StateError> {
        self.state.token_register(index)
    }

    pub fn assign_token_register(
        &mut self,
        index: u16,
        value: Option<TokenListId>,
        scope: AssignmentScope,
    ) -> Result<(), StateError> {
        self.state
            .assign_token_register(index, value, scope)
    }

    #[inline(always)]
    pub fn token_parameter(
        &self,
        parameter: crate::env::banks::TokParam,
    ) -> Result<Option<TokenListId>, StateError> {
        self.state.token_parameter(parameter)
    }

    pub fn assign_token_parameter(
        &mut self,
        parameter: crate::env::banks::TokParam,
        value: Option<TokenListId>,
        scope: AssignmentScope,
    ) -> Result<(), StateError> {
        self.state
            .assign_token_parameter(parameter, value, scope)
    }

    #[inline(always)]
    pub fn glue_register(&self, index: u16) -> Result<Option<GlueId>, StateError> {
        self.state.glue_register(index)
    }

    pub fn assign_glue_register(
        &mut self,
        index: u16,
        value: Option<GlueId>,
        scope: AssignmentScope,
    ) -> Result<(), StateError> {
        self.state
            .assign_glue_register(index, value, scope)
    }

    pub fn assign_mu_glue_register(
        &mut self,
        index: u16,
        value: Option<GlueId>,
        scope: AssignmentScope,
    ) -> Result<(), StateError> {
        self.state
            .assign_mu_glue_register(index, value, scope)
    }

    pub fn assign_glue_parameter(
        &mut self,
        parameter: crate::env::banks::GlueParam,
        value: Option<GlueId>,
        scope: AssignmentScope,
    ) -> Result<(), StateError> {
        self.state
            .assign_glue_parameter(parameter, value, scope)
    }

    #[inline(always)]
    pub fn box_register(&self, index: u16) -> Option<DurableNodeMetadata> {
        self.durable_boxes.metadata(index)
    }

    pub fn assign_page_box(
        &mut self,
        index: u16,
        value: Option<PageListId>,
        scope: AssignmentScope,
    ) {
        let current_level = self.state.current_level();
        let group_save_position = self.state.save_stack_order_position();
        self.durable_boxes.assign(
            index,
            value,
            matches!(scope, AssignmentScope::Global),
            current_level,
            group_save_position,
        );
    }

    pub fn assign_page_box_global(&mut self, index: u16, value: PageListId) {
        self.assign_page_box(index, Some(value), AssignmentScope::Global);
    }

    pub fn install_page_output_box(&mut self, value: PageListId) {
        debug_assert!(self.durable_boxes.metadata(u16::from(u8::MAX)).is_none());
        self.durable_boxes.replace(u16::from(u8::MAX), Some(value));
    }

    pub fn replace_page_box(&mut self, index: u16, value: PageListId) {
        self.durable_boxes.replace(index, Some(value));
    }

    pub fn copy_box_to_page(&mut self, index: u16) -> Option<PageListId> {
        self.durable_boxes.copy_to_page(index)
    }

    pub fn take_box_to_page(&mut self, index: u16) -> Option<PageListId> {
        self.durable_boxes.take_to_page(index)
    }

    pub fn clear_box_preserving_level(&mut self, index: u16) {
        self.durable_boxes.replace(index, None);
    }

    #[inline(always)]
    pub fn code(&self, kind: CodeTableKind, scalar: char) -> Result<i64, StateError> {
        self.state.code(kind, scalar)
    }

    pub fn assign_code(
        &mut self,
        kind: CodeTableKind,
        scalar: char,
        value: i64,
        scope: AssignmentScope,
    ) -> Result<(), StateError> {
        self.state
            .assign_code(kind, scalar, value, scope)
    }

    #[must_use]
    pub fn lccode(&self, scalar: char) -> crate::code_tables::LcCode {
        u32::try_from(self.code(CodeTableKind::Lccode, scalar).unwrap_or(0)).unwrap_or(0)
    }

    #[must_use]
    pub fn uccode(&self, scalar: char) -> crate::code_tables::UcCode {
        u32::try_from(self.code(CodeTableKind::Uccode, scalar).unwrap_or(0)).unwrap_or(0)
    }

    #[must_use]
    pub fn sfcode(&self, scalar: char) -> crate::code_tables::SfCode {
        u16::try_from(self.code(CodeTableKind::Sfcode, scalar).unwrap_or(0)).unwrap_or(0)
    }

    #[must_use]
    pub fn mathcode(&self, scalar: char) -> crate::code_tables::MathCode {
        u32::try_from(self.code(CodeTableKind::Mathcode, scalar).unwrap_or(0)).unwrap_or(0)
    }

    #[must_use]
    pub fn delcode(&self, scalar: char) -> crate::code_tables::DelCode {
        i32::try_from(self.code(CodeTableKind::Delcode, scalar).unwrap_or(-1)).unwrap_or(-1)
    }

    #[must_use]
    pub fn dimen(&self, index: u16) -> Scaled {
        self.dimension(index)
            .unwrap_or_else(|_| Scaled::from_raw(0))
    }

    #[must_use]
    pub fn dimen_param(&self, parameter: crate::env::banks::DimenParam) -> Scaled {
        self.state
            .dimension_parameter(parameter)
            .unwrap_or_else(|_| Scaled::from_raw(0))
    }

    pub fn assign_dimen_param(
        &mut self,
        parameter: crate::env::banks::DimenParam,
        value: Scaled,
        scope: AssignmentScope,
    ) -> Result<(), StateError> {
        self.state
            .assign_dimension_parameter(parameter, value, scope)
    }

    pub fn assign_current_font(
        &mut self,
        value: crate::ids::FontId,
        scope: AssignmentScope,
    ) -> Result<(), StateError> {
        self.validate_font_root(value)?;
        self.state
            .assign_current_font(value, scope)
    }

    pub fn assign_math_family_font(
        &mut self,
        size: crate::math::MathFontSize,
        family: u8,
        value: crate::ids::FontId,
        scope: AssignmentScope,
    ) -> Result<(), StateError> {
        self.validate_font_root(value)?;
        let index = u8::try_from(size.index())
            .expect("math font size is bounded")
            .saturating_mul(16)
            .saturating_add(family);
        self.state
            .assign_math_family_font(index, value, scope)
    }

    #[must_use]
    pub fn current_font(&self) -> crate::ids::FontId {
        self.state.current_font()
    }

    #[must_use]
    pub fn math_family_font(
        &self,
        size: crate::math::MathFontSize,
        family: u8,
    ) -> crate::ids::FontId {
        let size = match size {
            crate::math::MathFontSize::Text => 0,
            crate::math::MathFontSize::Script => 1,
            crate::math::MathFontSize::ScriptScript => 2,
        };
        let index = size * 16 + family;
        self.state
            .math_family_font(index)
            .unwrap_or(crate::font::NULL_FONT)
    }

    #[must_use]
    pub fn group_lineages(&self) -> Vec<u64> {
        self.state
            .group_frames()
            .iter()
            .map(|frame| frame.lineage())
            .collect()
    }

    /// Borrows the exact open-group frames for command-layer coordination.
    ///
    /// The slice is valid only for this admitted command episode. Persistent
    /// command state copies the compact frames it needs and never retains a
    /// reference into the mutable state bank.
    #[must_use]
    pub fn group_frames(&self) -> &[crate::GroupFrame] {
        self.state.group_frames()
    }

    #[must_use]
    pub fn group_frames_from(&self, start: usize) -> Vec<(usize, &'static str, u32)> {
        self.state
            .group_frames()
            .iter()
            .copied()
            .enumerate()
            .skip(start)
            .map(|(index, frame)| (index + 1, frame.kind().group_text(), frame.entered_line()))
            .collect()
    }

    #[must_use]
    pub fn current_group_values(&self) -> (i32, i32) {
        let frames = self.state.group_frames();
        let level = i32::try_from(frames.len()).unwrap_or(i32::MAX);
        let kind = frames.last().map_or(0, |frame| frame.kind().etex_code());
        (level, kind)
    }

    #[must_use]
    pub fn execution_group_depth(&self) -> usize {
        self.state.group_frames().len()
    }

    /// Journal-relative ordering coordinate for a command-owned
    /// `\aftergroup` save. The coordinate names no value or owner and is
    /// meaningful only while this admitted generation remains live.
    #[must_use]
    pub fn save_stack_order_position(&self) -> u32 {
        self.state.save_stack_order_position()
    }

    /// Returns TeX's checked state/aftergroup save depth for §1334.
    #[must_use]
    pub fn checked_save_stack_words(
        &self,
        aftergroup_words: usize,
        latest_aftergroup_position: Option<u32>,
        save_group_source_lines: bool,
    ) -> usize {
        self.state.checked_save_stack_words(
            aftergroup_words,
            latest_aftergroup_position,
            save_group_source_lines,
        )
    }

    #[must_use]
    pub fn innermost_group_kind(&self) -> Option<crate::GroupKind> {
        self.state
            .group_frames()
            .last()
            .map(|frame| frame.kind())
    }

    pub fn begin_group(
        &mut self,
        kind: crate::GroupKind,
        entered_line: u32,
    ) -> Result<crate::GroupFrame, StateError> {
        self.generation_mut().definitions_mut().begin_group()
            .map_err(|_| StateError::GroupDepthExhausted)?;
        let frame = match self.state.begin_group(kind, entered_line) {
            Ok(frame) => frame,
            Err(error) => {
                self.generation_mut().definitions_mut().end_group();
                return Err(error);
            }
        };
        self.durable_boxes.begin_group(frame.level());
        Ok(frame)
    }

    pub fn end_group(
        &mut self,
        kind: crate::GroupKind,
    ) -> Result<crate::GroupRestorations, StateError> {
        let restored = self
            .state
            .end_group_with_boxes(kind, &mut self.durable_boxes)?;
        self.generation_mut().definitions_mut().end_group();
        Ok(restored)
    }

    /// Opens §245's diagnostic channel with the print controls captured after
    /// one ordered §283 restoration decision.
    ///
    /// Restoration diagnostics own no printer or World borrow. The
    /// executor consumes it synchronously and opens this short-lived channel
    /// only while publishing the matching detached entry.
    pub fn begin_group_restoration_diagnostic<'effects>(
        &self,
        effects: &'effects mut crate::diagnostic::DiagnosticEffects,
        trace: crate::GroupRestorationTraceState,
    ) -> crate::diagnostic::Diagnostic<'effects> {
        crate::diagnostic::Diagnostic::from_parts(
            effects,
            self.interaction_mode,
            self.error_context_widths.max_print_line(),
            trace.tracing_online(),
            trace.newline_char(),
            trace.escape_char(),
        )
    }

    fn box_list_root(&self, index: u16) -> Option<PageListId> {
        self.durable_boxes.value(index).cloned()
    }

    #[must_use]
    pub fn box_kind(&self, index: u16) -> Option<CommandBoxKind> {
        let root = self.box_list_root(index)?;
        let list = root.cursor();
        match (list.len(), list.get(0)) {
            (1, Some(crate::NodeView::HList(_))) => Some(CommandBoxKind::Horizontal),
            (1, Some(crate::NodeView::VList(_))) => Some(CommandBoxKind::Vertical),
            _ => None,
        }
    }

    /// Renders TeX82 §252's compact box-register assignment value.
    #[must_use]
    pub fn box_assignment_trace_text(&self, value: Option<&PageListId>) -> String {
        let Some(value) = value else {
            return "void".to_owned();
        };
        let list = value.cursor();
        let (kind, node) = match (list.len(), list.first()) {
            (1, Some(crate::node_view::NodeView::HList(node))) => ("hbox", node),
            (1, Some(crate::node_view::NodeView::VList(node))) => ("vbox", node),
            _ => return "void".to_owned(),
        };
        let abbreviated_children = if !node.children.is_empty() { " []" } else { "" };
        let glue_setting = box_glue_setting_text(&node);
        let shift = if node.shift.raw() != 0 {
            format!(", shifted {}", crate::scaled::print_scaled(node.shift))
        } else {
            String::new()
        };
        let subtype = match node.box_lr {
            crate::node::BoxLr::Normal => "",
            crate::node::BoxLr::Reversed => ", reversed",
            crate::node::BoxLr::DList => ", display",
        };
        format!(
            "\\{kind}({}+{})x{}{glue_setting}{shift}{subtype}{abbreviated_children}",
            crate::scaled::print_scaled(node.height),
            crate::scaled::print_scaled(node.depth),
            crate::scaled::print_scaled(node.width)
        )
    }

    /// Renders one command meaning through the admitted state without
    /// reopening the aggregate generation barrier.
    #[must_use]
    pub fn bounded_meaning_text(&self, token: crate::token::Token, breadth: usize) -> String {
        crate::token_show::bounded_meaning_text_with(self, token, breadth)
    }

    #[must_use]
    pub fn box_dimension(&self, index: u16, dimension: BoxDimension) -> Option<Scaled> {
        let root = self.box_list_root(index)?;
        let list = root.cursor();
        let node = match (list.len(), list.get(0)) {
            (1, Some(crate::NodeView::HList(node) | crate::NodeView::VList(node))) => node,
            _ => return None,
        };
        Some(match dimension {
            BoxDimension::Width => node.width,
            BoxDimension::Height => node.height,
            BoxDimension::Depth => node.depth,
        })
    }

    pub fn set_box_dimension(
        &mut self,
        index: u16,
        dimension: BoxDimension,
        value: Scaled,
    ) -> bool {
        self.durable_boxes
            .set_box_dimension(index, dimension, value)
    }

    #[must_use]
    pub fn box_margin_kern(&self, index: u16, side: crate::node::MarginKernSide) -> Option<Scaled> {
        let root = self.box_list_root(index)?;
        let list = root.cursor();
        let children_list = match (list.len(), list.get(0)) {
            (1, Some(crate::NodeView::HList(node))) => node.children,
            _ => return None,
        };
        let children = children_list.cursor();
        let skippable = |node: crate::NodeView<'_>| match node {
            // pdftex.web's `left_margin_kern_code` and
            // `right_margin_kern_code` walk past `cp_skipable` nodes and the
            // finalized skip on the queried side before testing the margin
            // kern. In particular, post-line-break boxes put `\leftskip`
            // before the left margin kern and `\rightskip` after the right
            // one.
            crate::NodeView::Glue { spec, kind, .. } => {
                spec == crate::glue::GlueSpec::ZERO
                    || matches!(
                        (side, kind),
                        (
                            crate::node::MarginKernSide::Left,
                            crate::node::GlueKind::LeftSkip
                        ) | (
                            crate::node::MarginKernSide::Right,
                            crate::node::GlueKind::RightSkip
                        )
                    )
            }
            crate::NodeView::Kern { amount, .. }
            | crate::NodeView::MathOn(amount)
            | crate::NodeView::MathOff(amount) => amount.raw() == 0,
            crate::NodeView::Penalty(_)
            | crate::NodeView::Mark { .. }
            | crate::NodeView::Ins { .. }
            | crate::NodeView::Whatsit(_)
            | crate::NodeView::Direction(_)
            | crate::NodeView::Adjust(_)
            | crate::NodeView::Nonscript => true,
            _ => false,
        };
        let candidate = match side {
            crate::node::MarginKernSide::Left => {
                children.iter().find(|node| !skippable(node.clone()))
            }
            crate::node::MarginKernSide::Right => {
                children.iter().rev().find(|node| !skippable(node.clone()))
            }
        };
        Some(match candidate {
            Some(crate::NodeView::MarginKern {
                amount,
                side: candidate_side,
                ..
            }) if candidate_side == side => amount,
            _ => Scaled::from_raw(0),
        })
    }

    /// Detaches the complete immutable font recipe prefix for one admitted
    /// episode. Callers retain no font ID or generation handle.
    pub fn font_artifact_recipes(&self) -> Vec<crate::FontArtifactRecipe> {
        (0..self.fonts.len())
            .map(|slot| {
                let id = self
                    .fonts
                    .id_at(u32::try_from(slot).expect("font store is bounded by u32"))
                    .expect("immutable font prefix is dense");
                self.fonts.artifact_recipe(id)
            })
            .collect()
    }

    #[must_use]
    pub fn font_parameter_count(&self, id: crate::ids::FontId) -> usize {
        self.state
            .font_parameter_count(id)
            .expect("live font has runtime parameter state") as usize
    }

    /// Interns one already-validated in-memory font for an admitted executor
    /// operation. Runtime resource loading should map capacity failure before
    /// entering the mutation episode.
    pub fn intern_font(&mut self, font: tex_fonts::LoadedFont) -> crate::ids::FontId {
        let mut font = Some(font);
        let view = font.as_ref().expect("font publication slot is occupied");
        let allocates = self.fonts.would_allocate(view);
        assert!(
            !allocates
                || (self.has_font_slot_capacity()
                    && view.font_info_words()
                        <= self
                            .engine_usage
                            .capacities()
                            .font_info_words
                            .saturating_sub(self.current_font_info_words())),
            "validated font exceeds the configured process capacity"
        );
        let default_hyphen_char = self.int_param(IntParam::DEFAULT_HYPHEN_CHAR);
        let default_skew_char = self.int_param(IntParam::DEFAULT_SKEW_CHAR);
        let prepared = allocates.then(|| {
            self.state
                .prepare_font_runtime(view.parameters(), default_hyphen_char, default_skew_char)
                .expect("validated font runtime state exceeds memory")
        });
        let id = self
            .fonts
            .intern_staged(&mut font)
            .expect("validated font exceeds the live font store capacity");
        if let Some(prepared) = prepared {
            self.state
                .install_font_runtime(id, prepared)
                .expect("fresh font runtime row follows the font store");
        }
        id
    }

    pub fn set_font_identifier_symbol(
        &mut self,
        font: crate::ids::FontId,
        identifier: impl Into<FontIdentifier>,
    ) {
        let symbol = match identifier.into() {
            FontIdentifier::Symbol(symbol) => self
                .interner()
                .qualify_local(symbol)
                .expect("font identifier belongs to the admitted session"),
            FontIdentifier::Qualified(symbol) => symbol,
        };
        let kind = self
            .interner()
            .kind_id(symbol)
            .expect("font identifier belongs to the admitted session");
        let name = self
            .interner()
            .resolve_id(symbol)
            .expect("font identifier belongs to the admitted session")
            .to_owned();
        let complete = crate::font::complete_font_hash_fragment(
            *self.fonts.hash_fragment(font),
            Some((kind, &name)),
        );
        self.fonts
            .set_identifier(font, symbol, complete);
    }

    pub fn try_intern_font_with_identifier(
        &mut self,
        font: &mut Option<tex_fonts::LoadedFont>,
        identifier: impl Into<FontIdentifier>,
    ) -> Result<crate::ids::FontId, crate::font::FontStoreCapacityError> {
        let view = font.as_ref().expect("font publication slot is occupied");
        let allocates = self.fonts.would_allocate(view);
        if allocates
            && (!self.has_font_slot_capacity()
                || view.font_info_words()
                    > self
                        .engine_usage
                        .capacities()
                        .font_info_words
                        .saturating_sub(self.current_font_info_words()))
        {
            return Err(crate::font::FontStoreCapacityError);
        }
        let default_hyphen_char = self.int_param(IntParam::DEFAULT_HYPHEN_CHAR);
        let default_skew_char = self.int_param(IntParam::DEFAULT_SKEW_CHAR);
        let prepared = allocates
            .then(|| {
                self.state.prepare_font_runtime(
                    view.parameters(),
                    default_hyphen_char,
                    default_skew_char,
                )
            })
            .transpose()
            .map_err(|_| crate::font::FontStoreCapacityError)?;
        let id = self.fonts.intern_staged(font)?;
        if let Some(prepared) = prepared {
            self.state
                .install_font_runtime(id, prepared)
                .map_err(|_| crate::font::FontStoreCapacityError)?;
        }
        self.set_font_identifier_symbol(id, identifier);
        Ok(id)
    }

    pub fn try_copy_font_with_identifier(
        &mut self,
        source: crate::ids::FontId,
        identifier: impl Into<FontIdentifier>,
    ) -> Result<crate::ids::FontId, crate::font::FontStoreCapacityError> {
        let parameters = (1..=self.font_parameter_count(source))
            .map(|number| self.font_dimen(source, number as u32))
            .collect();
        let font = self.fonts.get(source).copied(parameters);
        let id = self.try_intern_derived_font(font, source, true, false, false)?;
        self.set_font_identifier_symbol(id, identifier);
        Ok(id)
    }

    pub fn try_letterspace_font_with_identifier(
        &mut self,
        source: crate::ids::FontId,
        identifier: impl Into<FontIdentifier>,
        amount: i16,
        no_ligatures: bool,
    ) -> Result<crate::ids::FontId, crate::font::FontStoreCapacityError> {
        let current_quad = self.font_dimen(source, 6);
        let font = self
            .fonts
            .get(source)
            .letterspaced(current_quad, amount, no_ligatures)
            .expect("bounded live TeX font widths support letterspacing");
        let id = self.try_intern_derived_font(font, source, false, false, no_ligatures)?;
        self.set_font_identifier_symbol(id, identifier);
        Ok(id)
    }

    pub fn try_expanded_font(
        &mut self,
        source: crate::ids::FontId,
        ratio: i16,
    ) -> Result<crate::ids::FontId, crate::font::FontStoreCapacityError> {
        if ratio == 0 {
            return Ok(source);
        }
        let identity = self
            .fonts
            .get(source)
            .expanded_realized_identity(ratio);
        if let Some(existing) = self.fonts.by_realized_identity(identity) {
            return Ok(existing);
        }
        let generated = self.fonts.get(source).expanded(ratio);
        self.try_intern_derived_font(generated, source, true, true, false)
    }

    fn try_intern_derived_font(
        &mut self,
        font: tex_fonts::LoadedFont,
        source: crate::ids::FontId,
        preserve_character_settings: bool,
        preserve_pdf_settings: bool,
        disable_ligatures: bool,
    ) -> Result<crate::ids::FontId, crate::font::FontStoreCapacityError> {
        let mut font = Some(font);
        let view = font
            .as_ref()
            .expect("derived font publication slot is occupied");
        let allocates = self.fonts.would_allocate(view);
        if allocates
            && (!self.has_font_slot_capacity()
                || view.font_info_words()
                    > self
                        .engine_usage
                        .capacities()
                        .font_info_words
                        .saturating_sub(self.current_font_info_words()))
        {
            return Err(crate::font::FontStoreCapacityError);
        }
        let default_hyphen_char = self.int_param(IntParam::DEFAULT_HYPHEN_CHAR);
        let default_skew_char = self.int_param(IntParam::DEFAULT_SKEW_CHAR);
        let prepared = allocates
            .then(|| {
                self.state.prepare_derived_font_runtime(
                    crate::env::DerivedFontRuntimeRequest {
                        source,
                        parameters: view.parameters(),
                        preserve_character_settings,
                        preserve_pdf_settings,
                        disable_ligatures,
                        default_hyphen_char,
                        default_skew_char,
                    },
                )
            })
            .transpose()
            .map_err(|_| crate::font::FontStoreCapacityError)?;
        let id = self.fonts.intern_staged(&mut font)?;
        if let Some(prepared) = prepared {
            self.state
                .install_font_runtime(id, prepared)
                .map_err(|_| crate::font::FontStoreCapacityError)?;
        }
        Ok(id)
    }

    #[must_use]
    pub fn font_parameter(&self, id: crate::ids::FontId, number: u32) -> Scaled {
        self.font_dimen(id, number)
    }

    #[must_use]
    pub fn classic_math_parameter(&self, id: crate::ids::FontId, number: u16) -> Scaled {
        self.fonts
            .get(id)
            .classic_math_parameter_override(number)
            .unwrap_or_else(|| self.font_dimen(id, u32::from(number)))
    }

    #[must_use]
    pub fn classic_math_parameter_count(&self, id: crate::ids::FontId) -> usize {
        self.fonts
            .get(id)
            .classic_math_parameter_count_override()
            .unwrap_or_else(|| self.font_parameter_count(id))
    }

    #[must_use]
    pub fn font_extensible_recipe(
        &self,
        id: crate::ids::FontId,
        code: u8,
    ) -> Option<crate::font::ExtensibleRecipe> {
        (self.pdf_font_code(crate::PdfFontCode::Tag, id, code) & 4 != 0)
            .then(|| {
                self.fonts
                    .get(id)
                    .metrics()
                    .extensible_recipe(code)
            })
            .flatten()
    }

    #[must_use]
    pub fn font_lig_kern_command(
        &self,
        id: crate::ids::FontId,
        left: crate::font::LigKernChar,
        right: crate::font::LigKernChar,
    ) -> Option<crate::font::LigKernCommand> {
        if let crate::font::LigKernChar::Char(code) = left
            && self.pdf_font_code(crate::PdfFontCode::Tag, id, code) & 1 == 0
        {
            return None;
        }
        let command = self
            .fonts
            .get(id)
            .metrics()
            .lig_kern_command(left, right);
        if self.pdf_font_ligatures_disabled(id) {
            return command
                .filter(|command| matches!(command, crate::font::LigKernCommand::Kern(_)));
        }
        command
    }

    /// Resolves the first instruction of one ligature/kern program once.
    /// Character programs still honor pdfTeX's per-code ligature-enable bit;
    /// the boundary program is synthetic and has no such gate.
    #[must_use]
    pub fn font_lig_kern_start(
        &self,
        id: crate::ids::FontId,
        left: crate::font::LigKernChar,
    ) -> Option<u16> {
        if let crate::font::LigKernChar::Char(code) = left
            && self.pdf_font_code(crate::PdfFontCode::Tag, id, code) & 1 == 0
        {
            return None;
        }
        self.fonts
            .get(id)
            .metrics()
            .lig_kern_start(left)
    }

    /// Looks up a pair against a previously resolved ligature/kern start.
    /// This is the direct counterpart to [`Self::font_lig_kern_command`] for
    /// move-only TFM work cells, so pair matching does not repeat start
    /// resolution.
    #[must_use]
    pub fn font_lig_kern_command_from_start(
        &self,
        id: crate::ids::FontId,
        start: u16,
        right: crate::font::LigKernChar,
    ) -> Option<crate::font::LigKernCommand> {
        let command = self
            .fonts
            .get(id)
            .metrics()
            .lig_kern_command_from_start(start, right);
        if self.pdf_font_ligatures_disabled(id) {
            command.filter(|command| matches!(command, crate::font::LigKernCommand::Kern(_)))
        } else {
            command
        }
    }

    #[must_use]
    pub fn font_dimen(&self, id: crate::ids::FontId, number: u32) -> Scaled {
        self.state
            .font_dimen(id, number)
            .unwrap_or_else(|_| Scaled::from_raw(0))
    }

    #[must_use]
    pub fn font_dimen_readable(&self, id: crate::ids::FontId, number: u32) -> bool {
        number != 0 && (number as usize) <= self.font_parameter_count(id)
    }

    #[must_use]
    pub fn font_dimen_writable(&self, id: crate::ids::FontId, number: u32) -> bool {
        self.font_dimen_readable(id, number)
            || (number != 0
                && usize::try_from(id.raw())
                    .ok()
                    .and_then(|raw| raw.checked_add(1))
                    == Some(self.fonts.len())
                && usize::try_from(number).ok().is_some_and(|number| {
                    let current = self.font_parameter_count(id);
                    let growth = number.saturating_sub(current);
                    growth
                        <= self
                            .engine_usage
                            .capacities()
                            .font_info_words
                            .saturating_sub(self.current_font_info_words())
                }))
    }

    fn current_font_info_words(&self) -> usize {
        self.fonts
            .font_info_words(self.state.font_parameter_words())
    }

    fn has_font_slot_capacity(&self) -> bool {
        self.fonts.len().saturating_sub(1)
            < self.engine_usage.capacities().fonts
    }

    #[must_use]
    pub fn font_hyphen_char(&self, id: crate::ids::FontId) -> i32 {
        self.state
            .font_hyphen_char(id)
            .expect("live font has runtime hyphen state")
    }

    #[must_use]
    pub fn font_skew_char(&self, id: crate::ids::FontId) -> i32 {
        self.state
            .font_skew_char(id)
            .expect("live font has runtime skew state")
    }

    pub fn set_font_dimen(
        &mut self,
        id: crate::ids::FontId,
        number: u32,
        value: Scaled,
    ) -> Result<(), usize> {
        if !self.font_dimen_writable(id, number) {
            return Err(self
                .engine_usage
                .capacities()
                .font_info_words);
        }
        self.state
            .assign_font_dimen(id, number, value, AssignmentScope::Global)
            .map_err(|_| {
                self.engine_usage
                    .capacities()
                    .font_info_words
            })
    }

    pub fn set_font_hyphen_char(&mut self, id: crate::ids::FontId, value: i32) {
        self.state
            .assign_font_hyphen_char(id, value, AssignmentScope::Global)
            .expect("live font has runtime hyphen state");
    }

    pub fn set_font_skew_char(&mut self, id: crate::ids::FontId, value: i32) {
        self.state
            .assign_font_skew_char(id, value, AssignmentScope::Global)
            .expect("live font has runtime skew state");
    }

    #[must_use]
    pub fn pdf_font_code(
        &self,
        table: crate::PdfFontCode,
        font: crate::ids::FontId,
        code: u8,
    ) -> i32 {
        self.state
            .pdf_font_code(font, table, code)
            .unwrap_or_else(|_| self.default_pdf_font_code(table, font, code))
    }

    pub fn set_pdf_font_code(
        &mut self,
        table: crate::PdfFontCode,
        font: crate::ids::FontId,
        code: u8,
        value: i32,
    ) {
        let defaults =
            core::array::from_fn(|code| self.default_pdf_font_code(table, font, code as u8));
        self.state
            .prepare_pdf_font_code_table(font, table, defaults)
            .expect("live font admits its PDF code table");
        let value = match table {
            crate::PdfFontCode::Lp
            | crate::PdfFontCode::Rp
            | crate::PdfFontCode::Knbs
            | crate::PdfFontCode::Stbs
            | crate::PdfFontCode::Shbs
            | crate::PdfFontCode::Knbc
            | crate::PdfFontCode::Knac => value.clamp(-1000, 1000),
            crate::PdfFontCode::Ef => value.clamp(0, 1000),
            crate::PdfFontCode::Tag => {
                let current = self.pdf_font_code(table, font, code);
                if value >= 0 {
                    current
                } else {
                    current & !(-value).min(7)
                }
            }
        };
        self.state
            .assign_pdf_font_code(font, table, code, value, AssignmentScope::Global)
            .expect("prepared PDF font code cell is admitted");
    }

    pub fn disable_pdf_font_ligatures(&mut self, font: crate::ids::FontId) {
        self.state
            .assign_pdf_font_ligatures_disabled(font, true, AssignmentScope::Global)
            .expect("live font has runtime ligature state");
    }

    #[must_use]
    pub fn pdf_font_ligatures_disabled(&self, font: crate::ids::FontId) -> bool {
        self.state
            .pdf_font_ligatures_disabled(font)
            .expect("live font has runtime ligature state")
    }

    fn default_pdf_font_code(
        &self,
        table: crate::PdfFontCode,
        font: crate::ids::FontId,
        code: u8,
    ) -> i32 {
        match table {
            crate::PdfFontCode::Ef => 1000,
            crate::PdfFontCode::Tag => self
                .fonts
                .get(font)
                .character_metrics(char::from(code))
                .map_or(0, |metrics| match metrics.tag {
                    crate::font::CharTag::None => 0,
                    crate::font::CharTag::LigKern { .. } => 1,
                    crate::font::CharTag::NextLarger(_) => 2,
                    crate::font::CharTag::Extensible(_) => 4,
                }),
            _ => 0,
        }
    }

    #[must_use]
    pub fn current_font_parameter(&self, number: u32) -> Scaled {
        self.font_dimen(self.current_font(), number)
    }

    #[must_use]
    pub fn muskip(&self, index: u16) -> Option<GlueId> {
        self.state
            .mu_glue_register(index)
            .ok()
            .flatten()
    }

    #[must_use]
    pub fn glue_param(&self, parameter: crate::env::banks::GlueParam) -> Option<GlueId> {
        self.state
            .glue_parameter(parameter)
            .ok()
            .flatten()
    }

    pub fn define_preamble_tabskip(&mut self, value: crate::node::GlueValue, global: bool) {
        let id = match value.origin {
            crate::node::GlueSpecOrigin::SharedZero => None,
            crate::node::GlueSpecOrigin::Owned => Some(
                self.generation_mut().glue_mut().allocate(value.spec)
                    .expect("preamble tabskip fits durable glue storage"),
            ),
        };
        self.state
            .assign_glue_parameter(
                crate::env::banks::GlueParam::TAB_SKIP,
                id,
                if global {
                    crate::AssignmentScope::Global
                } else {
                    crate::AssignmentScope::Local
                },
            )
            .expect("tabskip parameter is admitted");
    }

    /// Validates and freezes TeX82 §288's job-level magnification.
    pub fn prepare_mag(&mut self) -> (i32, Option<PrepareMagDiagnostic>) {
        let attempted = self.int_param(IntParam::MAG);
        let (effective, diagnostic) = if let Some(retained) = self.prepared_mag
            && attempted != retained
        {
            (
                retained,
                Some(PrepareMagDiagnostic::IncompatibleMagnification {
                    attempted,
                    retained,
                }),
            )
        } else if !(1..=32_768).contains(&attempted) {
            (
                1_000,
                Some(PrepareMagDiagnostic::IllegalMagnification { attempted }),
            )
        } else {
            (attempted, None)
        };
        if effective != attempted {
            self.assign_int_param(IntParam::MAG, effective, AssignmentScope::Global)
                .expect("the magnification parameter is admitted");
        }
        self.prepared_mag = Some(effective);
        (effective, diagnostic)
    }

    #[must_use]
    pub fn internal_integer(&self, integer: crate::meaning::InternalInteger) -> Option<i32> {
        use crate::meaning::InternalInteger;
        Some(match integer {
            // TeX82 §§422--424 read `badness_code` from `last_badness`;
            // §§644/660 and §§668/674 update that same cell while
            // packing horizontal and vertical lists respectively.
            InternalInteger::Badness => self.int_param(IntParam::LAST_BADNESS),
            InternalInteger::InputLineNumber => return None,
            InternalInteger::ETeXVersion => 2,
            InternalInteger::PdfTeXVersion => 140,
            InternalInteger::PdfElapsedTime => self.world.pdf_elapsed_time(),
            InternalInteger::PdfRandomSeed => self.world.pdf_random_seed(),
            InternalInteger::PdfShellEscape => {
                match self.world.shell_escape_policy() {
                    crate::world::ShellEscapePolicy::Disabled => 0,
                    crate::world::ShellEscapePolicy::Enabled => 1,
                    crate::world::ShellEscapePolicy::Restricted => 2,
                }
            }
            InternalInteger::PdfLastObject => self.pdf.last_raw_object() as i32,
            InternalInteger::PdfLastAnnot => self.pdf.last_annotation() as i32,
            InternalInteger::PdfLastLink => self.pdf.last_link() as i32,
            InternalInteger::PdfLastXPos => self.pdf.last_position().0.raw(),
            InternalInteger::PdfLastYPos => self.pdf.last_position().1.raw(),
            InternalInteger::PdfLastXForm => self.pdf.last_form() as i32,
            InternalInteger::PdfLastXImage => self
                .pdf
                .last_external_image()
                .map_or(0, |record| record.id().raw() as i32),
            InternalInteger::PdfReturnValue => self.pdf.return_value(),
            InternalInteger::PdfLastXImagePages => self
                .pdf
                .last_external_image()
                .map_or(0, |record| record.metadata().page_count() as i32),
            InternalInteger::PdfLastXImageColorDepth => self
                .pdf
                .last_external_image()
                .map_or(0, |record| i32::from(record.metadata().color_depth())),
            InternalInteger::CurrentGroupLevel
            | InternalInteger::CurrentGroupType
            | InternalInteger::CurrentIfLevel
            | InternalInteger::CurrentIfType
            | InternalInteger::CurrentIfBranch => return None,
            InternalInteger::LastNodeType => self.page.last_node_type(),
        })
    }

    #[must_use]
    pub fn pdf_font_configuration(&self) -> crate::PdfFontConfiguration {
        crate::PdfFontConfiguration {
            adjust_spacing: self.int_param(IntParam::PDF_ADJUST_SPACING),
            protrude_chars: self.int_param(IntParam::PDF_PROTRUDE_CHARS),
            tracing_fonts: self.int_param(IntParam::PDF_TRACING_FONTS),
            adjust_interword_glue: self.int_param(IntParam::PDF_ADJUST_INTERWORD_GLUE),
            prepend_kern: self.int_param(IntParam::PDF_PREPEND_KERN),
            append_kern: self.int_param(IntParam::PDF_APPEND_KERN),
            generate_to_unicode: self.int_param(IntParam::PDF_GEN_TO_UNICODE),
            pk_resolution: self.int_param(IntParam::PDF_PK_RESOLUTION),
            omit_charset: self.int_param(IntParam::PDF_OMIT_CHARSET),
        }
    }

    pub fn set_last_badness(&mut self, value: i32) {
        self.assign_int_param(IntParam::LAST_BADNESS, value, AssignmentScope::Global)
            .expect("last-badness parameter is admitted");
    }

    #[must_use]
    pub fn untracked_int_param(&self, parameter: IntParam) -> i32 {
        self.int_param(parameter)
    }

    #[must_use]
    pub fn untracked_catcode(&self, ch: char) -> crate::token::Catcode {
        self.catcode(ch)
    }

    /// Re-records semantic dependencies carried by a retained host-capability
    /// hit in the rollback-owned World. The capability itself is executor
    /// state and survives checkpoint restore; this operation deliberately
    /// writes only the current World timeline.
    pub fn record_input_dependencies(
        &mut self,
        dependencies: &[InputDependency],
    ) -> Result<(), WorldError> {
        for dependency in dependencies {
            self.world.record_input_dependency(
                dependency.path().to_owned(),
                dependency.outcome(),
                dependency.access(),
            )?;
        }
        Ok(())
    }

    #[must_use]
    pub fn interaction_permits_terminal_input(&self) -> bool {
        matches!(
            self.interaction_mode,
            InteractionMode::Scroll | InteractionMode::ErrorStop
        )
    }

    #[must_use]
    pub fn interaction_mode_value(&self) -> i32 {
        match self.interaction_mode {
            InteractionMode::Batch => 0,
            InteractionMode::Nonstop => 1,
            InteractionMode::Scroll => 2,
            InteractionMode::ErrorStop => 3,
        }
    }

    pub fn clear_error_count(&mut self) {
        self.world
            .error_channel_mut()
            .clear_error_count();
    }

    pub fn take_long_help_seen(&mut self, mark: bool) -> bool {
        self.world
            .error_channel_mut()
            .take_long_help_seen(mark)
    }

    pub fn input_ln(&mut self, source: CommandLineSource<'_>) -> Option<String> {
        match source {
            CommandLineSource::Terminal { prompt } => {
                if !prompt.is_empty() {
                    self.printer().print(prompt);
                }
            }
            CommandLineSource::PausedFileLine { line } => {
                self.printer().print_ln().print(line).print("=>");
            }
            CommandLineSource::ReadTarget { target } => {
                let kind = self.control_sequence_kind(target);
                let name = self.resolve(target).to_owned();
                self.printer().print_ln().sprint_cs(kind, &name).print("=");
            }
            CommandLineSource::Stream(slot) => {
                return self
                    .world
                    .read_stream_line(slot)
                    .ok()
                    .flatten();
            }
        }
        let line = self
            .world
            .read_terminal_line()
            .ok()
            .flatten()?;
        self.world.echo_terminal_input(&line);
        Some(line)
    }

    pub fn record_warning_history(&mut self) {
        self.world
            .error_channel_mut()
            .record_warning_history();
    }

    pub fn print_file_open(&mut self, name: &str) {
        let mut printer = self.printer();
        let term_offset = printer.terminal_offset();
        if term_offset + name.chars().count() > printer.max_print_line() - 2 {
            printer.print_ln();
        } else if term_offset > 0 || printer.log_offset() > 0 {
            printer.print_char(' ');
        }
        printer.print_char('(').print(name);
        self.world.file_framing_mut().open();
    }

    pub fn print_file_close(&mut self) {
        self.printer().print_char(')');
        self.world.file_framing_mut().close();
    }

    pub fn make_string_pool_string(&mut self, value: &str) {
        self.engine_usage.make_string(value);
    }

    pub fn slow_make_string_pool_string(&mut self, value: &str) {
        self.engine_usage.slow_make_string(value);
    }

    pub fn register_source(
        &mut self,
        source: crate::input::SourceId,
        descriptor: crate::source_map::SourceDescriptor,
    ) -> Result<crate::source_map::SourcePos, crate::source_map::SourceMapError> {
        self.sources
            .register_without_line_starts(source, descriptor)
    }

    /// Registers one immutable source and returns the allocation-free origin
    /// capability for its complete byte range.  Source delivery retains this
    /// copy on the resident row so ordinary characters do not have to resolve
    /// the source-map index again for every origin.
    pub fn register_source_capability(
        &mut self,
        source: crate::input::SourceId,
        descriptor: crate::source_map::SourceDescriptor,
    ) -> Result<crate::source_map::RegisteredSource, crate::source_map::SourceMapError> {
        let byte_len = descriptor.byte_len();
        let start = self
            .sources
            .register_without_line_starts(source, descriptor)?;
        Ok(crate::source_map::RegisteredSource::new(start, byte_len))
    }

    #[must_use]
    pub fn source_token_origin(
        &self,
        source: crate::input::SourceId,
        start: u64,
        end: u64,
    ) -> crate::token::OriginId {
        self.sources
            .registered_source(source)
            .and_then(|registered| registered.direct_origin(start, end))
            .unwrap_or(crate::token::OriginId::UNKNOWN)
    }

    pub fn source_range_origin(
        &mut self,
        source: crate::input::SourceId,
        start: u64,
        end: u64,
    ) -> crate::token::OriginId {
        let Some(span) = self
            .sources
            .registered_source(source)
            .and_then(|registered| registered.span(start, end).ok())
        else {
            return crate::token::OriginId::UNKNOWN;
        };
        let Ok(coordinate) = self.generation_mut().provenance_mut().allocate(OriginRecord::SourceSpan(span))
        else {
            // Provenance is diagnostic-only: an exhausted sidecar must not
            // change TeX semantics or make an otherwise valid token fail.
            return crate::token::OriginId::UNKNOWN;
        };
        crate::token::OriginId::arena(coordinate.format_index())
            .unwrap_or(crate::token::OriginId::UNKNOWN)
    }

    #[must_use]
    pub fn paragraph_shape(&self) -> Vec<ParagraphShapeLine> {
        let Some(root) = self
            .token_parameter(crate::env::banks::TokParam::PAR_SHAPE_INTERNAL)
            .expect("paragraph-shape parameter is admitted")
        else {
            return Vec::new();
        };
        let words = self.token_list(root);
        assert_eq!(words.len() % 8, 0, "paragraph-shape payload is truncated");
        let mut words = words.iter();
        (0..words.len() / 8)
            .map(|_| {
                let mut bytes = [0_u8; 8];
                for byte in &mut bytes {
                    let word = words.next().expect("validated paragraph-shape length");
                    *byte = match word.semantic_token() {
                        crate::token::Token::Char {
                            ch,
                            cat: crate::token::Catcode::Invalid,
                        } if u8::try_from(ch as u32).is_ok() => ch as u8,
                        _ => panic!("paragraph-shape payload contains a non-byte token"),
                    };
                }
                ParagraphShapeLine {
                    indent: Scaled::from_raw(i32::from_le_bytes([
                        bytes[0], bytes[1], bytes[2], bytes[3],
                    ])),
                    width: Scaled::from_raw(i32::from_le_bytes([
                        bytes[4], bytes[5], bytes[6], bytes[7],
                    ])),
                }
            })
            .collect()
    }

    #[must_use]
    pub fn paragraph_shape_len(&self) -> usize {
        self.token_parameter(crate::env::banks::TokParam::PAR_SHAPE_INTERNAL)
            .expect("paragraph-shape parameter is admitted")
            .map_or(0, |root| {
                let len = self.token_list(root).len();
                assert_eq!(len % 8, 0, "paragraph-shape payload is truncated");
                len / 8
            })
    }

    /// Projects the logical TeX `\parshape` length from its internal scoped
    /// storage cell for detached assignment/restoration diagnostics.
    ///
    /// The internal token-parameter coordinate and byte encoding remain
    /// private to `tex-state`; callers receive only the user-visible logical
    /// value when the supplied cell is the paragraph-shape cell.
    #[must_use]
    pub fn restored_paragraph_shape_len(
        &self,
        parameter: crate::env::banks::TokParam,
        root: Option<TokenListId>,
    ) -> Option<usize> {
        if parameter != crate::env::banks::TokParam::PAR_SHAPE_INTERNAL {
            return None;
        }
        Some(root.map_or(0, |root| {
            let len = self.token_list(root).len();
            assert_eq!(len % 8, 0, "paragraph-shape payload is truncated");
            len / 8
        }))
    }

    #[must_use]
    pub fn paragraph_shape_dimension(&self, line: i32, width: bool) -> Scaled {
        if line <= 0 {
            return Scaled::from_raw(0);
        }
        let shape = self.paragraph_shape();
        if shape.is_empty() {
            return Scaled::from_raw(0);
        }
        let line = (line as usize).min(shape.len()) - 1;
        if width {
            shape[line].width
        } else {
            shape[line].indent
        }
    }

    pub fn assign_paragraph_shape(
        &mut self,
        lines: &[ParagraphShapeLine],
        scope: AssignmentScope,
    ) -> Result<(), DurableAllocationError> {
        let parameter = crate::env::banks::TokParam::PAR_SHAPE_INTERNAL;
        if lines.is_empty()
            && scope == AssignmentScope::Local
            && self
                .token_parameter(parameter)
                .expect("paragraph-shape parameter is admitted")
                .is_none()
        {
            return Ok(());
        }
        let root = if lines.is_empty() {
            None
        } else {
            let words = lines
                .iter()
                .flat_map(|line| {
                    line.indent
                        .raw()
                        .to_le_bytes()
                        .into_iter()
                        .chain(line.width.raw().to_le_bytes())
                        .map(|byte| {
                            TokenWord::pack(crate::token::Token::Char {
                                ch: char::from(byte),
                                cat: crate::token::Catcode::Invalid,
                            })
                        })
                })
                .collect::<Vec<_>>();
            Some(self.allocate_token_list(&words)?)
        };
        self.assign_token_parameter(parameter, root, scope)
            .expect("paragraph-shape parameter is admitted");
        Ok(())
    }

    #[must_use]
    pub fn penalty_array(&self, kind: PenaltyArrayKind) -> Vec<i32> {
        let Some(root) = self
            .token_parameter(kind.storage())
            .expect("penalty-array parameter is admitted")
        else {
            return Vec::new();
        };
        let words = self.token_list(root);
        assert_eq!(words.len() % 4, 0, "penalty-array payload is truncated");
        let mut words = words.iter();
        (0..words.len() / 4)
            .map(|_| {
                let mut bytes = [0_u8; 4];
                for byte in &mut bytes {
                    let word = words.next().expect("validated penalty-array length");
                    *byte = match word.semantic_token() {
                        crate::token::Token::Char {
                            ch,
                            cat: crate::token::Catcode::Invalid,
                        } if u8::try_from(ch as u32).is_ok() => ch as u8,
                        _ => panic!("penalty-array payload contains a non-byte token"),
                    };
                }
                i32::from_le_bytes(bytes)
            })
            .collect()
    }

    #[must_use]
    pub fn penalty_array_value(&self, kind: PenaltyArrayKind, index: i32) -> i32 {
        let values = self.penalty_array(kind);
        if index <= 0 || values.is_empty() {
            return if index == 0 { values.len() as i32 } else { 0 };
        }
        values[(index as usize).min(values.len()) - 1]
    }

    pub fn assign_penalty_array(
        &mut self,
        kind: PenaltyArrayKind,
        values: &[i32],
        scope: AssignmentScope,
    ) -> Result<(), DurableAllocationError> {
        let parameter = kind.storage();
        if values.is_empty()
            && scope == AssignmentScope::Local
            && self
                .token_parameter(parameter)
                .expect("penalty-array parameter is admitted")
                .is_none()
        {
            return Ok(());
        }
        let root = if values.is_empty() {
            None
        } else {
            let words = values
                .iter()
                .flat_map(|value| value.to_le_bytes())
                .map(|byte| {
                    TokenWord::pack(crate::token::Token::Char {
                        ch: char::from(byte),
                        cat: crate::token::Catcode::Invalid,
                    })
                })
                .collect::<Vec<_>>();
            Some(self.allocate_token_list(&words)?)
        };
        self.assign_token_parameter(parameter, root, scope)
            .expect("penalty-array parameter is admitted");
        Ok(())
    }

    pub fn append_selector_string_text(&self, raw: &str, text: &mut String) {
        let newline = u32::try_from(self.int_param(IntParam::NEWLINE_CHAR))
            .ok()
            .filter(|&value| value < 256)
            .and_then(char::from_u32);
        for ch in raw.chars() {
            if Some(ch) == newline {
                text.push('\n');
            } else {
                crate::token_show::append_tex_print_char(ch, text);
            }
        }
    }

    pub fn append_token_show_text(&self, token: crate::token::Token, text: &mut String) {
        crate::token_show::append_token_show_text(self, token, text);
    }

    pub fn append_token_string_text(&self, token: crate::token::Token, text: &mut String) {
        crate::token_show::append_token_string_text(self, token, text);
    }

    pub fn append_token_selector_text(&self, token: crate::token::Token, text: &mut String) {
        let newline = u32::try_from(self.int_param(IntParam::NEWLINE_CHAR))
            .ok()
            .filter(|&value| value < 256)
            .and_then(char::from_u32);
        crate::token_show::append_token_selector_text(self, token, newline, text);
    }

    #[must_use]
    pub const fn error_context_widths(&self) -> crate::print::ErrorContextWidths {
        self.error_context_widths
    }

    /// Appends one ordinary selector-routed print as an operation-local,
    /// rollback-safe effect. Publication remains outside admission so the
    /// World evaluates its then-current per-sink partial lines atomically.
    pub fn append_ordinary_print_effect(
        &self,
        effects: &mut crate::diagnostic::DiagnosticEffects,
        text: String,
    ) {
        effects.push_ordinary_rendered(
            self.interaction_mode,
            self.error_context_widths.max_print_line(),
            text,
        );
    }

    /// Publishes detached diagnostics that canonically precede a synchronous
    /// live World-facing print sequence.
    ///
    /// Recoverable error reporting still owns live interaction/history state
    /// in [`crate::World`]. A caller that has already rendered tracing or
    /// restoration output into an operation-local collector must cross this
    /// explicit bridge before opening [`crate::print::ErrorReport`] or a
    /// legacy synchronous diagnostic headline, or that live output would
    /// overtake the earlier program. No World handle or partial-line state
    /// escapes this admission.
    pub fn publish_diagnostic_effects_before_synchronous_print(
        &mut self,
        effects: &mut crate::diagnostic::DiagnosticEffects,
    ) {
        self.world
            .publish_diagnostic_effects_preserving(effects);
    }

    #[must_use]
    pub fn catcode(&self, ch: char) -> crate::token::Catcode {
        let raw = self
            .code(CodeTableKind::Catcode, ch)
            .unwrap_or(crate::token::Catcode::Other as i64);
        u8::try_from(raw)
            .ok()
            .and_then(crate::token::Catcode::from_raw)
            .unwrap_or(crate::token::Catcode::Other)
    }

    #[must_use]
    pub fn frozen_endv_token(&self) -> crate::token::Token {
        crate::token::Token::frozen_endv()
    }

    #[must_use]
    pub fn frozen_end_template_token(&self) -> crate::token::Token {
        crate::token::Token::frozen_end_template()
    }

    #[must_use]
    pub fn frozen_primitive_name(&self, token: crate::token::Token) -> Option<&str> {
        if token.is_frozen_end_template() || token.is_frozen_endv() {
            return Some("endtemplate");
        }
        if token.is_frozen_relax() {
            return Some("relax");
        }
        let crate::token::Token::Frozen(frozen) = token else {
            return None;
        };
        self.primitive_registry
            .names
            .get(usize::from(frozen.primitive_index()?))
            .map(String::as_str)
    }

    #[must_use]
    pub fn primitive_token(&self, name: &str) -> Option<crate::token::Token> {
        let index = self
            .primitive_registry
            .names
            .iter()
            .position(|candidate| candidate == name)?;
        Some(crate::token::Token::frozen_primitive(
            u16::try_from(index).ok()?,
        ))
    }

    #[must_use]
    pub fn symbol(&self, name: &str) -> Option<Symbol> {
        self.interner()
            .known(name)
            .map(SymbolId::symbol)
    }

    pub fn known_control_sequence(&mut self, name: &str) -> Option<Symbol> {
        let symbol = self.symbol(name)?;
        self.ensure_symbol_admitted(symbol);
        Some(symbol)
    }

    fn ensure_symbol_admitted(&mut self, symbol: Symbol) {
        // Interner admission and dense-state row admission are one command
        // boundary. The state bank is physically reserved from the same
        // session capacity, so this direct append/no-op path cannot need a
        // post-intern hot lookup or capacity probe.
        self.state
            .admit_symbol(symbol)
            .expect("session-known symbol fits the current meaning bank");
    }

    fn intern_symbol(&mut self, id: Result<SymbolId, crate::interner::InternerError>) -> Symbol {
        let id = id.expect("command control-sequence interning stays within session budget");
        self.ensure_symbol_admitted(id.symbol());
        id.symbol()
    }

    pub fn intern_control_sequence(&mut self, name: &str) -> Symbol {
        let (id, created) = self
            .interner_mut()
            .intern_with_status(name)
            .expect("command control-sequence interning stays within session budget");
        if created && name.chars().nth(1).is_some() {
            self.engine_usage.make_string(name);
        }
        self.ensure_symbol_admitted(id.symbol());
        id.symbol()
    }

    pub fn intern_control_sequence_id(
        &mut self,
        name: &str,
    ) -> Result<SymbolId, crate::interner::InternerError> {
        let (id, created) = self
            .interner_mut()
            .intern_with_status(name)?;
        if created && name.chars().nth(1).is_some() {
            self.engine_usage.make_string(name);
        }
        self.ensure_symbol_admitted(id.symbol());
        Ok(id)
    }

    pub fn intern_retained_pool_string(
        &mut self,
        value: &str,
    ) -> Result<SymbolId, crate::interner::InternerError> {
        // TeX82 §1252's active/null font identifiers are physical pool
        // strings, not §259 control-sequence hash entries. The interner holds
        // their typed identity only; that representation must not allocate a
        // second canonical pool string.
        let id = self.interner_mut().intern(value)?;
        self.state
            .admit_symbol(id.symbol())
            .expect("font identifier fits the current meaning bank");
        self.engine_usage.make_string(value);
        Ok(id)
    }

    pub fn intern_hash_control_sequence(&mut self, name: &str) -> Symbol {
        let (id, created) = self
            .interner_mut()
            .intern_hash_with_status(name)
            .expect("command control-sequence interning stays within session budget");
        if created && name.chars().nth(1).is_some() {
            self.engine_usage.make_string(name);
        }
        self.ensure_symbol_admitted(id.symbol());
        id.symbol()
    }

    pub fn intern_internal_control_sequence(&mut self, name: &str) -> Symbol {
        let id = self.interner_mut().intern_internal(name);
        self.intern_symbol(id)
    }

    pub fn intern_relaxed_control_sequence(&mut self, name: &str) -> Symbol {
        let symbol = self.intern_hash_control_sequence(name);
        if matches!(
            self.meaning(symbol),
            ResolvedMeaning::Static(Meaning::Undefined)
        ) {
            self.state
                .assign_meaning(
                    symbol,
                    MeaningWord::from_static(Meaning::Relax),
                    crate::AssignmentScope::Local,
                )
                .expect("undefined control sequence is admitted");
        }
        symbol
    }

    pub fn set_provisional_meaning(&mut self, symbol: Symbol, meaning: Meaning, global: bool) {
        if let Meaning::Font(font) = meaning {
            self.validate_font_root(font)
                .expect("provisional font meaning retains a live admitted font");
        }
        self.state
            .assign_meaning(
                symbol,
                MeaningWord::from_static(meaning),
                if global {
                    crate::AssignmentScope::Global
                } else {
                    crate::AssignmentScope::Local
                },
            )
            .expect("provisional meaning targets admitted state");
    }
}

fn box_glue_setting_text<List>(node: &crate::node::BoxNode<List>) -> String {
    if node.glue_sign == crate::node::Sign::Normal || node.glue_set.is_zero() {
        return String::new();
    }
    let sign = match node.glue_sign {
        crate::node::Sign::Normal => unreachable!("normal glue was handled above"),
        crate::node::Sign::Stretching => "",
        crate::node::Sign::Shrinking => " -",
    };
    let numerator = i64::from(node.glue_set.numerator()) * i64::from(Scaled::UNITY);
    let denominator = i64::from(node.glue_set.denominator());
    let raw = if numerator >= 0 {
        (numerator + denominator / 2) / denominator
    } else {
        -((-numerator + denominator / 2) / denominator)
    };
    let ratio =
        crate::scaled::print_scaled(Scaled::from_raw(i32::try_from(raw).unwrap_or(i32::MAX)));
    let order = match node.glue_order {
        crate::glue::Order::Normal => "",
        crate::glue::Order::Fil => "fil",
        crate::glue::Order::Fill => "fill",
        crate::glue::Order::Filll => "filll",
    };
    format!(", glue set{sign} {ratio}{order}")
}

fn page_list_semantic_id(
    universe: &crate::Universe,
    root: &PageListId,
) -> crate::state_hash::StateHashFragment {
    struct PageSemanticHasher<'a> {
        universe: &'a crate::Universe,
        hasher: crate::state_hash::StateHasher,
    }

    impl PageSemanticHasher<'_> {
        fn list(&mut self, root: &PageListId) {
            let list = root.cursor();
            self.hasher.usize(list.len());
            list.for_each(|node| self.node(node));
        }

        fn font(&mut self, font: crate::ids::FontId) {
            let recipe = self.universe.fonts.artifact_recipe(font);
            self.hasher.str(&format!("{recipe:?}"));
            self.universe
                .state
                .hash_font_runtime(font, self.universe.fonts.get(font), &mut self.hasher)
                .expect("live PDF form font has runtime state");
        }

        fn node(&mut self, node: crate::NodeView<'_>) {
            node.visit_semantic_node_lists(|child| {
                self.hasher.tag(0xf0);
                self.list(child);
            });
            let mut value = node.to_owned();
            value.visit_node_lists_mut(|child| *child = PageListId::empty());
            match &mut value {
                crate::node::Node::Char { font, .. } => {
                    self.font(*font);
                    *font = crate::font::NULL_FONT;
                }
                crate::node::Node::Lig { font, .. } => {
                    self.font(*font);
                    *font = crate::font::NULL_FONT;
                }
                crate::node::Node::MarginKern { font, .. } => {
                    self.font(*font);
                    *font = crate::font::NULL_FONT;
                }
                _ => {}
            }
            value.erase_diagnostic_sidecars();
            let generation = self.universe.generation();
            let value = value
                .resolve_token_payloads(|key| generation.token_lists().node_words(key))
                .expect("PDF form node token key belongs to the admitted generation");
            self.hasher.str(&format!("{value:?}"));
        }
    }

    let mut projection = PageSemanticHasher {
        universe,
        hasher: crate::state_hash::StateHasher::new_exact(0x7064_665f_666f_726d),
    };
    projection.list(root);
    projection.hasher.finish_fragment()
}
