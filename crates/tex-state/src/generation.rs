//! Coarse owners for one revision generation.

use std::cell::{Ref, RefCell, RefMut};
use std::rc::Rc;

use crate::definition_arena::{DefinitionArena, DefinitionArenaCursor, DefinitionCheckpointLease};
use crate::durable_arena::{GlueArena, ProvenanceArena, TokenListArena};
use crate::memory_accounting::MemoryAccounting;

#[cfg(test)]
#[path = "generation/tests.rs"]
mod tests;

/// Coarse owner of the publishers and inline arenas in one revision generation.
///
/// Macro definitions remain in structurally owned regions behind compact keys.
/// Durable token lists leave their publisher through shared owners. Glue and
/// provenance remain compact direct values owned by this bundle.
pub(crate) struct Generation {
    accounting: MemoryAccounting,
    definitions: DefinitionArena,
    token_lists: TokenListArena,
    glue: GlueArena,
    provenance: ProvenanceArena,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct GenerationCursor {
    definitions: DefinitionArenaCursor,
    token_lists: u32,
    glue: usize,
    provenance: usize,
}

/// Cloneable lifetime authority for one complete immutable generation.
#[derive(Clone)]
pub struct GenerationOwner {
    generation: Rc<RefCell<Generation>>,
}

/// Coarse generation owner plus the local definition regions reachable from
/// one state checkpoint.
#[doc(hidden)]
#[derive(Clone)]
pub struct CheckpointGenerationOwner {
    generation: GenerationOwner,
    _definitions: DefinitionCheckpointLease,
}

impl CheckpointGenerationOwner {
    #[must_use]
    pub(crate) const fn generation(&self) -> &GenerationOwner {
        &self.generation
    }

    pub(crate) fn into_generation(self) -> GenerationOwner {
        self.generation
    }

    #[must_use]
    pub(crate) fn checkpoint_owner_id(&self) -> CheckpointOwnerId {
        self.generation.checkpoint_owner_id()
    }
}

/// Process-local identity of one coarse retained-generation owner.
///
/// This value exists solely for checkpoint retention accounting. It is never
/// semantic identity, never serialized, and never used to admit a runtime
/// handle.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct CheckpointOwnerId(usize);

impl core::fmt::Debug for GenerationOwner {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str("GenerationOwner(..)")
    }
}

impl GenerationOwner {
    pub(crate) fn new(generation: Generation) -> Self {
        Self {
            generation: Rc::new(RefCell::new(generation)),
        }
    }

    #[must_use]
    pub fn same_generation(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.generation, &other.generation)
    }

    /// Returns the opaque process-local accounting identity of this owner.
    #[must_use]
    pub fn checkpoint_owner_id(&self) -> CheckpointOwnerId {
        CheckpointOwnerId(Rc::as_ptr(&self.generation) as usize)
    }

    pub(crate) fn generation(&self) -> Ref<'_, Generation> {
        self.generation.borrow()
    }

    pub(crate) fn generation_mut(&self) -> RefMut<'_, Generation> {
        self.generation.borrow_mut()
    }

    pub(crate) fn checkpoint_owner(&self) -> CheckpointGenerationOwner {
        let definitions = self.generation().definitions().checkpoint_lease();
        CheckpointGenerationOwner {
            generation: self.clone(),
            _definitions: definitions,
        }
    }

    /// Returns whether this is the only coarse owner of the generation.
    ///
    /// This is a cold lifecycle check, never a per-value access path.
    #[must_use]
    pub(crate) fn is_unique(&self) -> bool {
        Rc::strong_count(&self.generation) == 1
    }

    #[must_use]
    pub(crate) fn is_owned_only_by(&self, other: &Self) -> bool {
        self.same_generation(other) && Rc::strong_count(&self.generation) == 2
    }

    pub(crate) fn retire(self) -> Result<GenerationRetirement, Self> {
        match Rc::try_unwrap(self.generation) {
            Ok(generation) => Ok(generation.into_inner().retire()),
            Err(generation) => Err(Self { generation }),
        }
    }
}

impl CheckpointOwnerId {
    pub(crate) fn from_owner<T>(owner: &T) -> Self {
        Self(std::ptr::from_ref(owner).cast::<()>() as usize)
    }
}

/// Published coordinates and inline rows observed at coarse retirement.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct GenerationRetirement {
    pub(crate) definitions: usize,
    pub(crate) token_lists: usize,
    pub(crate) glue_values: usize,
    pub(crate) provenance_records: usize,
}

impl Generation {
    pub(crate) fn new() -> Self {
        let accounting = MemoryAccounting::default();
        Self {
            definitions: DefinitionArena::new(accounting.clone()),
            token_lists: TokenListArena::new(accounting.clone()),
            glue: GlueArena::new(),
            provenance: ProvenanceArena::new(),
            accounting,
        }
    }

    pub(crate) fn cursor(&self) -> GenerationCursor {
        GenerationCursor {
            definitions: self.definitions.cursor(),
            token_lists: self.token_lists.cursor(),
            glue: self.glue.len(),
            provenance: self.provenance.len(),
        }
    }

    pub(crate) fn validates_cursor(&self, cursor: GenerationCursor) -> bool {
        self.definitions.validates_cursor(cursor.definitions)
            && cursor.token_lists <= self.token_lists.cursor()
            && cursor.glue <= self.glue.len()
            && cursor.provenance <= self.provenance.len()
    }

    pub(crate) fn close_open_definition_groups(&mut self) {
        self.definitions.close_open_groups();
    }

    /// Enables canonical immutable-value roots before this generation
    /// publishes semantic payload. A late request fails closed instead of
    /// walking already-published values or hashing their coordinates.
    pub(crate) fn enable_semantic_identity(&mut self) -> bool {
        let token_lists = self.token_lists.enable_semantic_identity();
        let glue = self.glue.enable_semantic_identity();
        token_lists && glue
    }

    #[must_use]
    pub(crate) fn memory_accounting(&self) -> MemoryAccounting {
        self.accounting.clone()
    }

    #[must_use]
    pub(crate) const fn definitions(&self) -> &DefinitionArena {
        &self.definitions
    }

    pub(crate) const fn definitions_mut(&mut self) -> &mut DefinitionArena {
        &mut self.definitions
    }

    #[must_use]
    pub(crate) const fn token_lists(&self) -> &TokenListArena {
        &self.token_lists
    }

    pub(crate) const fn token_lists_mut(&mut self) -> &mut TokenListArena {
        &mut self.token_lists
    }

    #[must_use]
    pub(crate) const fn glue(&self) -> &GlueArena {
        &self.glue
    }

    pub(crate) const fn glue_mut(&mut self) -> &mut GlueArena {
        &mut self.glue
    }

    #[must_use]
    pub(crate) const fn provenance(&self) -> &ProvenanceArena {
        &self.provenance
    }

    pub(crate) const fn provenance_mut(&mut self) -> &mut ProvenanceArena {
        &mut self.provenance
    }

    /// Retires every immutable arena in this generation together.
    #[must_use]
    pub(crate) fn retire(self) -> GenerationRetirement {
        GenerationRetirement {
            definitions: self.definitions.len(),
            token_lists: self.token_lists.len(),
            glue_values: self.glue.len(),
            provenance_records: self.provenance.len(),
        }
    }
}

/// Admits one fresh generation for the duration of `use_generation`.
pub(crate) fn with_generation<R>(use_generation: impl FnOnce(Generation) -> R) -> R {
    use_generation(Generation::new())
}
