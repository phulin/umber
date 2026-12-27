//! Ref-counted immutable node-list storage for page material and boxes.

use core::hash::{Hash, Hasher};
use core::num::NonZeroU64;
use core::ops::Range;
use std::sync::Arc;

use crate::node::Node;
use crate::node_sequence::{SemanticSequenceIdentity, semantic_node_identity};
use crate::node_view::NodeCursor;

/// Error returned when a node-list operation receives an out-of-bounds range
/// or invalid checkpoint.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PageListError {
    InvalidRange,
    InvalidCheckpoint,
}

impl core::fmt::Display for PageListError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::InvalidRange => formatter.write_str("page node list range out of bounds"),
            Self::InvalidCheckpoint => formatter.write_str("invalid page checkpoint"),
        }
    }
}

impl std::error::Error for PageListError {}

/// Ref-counted slice of immutable TeX [`Node`]s plus an optional cached
/// semantic sequence identity.
///
/// Slicing and cloning bump one reference count without copying nodes.
/// Deliberately not `Serialize`/`Deserialize` (runtime node lists cannot cross
/// durable format/memo wire boundaries directly).
#[derive(Clone)]
pub struct PageListId {
    nodes: Option<Arc<Vec<Node>>>,
    start: u32,
    len: u32,
    semantic_identity: Option<NonZeroU64>,
}

const _: () = assert!(core::mem::size_of::<PageListId>() <= 40);

impl Default for PageListId {
    fn default() -> Self {
        Self::empty()
    }
}

impl core::fmt::Debug for PageListId {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("PageListId")
            .field("len", &self.len())
            .finish_non_exhaustive()
    }
}

impl Drop for PageListId {
    fn drop(&mut self) {
        let Some(root) = self.nodes.take() else {
            return;
        };
        let Ok(mut nodes) = Arc::try_unwrap(root) else {
            return;
        };
        let mut stack = Vec::new();
        loop {
            for mut node in nodes.drain(..) {
                node.visit_node_lists_mut(|child| {
                    if let Some(arc) = child.nodes.take()
                        && let Ok(inner) = Arc::try_unwrap(arc)
                    {
                        stack.push(inner);
                    }
                });
            }
            let Some(next) = stack.pop() else {
                break;
            };
            nodes = next;
        }
    }
}

impl PartialEq for PageListId {
    fn eq(&self, other: &Self) -> bool {
        if self.len != other.len {
            return false;
        }
        if self.len == 0 {
            return true;
        }
        if self.semantic_identity != other.semantic_identity {
            return false;
        }
        match (&self.nodes, &other.nodes) {
            (Some(left), Some(right)) => Arc::ptr_eq(left, right) && self.start == other.start,
            (None, None) => true,
            _ => false,
        }
    }
}

impl Eq for PageListId {}

impl Hash for PageListId {
    fn hash<H: Hasher>(&self, state: &mut H) {
        if self.len == 0 {
            0_u64.hash(state);
        } else if let Some(identity) = self.semantic_identity {
            identity.hash(state);
        } else {
            let ptr = self
                .nodes
                .as_ref()
                .map_or(0, |arc| Arc::as_ptr(arc) as usize);
            ptr.hash(state);
            self.start.hash(state);
            self.len.hash(state);
        }
    }
}

fn encode_semantic_identity(
    len: usize,
    identity: Option<SemanticSequenceIdentity>,
) -> Option<NonZeroU64> {
    if len == 0 {
        return None;
    }
    identity.and_then(|identity| {
        debug_assert_eq!(identity.len(), len);
        NonZeroU64::new(identity.raw()).or(NonZeroU64::new(u64::MAX))
    })
}

