//! Ref-counted box register and PDF form storage with TeX group save/restore
//! and O(1) checkpoint snapshots.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::banks::{BankError, LEVEL_ONE};
use crate::page::set_box_list_dimension;
use crate::page_node_arena::PageListId;

static NEXT_BOX_STATE_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct DurableNodeMetadata {
    len: usize,
    semantic_identity: Option<u64>,
}

impl DurableNodeMetadata {
    pub(crate) fn from_page_root(root: &PageListId) -> Self {
        Self {
            len: root.len(),
            semantic_identity: root.semantic_identity(),
        }
    }

    pub const fn len(self) -> usize {
        self.len
    }

    pub const fn is_empty(self) -> bool {
        self.len == 0
    }

    pub const fn semantic_identity(self) -> Option<u64> {
        self.semantic_identity
    }
}

#[derive(Clone)]
struct DurableBoxCell {
    value: Option<PageListId>,
    level: u32,
}

impl Default for DurableBoxCell {
    fn default() -> Self {
        Self {
            value: None,
            level: LEVEL_ONE,
        }
    }
}

#[derive(Clone)]
struct DurableMutation {
    index: u16,
    alternate: Option<PageListId>,
    alternate_level: u32,
    group_save_position: u32,
}

#[derive(Clone)]
struct DurableGroup {
    level: u32,
    entries: Vec<DurableMutation>,
}

/// Ref-counted checkpoint snapshot of [`DurableBoxState`].
#[derive(Clone)]
#[doc(hidden)]
pub struct DurableBoxCheckpoint {
    state_id: u64,
    snapshot: Arc<DurableBoxState>,
}

impl core::fmt::Debug for DurableBoxCheckpoint {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str("DurableBoxCheckpoint(..)")
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct DurableBoxOperation {
    depth: usize,
    position: usize,
}

pub(crate) struct DurableGroupRestoration {
    pub(crate) index: u16,
    pub(crate) saved: Option<DurableNodeMetadata>,
    pub(crate) live: Option<DurableNodeMetadata>,
    pub(crate) outcome: super::GroupRestorationOutcome,
}

/// TeX's active box saves during one synchronous unsave.
pub(crate) struct BoxUnsave<'a> {
    state: &'a mut DurableBoxState,
    group: DurableGroup,
    dense: Option<usize>,
    sparse: Option<usize>,
}

impl BoxUnsave<'_> {
    pub(crate) fn len(&self) -> usize {
        self.group.entries.len()
    }

    fn key(&self, index: usize) -> u64 {
        (u64::from(self.group.entries[index].group_save_position) << 32)
            | u64::from(u32::try_from(index).expect("box saves fit u32"))
    }

    pub(crate) fn next_key(&self, sparse: bool) -> Option<u64> {
        (if sparse { self.sparse } else { self.dense }).map(|index| self.key(index))
    }

    pub(crate) fn sparse_boundary(&self) -> Option<u64> {
        self.group
            .entries
            .iter()
            .position(|entry| entry.index > 255)
            .map(|index| self.key(index))
    }

    pub(crate) fn restore(&mut self, sparse: bool) -> Result<DurableGroupRestoration, BankError> {
        let index =
            if sparse { self.sparse } else { self.dense }.expect("selected box save exists");
        let mutation = &mut self.group.entries[index];
        let saved = mutation
            .alternate
            .as_ref()
            .map(DurableNodeMetadata::from_page_root);
        let outcome = if self.state.cell(mutation.index).level == LEVEL_ONE {
            mutation.alternate.take();
            super::GroupRestorationOutcome::Retained
        } else {
            self.state.install_raw(
                mutation.index,
                mutation.alternate.take(),
                mutation.alternate_level,
            );
            super::GroupRestorationOutcome::Restored
        };
        let restored = DurableGroupRestoration {
            index: mutation.index,
            saved,
            live: self.state.metadata(mutation.index),
            outcome,
        };
        let next = self.group.entries[..index]
            .iter()
            .rposition(|entry| (entry.index > 255) == sparse);
        if sparse {
            self.sparse = next;
        } else {
            self.dense = next;
        }
        Ok(restored)
    }

    pub(crate) fn finish(self) {
        debug_assert!(self.dense.is_none() && self.sparse.is_none());
    }
}

