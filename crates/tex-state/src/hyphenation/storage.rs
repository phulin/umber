use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use serde::{Deserialize, Serialize};

use super::{
    HyphenationTable, LanguageHyphenation, TrieNode, default_exception_capacity,
    default_trie_capacity,
};

/// The pattern builder moves into exactly one coarse immutable owner when
/// TeX82 §919/§1335 initializes the trie. Checkpoints clone only that owner's
/// small handle; no trie node or edge is copied after initialization.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum PatternOwner {
    Building(BTreeMap<u8, Vec<TrieNode>>),
    Initialized(Arc<BTreeMap<u8, Vec<TrieNode>>>),
}

impl PatternOwner {
    pub(super) fn languages(&self) -> &BTreeMap<u8, Vec<TrieNode>> {
        match self {
            Self::Building(languages) => languages,
            Self::Initialized(languages) => languages,
        }
    }

    pub(super) fn building_languages(&mut self) -> &mut BTreeMap<u8, Vec<TrieNode>> {
        match self {
            Self::Building(languages) => languages,
            Self::Initialized(_) => panic!("hyphenation patterns are already initialized"),
        }
    }

    pub(super) const fn is_building(&self) -> bool {
        matches!(self, Self::Building(_))
    }

    pub(super) fn initialize(&mut self) {
        if matches!(self, Self::Initialized(_)) {
            return;
        }
        let Self::Building(languages) = std::mem::replace(self, Self::Building(BTreeMap::new()))
        else {
            unreachable!("initialized patterns returned above");
        };
        *self = Self::Initialized(Arc::new(languages));
    }

    pub(super) fn reopen_empty(&mut self) -> bool {
        match self {
            Self::Building(languages) => languages.is_empty(),
            Self::Initialized(languages) if languages.is_empty() => {
                *self = Self::Building(BTreeMap::new());
                true
            }
            Self::Initialized(_) => false,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct HyphenationRuntime {
    pub(super) exceptions: BTreeMap<u8, BTreeMap<String, Vec<usize>>>,
    pub(super) hyphen_codes: BTreeMap<u8, BTreeMap<char, char>>,
    /// TeX82 §1334's `hyph_count` and §934's configured `hyph_size`.
    pub(super) exception_occupied: usize,
    pub(super) exception_capacity: usize,
    /// An explicit host choice or a loaded format takes precedence over the
    /// default selected by executable startup.
    pub(super) exception_capacity_fixed: bool,
}

/// Copy-on-write checkpoint snapshot for hyphenation patterns and runtime tables.
#[derive(Clone)]
pub(crate) struct HyphenationCheckpoint {
    patterns: PatternOwner,
    pattern_retained_bytes: usize,
    runtime: Arc<HyphenationRuntime>,
    trie_capacity: usize,
    reachable_state_identity: Option<crate::state_hash::SemanticMapIdentity>,
}

impl Default for HyphenationRuntime {
    fn default() -> Self {
        Self {
            exceptions: BTreeMap::new(),
            hyphen_codes: BTreeMap::new(),
            exception_occupied: 0,
            exception_capacity: default_exception_capacity(),
            exception_capacity_fixed: false,
        }
    }
}

#[derive(Deserialize, Serialize)]
struct HyphenationFormatRows {
    languages: BTreeMap<u8, LanguageHyphenation>,
    hyphen_codes: BTreeMap<u8, BTreeMap<char, char>>,
    exception_occupied: usize,
    #[serde(default = "default_exception_capacity")]
    exception_capacity: usize,
}

impl Clone for HyphenationTable {
    fn clone(&self) -> Self {
        Self {
            patterns: self.patterns.clone(),
            pattern_retained_bytes: self.pattern_retained_bytes,
            runtime: Arc::clone(&self.runtime),
            dependency_fingerprints: OnceLock::new(),
            trie_capacity: self.trie_capacity,
            reachable_state_identity: self.reachable_state_identity,
        }
    }
}

impl Default for HyphenationTable {
    fn default() -> Self {
        Self::new()
    }
}

impl HyphenationTable {
    pub(crate) fn checkpoint(&self) -> HyphenationCheckpoint {
        HyphenationCheckpoint {
            patterns: self.patterns.clone(),
            pattern_retained_bytes: self.pattern_retained_bytes,
            runtime: Arc::clone(&self.runtime),
            trie_capacity: self.trie_capacity,
            reachable_state_identity: self.reachable_state_identity,
        }
    }

    pub(crate) fn restore_checkpoint(&mut self, checkpoint: &HyphenationCheckpoint) {
        self.patterns = checkpoint.patterns.clone();
        self.pattern_retained_bytes = checkpoint.pattern_retained_bytes;
        self.runtime = Arc::clone(&checkpoint.runtime);
        self.dependency_fingerprints = OnceLock::new();
        self.trie_capacity = checkpoint.trie_capacity;
        self.reachable_state_identity = checkpoint.reachable_state_identity;
    }

    pub(crate) fn fork_checkpoint(&self, checkpoint: &HyphenationCheckpoint) -> Self {
        Self {
            patterns: checkpoint.patterns.clone(),
            pattern_retained_bytes: checkpoint.pattern_retained_bytes,
            runtime: Arc::clone(&checkpoint.runtime),
            dependency_fingerprints: OnceLock::new(),
            trie_capacity: checkpoint.trie_capacity,
            reachable_state_identity: checkpoint.reachable_state_identity,
        }
    }
}

impl Serialize for HyphenationTable {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let mut languages = self
            .patterns
            .languages()
            .iter()
            .map(|(&language, nodes)| {
                (
                    language,
                    LanguageHyphenation {
                        nodes: nodes.clone(),
                        exceptions: BTreeMap::new(),
                    },
                )
            })
            .collect::<BTreeMap<_, _>>();
        for (&language, exceptions) in &self.runtime.exceptions {
            languages.entry(language).or_default().exceptions = exceptions.clone();
        }
        HyphenationFormatRows {
            languages,
            hyphen_codes: self.runtime.hyphen_codes.clone(),
            exception_occupied: self.runtime.exception_occupied,
            exception_capacity: self.runtime.exception_capacity,
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for HyphenationTable {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let rows = HyphenationFormatRows::deserialize(deserializer)?;
        let mut patterns = BTreeMap::new();
        let mut exceptions = BTreeMap::new();
        for (language, table) in rows.languages {
            patterns.insert(language, table.nodes);
            if !table.exceptions.is_empty() {
                exceptions.insert(language, table.exceptions);
            }
        }
        let pattern_retained_bytes = patterns
            .values()
            .map(|nodes| {
                std::mem::size_of::<(u8, Vec<TrieNode>)>()
                    .saturating_add(nodes.len().saturating_mul(std::mem::size_of::<TrieNode>()))
                    .saturating_add(
                        nodes
                            .iter()
                            .map(|node| {
                                node.edges
                                    .len()
                                    .saturating_mul(std::mem::size_of::<(char, usize)>())
                                    .saturating_add(node.values.len())
                            })
                            .sum::<usize>(),
                    )
            })
            .sum();
        Ok(Self {
            patterns: PatternOwner::Initialized(Arc::new(patterns)),
            pattern_retained_bytes,
            runtime: Arc::new(HyphenationRuntime {
                exceptions,
                hyphen_codes: rows.hyphen_codes,
                exception_occupied: rows.exception_occupied,
                exception_capacity: rows.exception_capacity,
                exception_capacity_fixed: true,
            }),
            dependency_fingerprints: OnceLock::new(),
            trie_capacity: default_trie_capacity(),
            reachable_state_identity: None,
        })
    }
}