impl PageListId {
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            nodes: None,
            start: 0,
            len: 0,
            semantic_identity: None,
        }
    }

    #[must_use]
    pub fn from_vec(nodes: Vec<Node>, track_identity: bool) -> Self {
        if nodes.is_empty() {
            return Self::empty();
        }
        let identity = track_identity.then(|| SemanticSequenceIdentity::from_nodes(&nodes));
        Self::from_vec_with_identity(nodes, identity)
    }

    #[must_use]
    pub(crate) fn from_vec_with_identity(
        nodes: Vec<Node>,
        identity: Option<SemanticSequenceIdentity>,
    ) -> Self {
        if nodes.is_empty() {
            return Self::empty();
        }
        let len = u32::try_from(nodes.len()).expect("node list exceeds u32 length");
        let semantic_identity = encode_semantic_identity(nodes.len(), identity);
        Self {
            nodes: Some(Arc::new(nodes)),
            start: 0,
            len,
            semantic_identity,
        }
    }

    #[must_use]
    pub fn as_slice(&self) -> &[Node] {
        match &self.nodes {
            Some(nodes) if self.len != 0 => {
                let start = self.start as usize;
                let end = start + self.len as usize;
                &nodes[start..end]
            }
            _ => &[],
        }
    }

    #[must_use]
    pub fn cursor(&self) -> NodeCursor<'_> {
        NodeCursor::owned(self.as_slice())
    }

    #[must_use]
    pub const fn len(&self) -> usize {
        self.len as usize
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[must_use]
    pub const fn semantic_identity(&self) -> Option<u64> {
        if self.len == 0 {
            Some(0)
        } else {
            match self.semantic_identity {
                Some(identity) => Some(identity.get()),
                None => None,
            }
        }
    }

    #[must_use]
    pub(crate) fn sequence_identity(&self) -> Option<SemanticSequenceIdentity> {
        self.semantic_identity()
            .map(|hash| SemanticSequenceIdentity::from_raw(hash, self.len()))
    }

    #[must_use]
    pub fn with_semantic_identity(&self) -> Self {
        if self.len == 0 || self.semantic_identity.is_some() {
            return self.clone();
        }
        let identity = SemanticSequenceIdentity::from_nodes(self.as_slice());
        Self {
            nodes: self.nodes.clone(),
            start: self.start,
            len: self.len,
            semantic_identity: encode_semantic_identity(self.len(), Some(identity)),
        }
    }

    #[must_use]
    pub fn list(&self) -> Self {
        self.clone()
    }

    #[must_use]
    pub fn sequence(&self) -> Self {
        self.clone()
    }

    /// Zero-copy slice of a subrange of this ref-counted list.
    pub fn slice(&self, range: Range<usize>, track_identity: bool) -> Result<Self, PageListError> {
        if range.start > range.end || range.end > self.len() {
            return Err(PageListError::InvalidRange);
        }
        if range.is_empty() {
            return Ok(Self::empty());
        }
        if range.start == 0 && range.end == self.len() {
            return Ok(if track_identity {
                self.with_semantic_identity()
            } else {
                self.clone()
            });
        }
        let start = self.start + u32::try_from(range.start).expect("slice start fits u32");
        let len = u32::try_from(range.len()).expect("slice len fits u32");
        let subslice = &self.as_slice()[range];
        let semantic_identity = if track_identity {
            let identity = SemanticSequenceIdentity::from_nodes(subslice);
            encode_semantic_identity(subslice.len(), Some(identity))
        } else {
            None
        };
        Ok(Self {
            nodes: self.nodes.clone(),
            start,
            len,
            semantic_identity,
        })
    }

    /// Appends `right` to `left`, reusing `left`'s backing buffer in place
    /// when `left` is uniquely owned at its tail.
    #[must_use]
    pub fn append(mut left: Self, right: Self, track_identity: bool) -> Self {
        if left.is_empty() {
            return if track_identity {
                right.with_semantic_identity()
            } else {
                right
            };
        }
        if right.is_empty() {
            return if track_identity {
                left.with_semantic_identity()
            } else {
                left
            };
        }
        let combined_identity = if track_identity {
            let left_id = left
                .sequence_identity()
                .unwrap_or_else(|| SemanticSequenceIdentity::from_nodes(left.as_slice()));
            let right_id = right
                .sequence_identity()
                .unwrap_or_else(|| SemanticSequenceIdentity::from_nodes(right.as_slice()));
            Some(left_id.concat(right_id))
        } else {
            None
        };
        if let Some(arc) = left.nodes.as_mut()
            && left.start == 0
            && left.len as usize == arc.len()
            && Arc::strong_count(arc) == 1
        {
            let vec = Arc::make_mut(arc);
            vec.extend_from_slice(right.as_slice());
            let len = u32::try_from(vec.len()).expect("node list exceeds u32 length");
            let semantic_identity = encode_semantic_identity(vec.len(), combined_identity);
            return Self {
                nodes: left.nodes.take(),
                start: 0,
                len,
                semantic_identity,
            };
        }
        let mut combined = Vec::with_capacity(left.len() + right.len());
        combined.extend_from_slice(left.as_slice());
        combined.extend_from_slice(right.as_slice());
        Self::from_vec_with_identity(combined, combined_identity)
    }

    /// Concatenates zero or more node lists, returning an O(1) clone when at
    /// most one input is non-empty.
    #[must_use]
    pub fn compose(inputs: &[Self], track_identity: bool) -> Self {
        let mut non_empty = inputs.iter().filter(|list| !list.is_empty());
        let Some(first) = non_empty.next() else {
            return Self::empty();
        };
        if non_empty.next().is_none() {
            return if track_identity {
                first.with_semantic_identity()
            } else {
                first.clone()
            };
        }
        let total: usize = inputs.iter().map(Self::len).sum();
        let mut combined = Vec::with_capacity(total);
        let mut identity = track_identity.then(SemanticSequenceIdentity::empty);
        for input in inputs {
            if input.is_empty() {
                continue;
            }
            if let Some(acc) = identity.as_mut() {
                let piece = input
                    .sequence_identity()
                    .unwrap_or_else(|| SemanticSequenceIdentity::from_nodes(input.as_slice()));
                *acc = acc.concat(piece);
            }
            combined.extend_from_slice(input.as_slice());
        }
        Self::from_vec_with_identity(combined, identity)
    }
}