/// Ref-counted box register store with TeX group save/restore and CoW clone.
#[derive(Clone)]
pub(crate) struct DurableBoxState {
    state_id: u64,
    dense: Arc<[DurableBoxCell; 256]>,
    overflow: HashMap<u16, DurableBoxCell>,
    groups: Vec<DurableGroup>,
    semantic_identity: Option<crate::state_hash::SemanticMapIdentity>,
    operation_entries: Vec<DurableMutation>,
    operation_depth: usize,
}

impl Default for DurableBoxState {
    fn default() -> Self {
        Self::new()
    }
}

impl DurableBoxState {
    pub(crate) fn new() -> Self {
        Self {
            state_id: NEXT_BOX_STATE_ID.fetch_add(1, Ordering::Relaxed),
            dense: Arc::new(core::array::from_fn(|_| DurableBoxCell::default())),
            overflow: HashMap::new(),
            groups: Vec::new(),
            semantic_identity: None,
            operation_entries: Vec::new(),
            operation_depth: 0,
        }
    }

    pub(crate) fn checkpoint_eligible(&self) -> bool {
        self.groups.is_empty() && self.operation_depth == 0
    }

    pub(crate) fn capture_checkpoint(&self) -> DurableBoxCheckpoint {
        debug_assert!(self.checkpoint_eligible());
        DurableBoxCheckpoint {
            state_id: self.state_id,
            snapshot: Arc::new(self.clone()),
        }
    }

    pub(crate) fn validates_checkpoint(&self, checkpoint: &DurableBoxCheckpoint) -> bool {
        checkpoint.state_id == self.state_id
    }

    pub(crate) fn restore(&mut self, checkpoint: &DurableBoxCheckpoint) {
        assert_eq!(checkpoint.state_id, self.state_id, "foreign box checkpoint");
        *self = (*checkpoint.snapshot).clone();
    }

    pub(crate) fn fork_checkpoint(&self, checkpoint: &DurableBoxCheckpoint) -> Self {
        assert_eq!(checkpoint.state_id, self.state_id, "foreign box checkpoint");
        (*checkpoint.snapshot).clone()
    }

    fn cell(&self, index: u16) -> &DurableBoxCell {
        if let Some(cell) = self.dense.get(usize::from(index)) {
            cell
        } else {
            static EMPTY: DurableBoxCell = DurableBoxCell {
                value: None,
                level: LEVEL_ONE,
            };
            self.overflow.get(&index).unwrap_or(&EMPTY)
        }
    }

    fn cell_mut(&mut self, index: u16) -> &mut DurableBoxCell {
        if usize::from(index) < self.dense.len() {
            &mut Arc::make_mut(&mut self.dense)[usize::from(index)]
        } else {
            self.overflow.entry(index).or_default()
        }
    }

    pub(crate) fn metadata(&self, index: u16) -> Option<DurableNodeMetadata> {
        self.cell(index)
            .value
            .as_ref()
            .map(DurableNodeMetadata::from_page_root)
    }

    pub(crate) fn value(&self, index: u16) -> Option<&PageListId> {
        self.cell(index).value.as_ref()
    }

    pub(crate) fn visit_current(&self, mut visit: impl FnMut(u16, &PageListId)) {
        for (index, cell) in self.dense.iter().enumerate() {
            if let Some(value) = &cell.value {
                visit(index as u16, value);
            }
        }
        let mut overflow: Vec<_> = self
            .overflow
            .iter()
            .filter_map(|(&index, cell)| cell.value.as_ref().map(|v| (index, v)))
            .collect();
        overflow.sort_by_key(|(index, _)| *index);
        for (index, value) in overflow {
            visit(index, value);
        }
    }

