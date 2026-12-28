//! Reusable node storage visible only while one shipout attempt is active.
//!
//! Rows are self-contained: every child names another scratch row. Page and
//! durable coordinates are borrowed only while recursively materializing a
//! scratch-local replacement and can never be stored here.

use core::sync::atomic::{AtomicU64, Ordering};

use crate::glue::GlueSpec;
use crate::node::{Node, NodeTokenKey};
use crate::page_node_arena::PageListId;

#[cfg(test)]
mod tests;

static NEXT_SHIPOUT_SCRATCH_OWNER: AtomicU64 = AtomicU64::new(1);
static NEXT_SHIPOUT_SCRATCH_SERIAL: AtomicU64 = AtomicU64::new(1);

/// Copy-only coordinate into the current generation's shipout scratch lane.
///
/// Constructors are private. Semantic page carriers accept `PageListId`
/// instead, making a scratch-coordinate escape a Rust type error.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ShipoutScratchListId {
    owner: u64,
    row: u32,
    serial: u64,
}

/// Borrow-only coordinate used by one active shipout traversal.
///
/// No semantic page, mode, journal, format, memo, or checkpoint carrier
/// accepts this type.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ShipoutListId {
    Page(PageListId),
    Scratch(ShipoutScratchListId),
}

/// Node representation stored only in the reusable shipout lane.
pub type ShipoutScratchNode = Node<ShipoutScratchListId, GlueSpec, NodeTokenKey>;

/// Token payload selected from one immutable shipout source node.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShipoutTokenField {
    DeferredWrite,
    DeferredSpecial,
    DeferredPdfLiteral,
    PdfDestinationIdentifier,
    PdfThreadIdentifier,
    PdfThreadAttributes,
}

/// Borrow-only coordinate for a shipout source node whose non-token payload
/// must be interpreted in place.
pub struct ShipoutNodeSource {
    pub(crate) list: ShipoutListId,
    pub(crate) index: usize,
}

impl Clone for ShipoutNodeSource {
    fn clone(&self) -> Self {
        Self {
            list: self.list.clone(),
            index: self.index,
        }
    }
}

impl core::fmt::Debug for ShipoutNodeSource {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str("ShipoutNodeSource(..)")
    }
}

impl ShipoutNodeSource {
    #[must_use]
    pub fn new(list: ShipoutListId, index: usize) -> Self {
        Self { list, index }
    }
}

/// Token input retained across deferred replay.
pub struct ShipoutTokenSource {
    pub(crate) list: ShipoutListId,
    pub(crate) index: usize,
    pub(crate) field: ShipoutTokenField,
}

impl Clone for ShipoutTokenSource {
    fn clone(&self) -> Self {
        Self {
            list: self.list.clone(),
            index: self.index,
            field: self.field,
        }
    }
}

impl core::fmt::Debug for ShipoutTokenSource {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str("ShipoutTokenSource(..)")
    }
}

impl ShipoutTokenSource {
    #[must_use]
    pub fn new(list: ShipoutListId, index: usize, field: ShipoutTokenField) -> Self {
        Self { list, index, field }
    }
}

/// Nested scratch suffix opened by one aggregate shipout transaction.
#[derive(Clone, Copy)]
pub(crate) struct ShipoutScratchMark {
    owner: u64,
    active_rows: u32,
}

struct ShipoutScratchRow {
    serial: u64,
    nodes: Vec<ShipoutScratchNode>,
}

/// One generation-owned lane whose physical rows remain at warmed high water.
pub(crate) struct ShipoutScratchArena {
    owner: u64,
    active_rows: usize,
    rows: Vec<ShipoutScratchRow>,
}

impl Default for ShipoutScratchArena {
    fn default() -> Self {
        let owner = NEXT_SHIPOUT_SCRATCH_OWNER.fetch_add(1, Ordering::Relaxed);
        assert_ne!(owner, 0, "shipout scratch owner identity exhausted");
        Self {
            owner,
            active_rows: 0,
            rows: Vec::new(),
        }
    }
}

impl ShipoutScratchArena {
    pub(crate) fn mark(&self) -> ShipoutScratchMark {
        ShipoutScratchMark {
            owner: self.owner,
            active_rows: u32::try_from(self.active_rows).expect("shipout scratch exceeds u32 rows"),
        }
    }

    pub(crate) fn reset(&mut self, mark: ShipoutScratchMark) {
        assert_eq!(mark.owner, self.owner, "foreign shipout scratch mark");
        let active_rows = mark.active_rows as usize;
        assert!(
            active_rows <= self.active_rows,
            "shipout scratch mark is beyond the active suffix"
        );
        self.active_rows = active_rows;
    }

    /// Opens one empty final row. Nested rows may be opened before this one is
    /// filled because each stable row owns its warmed node buffer.
    pub(crate) fn begin_list(&mut self) -> ShipoutScratchListId {
        let index = self.active_rows;
        if index == self.rows.len() {
            self.rows.push(ShipoutScratchRow {
                serial: 0,
                nodes: Vec::new(),
            });
        }
        let row = &mut self.rows[index];
        row.serial = NEXT_SHIPOUT_SCRATCH_SERIAL.fetch_add(1, Ordering::Relaxed);
        assert_ne!(row.serial, 0, "shipout scratch serial exhausted");
        row.nodes.clear();
        self.active_rows += 1;
        ShipoutScratchListId {
            owner: self.owner,
            row: u32::try_from(index + 1).expect("shipout scratch exceeds u32 rows"),
            serial: row.serial,
        }
    }

    pub(crate) fn get(&self, id: ShipoutScratchListId) -> Option<&[ShipoutScratchNode]> {
        let index = id.row.checked_sub(1)? as usize;
        (id.owner == self.owner && index < self.active_rows)
            .then(|| self.rows.get(index))
            .flatten()
            .filter(|row| row.serial == id.serial)
            .map(|row| row.nodes.as_slice())
    }

    /// Appends one node directly to its final scratch row.
    pub(crate) fn push(&mut self, id: ShipoutScratchListId, node: ShipoutScratchNode) {
        let index = id
            .row
            .checked_sub(1)
            .expect("shipout scratch empty coordinate") as usize;
        assert!(index < self.active_rows, "shipout scratch row is inactive");
        let row = self
            .rows
            .get_mut(index)
            .filter(|row| id.owner == self.owner && row.serial == id.serial)
            .expect("shipout scratch builder belongs to the active transaction");
        row.nodes.push(node);
    }

    #[cfg(test)]
    pub(crate) fn high_water(&self) -> (usize, Vec<usize>) {
        (
            self.rows.len(),
            self.rows.iter().map(|row| row.nodes.capacity()).collect(),
        )
    }
}