/// Incremental builder for constructing one ref-counted [`PageListId`].
#[derive(Clone, Debug, Default)]
pub struct PageMaterialActiveListBuilder {
    nodes: Vec<Node>,
    open: bool,
    track_identity: bool,
    identity: Option<SemanticSequenceIdentity>,
}

impl PageMaterialActiveListBuilder {
    #[must_use]
    pub const fn vacant() -> Self {
        Self {
            nodes: Vec::new(),
            open: false,
            track_identity: false,
            identity: None,
        }
    }

    #[must_use]
    pub const fn is_vacant(&self) -> bool {
        !self.open
    }

    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.open
    }

    pub fn open(&mut self, track_identity: bool) {
        assert!(!self.open, "active list builder is already open");
        self.nodes.clear();
        self.open = true;
        self.track_identity = track_identity;
        self.identity = track_identity.then(SemanticSequenceIdentity::empty);
    }

    pub fn push(&mut self, node: Node) {
        assert!(self.open, "active list builder must be open before push");
        if let Some(identity) = self.identity.as_mut() {
            identity.push_back(semantic_node_identity(&node));
        }
        self.nodes.push(node);
    }

    pub fn append_list(&mut self, list: &PageListId) {
        assert!(self.open, "active list builder must be open before append");
        if list.is_empty() {
            return;
        }
        if let Some(identity) = self.identity.as_mut() {
            let piece = list
                .sequence_identity()
                .unwrap_or_else(|| SemanticSequenceIdentity::from_nodes(list.as_slice()));
            *identity = identity.concat(piece);
        }
        self.nodes.extend_from_slice(list.as_slice());
    }

    pub fn append_range(
        &mut self,
        list: &PageListId,
        range: Range<usize>,
    ) -> Result<(), PageListError> {
        assert!(self.open, "active list builder must be open before append");
        if range.start > range.end || range.end > list.len() {
            return Err(PageListError::InvalidRange);
        }
        let slice = &list.as_slice()[range];
        if slice.is_empty() {
            return Ok(());
        }
        if let Some(identity) = self.identity.as_mut() {
            for node in slice {
                identity.push_back(semantic_node_identity(node));
            }
        }
        self.nodes.extend_from_slice(slice);
        Ok(())
    }

    pub fn finalize(&mut self) -> PageListId {
        assert!(
            self.open,
            "active list builder must be open before finalize"
        );
        self.open = false;
        let nodes = core::mem::take(&mut self.nodes);
        let identity = self.identity.take();
        self.track_identity = false;
        PageListId::from_vec_with_identity(nodes, identity)
    }

    pub fn rollback(&mut self) {
        self.nodes.clear();
        self.open = false;
        self.track_identity = false;
        self.identity = None;
    }
}