    pub(crate) fn enable_semantic_identity(&mut self) -> bool {
        if self.semantic_identity.is_some() {
            return true;
        }
        let mut identity = crate::state_hash::SemanticMapIdentity::empty(0x6475_7261_626c_6562);
        for (index, cell) in self.dense.iter().enumerate() {
            if let Some(value) = &cell.value {
                let Some(hash) = value.semantic_identity() else {
                    return false;
                };
                identity.replace(index as u64, None, Some(hash));
            }
        }
        for (&index, cell) in &self.overflow {
            if let Some(value) = &cell.value {
                let Some(hash) = value.semantic_identity() else {
                    return false;
                };
                identity.replace(u64::from(index), None, Some(hash));
            }
        }
        self.semantic_identity = Some(identity);
        true
    }

    pub(crate) fn semantic_identity_root(&self) -> Option<u64> {
        self.semantic_identity
            .map(crate::state_hash::SemanticMapIdentity::root)
    }

    fn update_semantic_identity(
        &mut self,
        index: u16,
        old: Option<&PageListId>,
        new: Option<&PageListId>,
    ) {
        let Some(identity) = self.semantic_identity.as_mut() else {
            return;
        };
        let old_hash = match old {
            Some(old) => match old.semantic_identity() {
                Some(hash) => Some(hash),
                None => {
                    self.semantic_identity = None;
                    return;
                }
            },
            None => None,
        };
        let new_hash = match new {
            Some(new) => match new.semantic_identity() {
                Some(hash) => Some(hash),
                None => {
                    self.semantic_identity = None;
                    return;
                }
            },
            None => None,
        };
        identity.replace(u64::from(index), old_hash, new_hash);
    }

    fn install_raw(&mut self, index: u16, new_value: Option<PageListId>, new_level: u32) {
        let new_value = if self.semantic_identity.is_some() {
            new_value.map(|list| list.with_semantic_identity())
        } else {
            new_value
        };
        let old_value = self.cell(index).value.clone();
        self.update_semantic_identity(index, old_value.as_ref(), new_value.as_ref());
        let cell = self.cell_mut(index);
        cell.value = new_value;
        cell.level = new_level;
    }

    fn record_assignment(
        &mut self,
        index: u16,
        new_value: Option<PageListId>,
        target_level: u32,
        group_save_position: u32,
    ) {
        let old_value = self.cell(index).value.clone();
        let old_level = self.cell(index).level;
        if self.operation_depth != 0 {
            self.operation_entries.push(DurableMutation {
                index,
                alternate: old_value.clone(),
                alternate_level: old_level,
                group_save_position,
            });
        }
        if target_level > LEVEL_ONE && old_level < target_level {
            if let Some(group) = self.groups.last_mut() {
                debug_assert_eq!(group.level, target_level);
                group.entries.push(DurableMutation {
                    index,
                    alternate: old_value,
                    alternate_level: old_level,
                    group_save_position,
                });
            }
        }
        self.install_raw(index, new_value, target_level);
    }

    pub(crate) fn assign(
        &mut self,
        index: u16,
        value: Option<PageListId>,
        global: bool,
        current_level: u32,
        group_save_position: u32,
    ) {
        let target_level = if global { LEVEL_ONE } else { current_level };
        self.record_assignment(index, value, target_level, group_save_position);
    }

    /// TeX82 §1079 `\box` / `\vsplit`: replaces the register value while
    /// preserving its current save level (so an enclosing local binding is not
    /// overridden to global).
    pub(crate) fn replace(&mut self, index: u16, value: Option<PageListId>) {
        let old_value = self.cell(index).value.clone();
        let old_level = self.cell(index).level;
        if self.operation_depth != 0 {
            self.operation_entries.push(DurableMutation {
                index,
                alternate: old_value,
                alternate_level: old_level,
                group_save_position: 0,
            });
        }
        self.install_raw(index, value, old_level);
    }

    pub(crate) fn set_box_dimension(
        &mut self,
        index: u16,
        dimension: crate::command_context::BoxDimension,
        value: crate::scaled::Scaled,
    ) -> bool {
        let Some(current) = self.value(index).cloned() else {
            return false;
        };
        let track_identity = self.semantic_identity.is_some();
        let Some((_, updated)) = set_box_list_dimension(&current, dimension, value, track_identity)
        else {
            return false;
        };
        self.replace(index, Some(updated));
        true
    }

    pub(crate) fn copy_to_page(&self, index: u16) -> Option<PageListId> {
        self.value(index).cloned()
    }

    pub(crate) fn take_to_page(&mut self, index: u16) -> Option<PageListId> {
        let value = self.value(index).cloned()?;
        self.replace(index, None);
        Some(value)
    }

    pub(crate) fn begin_group(&mut self, level: u32) {
        self.groups.push(DurableGroup {
            level,
            entries: Vec::new(),
        });
    }

    pub(crate) fn begin_unsave(&mut self, expected_level: u32) -> Result<BoxUnsave<'_>, BankError> {
        let group = self.groups.pop().ok_or(BankError::IndexOutOfBounds)?;
        assert_eq!(group.level, expected_level, "box group level mismatch");
        let dense = group.entries.iter().rposition(|entry| entry.index <= 255);
        let sparse = group.entries.iter().rposition(|entry| entry.index > 255);
        Ok(BoxUnsave {
            state: self,
            group,
            dense,
            sparse,
        })
    }

    pub(crate) fn begin_operation(&mut self) -> DurableBoxOperation {
        let position = self.operation_entries.len();
        self.operation_depth += 1;
        DurableBoxOperation {
            depth: self.groups.len(),
            position,
        }
    }

    pub(crate) fn roll_operation(&mut self, operation: &mut DurableBoxOperation) {
        debug_assert!(self.operation_depth != 0);
        if self.operation_depth == 1 {
            self.operation_entries.clear();
        }
        operation.depth = self.groups.len();
        operation.position = self.operation_entries.len();
    }

    pub(crate) fn commit_operation(&mut self, operation: DurableBoxOperation) {
        assert!(self.operation_depth != 0);
        assert!(operation.position <= self.operation_entries.len());
        self.operation_depth -= 1;
        if self.operation_depth == 0 {
            self.operation_entries.clear();
        }
    }

    pub(crate) fn rollback_operation(&mut self, operation: DurableBoxOperation) {
        assert!(self.operation_depth != 0);
        while self.operation_entries.len() > operation.position {
            let entry = self
                .operation_entries
                .pop()
                .expect("operation entry exists");
            self.install_raw(entry.index, entry.alternate, entry.alternate_level);
        }
        while self.groups.len() > operation.depth {
            self.groups.pop();
        }
        self.operation_depth -= 1;
        if self.operation_depth == 0 {
            self.operation_entries.clear();
        }
    }
}

/// Ref-counted storage for `\pdfxform` box closures.
#[derive(Clone, Default)]
pub(crate) struct DurableFormState {
    forms: Vec<(u32, PageListId)>,
}

impl DurableFormState {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn insert(&mut self, object: u32, root: PageListId) {
        if let Some((_, slot)) = self.forms.iter_mut().find(|(id, _)| *id == object) {
            *slot = root;
        } else {
            self.forms.push((object, root));
        }
    }

    pub(crate) fn owner(&self, object: u32) -> Option<&PageListId> {
        self.forms
            .iter()
            .find(|(id, _)| *id == object)
            .map(|(_, list)| list)
    }

    pub(crate) fn truncate(&mut self, len: usize) {
        self.forms.truncate(len);
    }

    pub(crate) fn copy_to_page(&self, object: u32) -> Option<PageListId> {
        self.owner(object).cloned()
    }
}
