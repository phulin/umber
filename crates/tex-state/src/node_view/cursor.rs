//! Direct borrowed traversal over immutable [`Node`] slices.

use super::view::NodeView;
use crate::glue::GlueSpec;
use crate::node::Node;
use crate::page_node_arena::PageListId;

/// Width-bearing semantic facts read directly from a node.
#[derive(Clone, Debug, PartialEq)]
pub enum HorizontalNode {
    Glyph {
        font: crate::ids::FontId,
        ch: char,
    },
    Kern {
        amount: crate::scaled::Scaled,
        kind: Option<crate::node::KernKind>,
    },
    Glue(GlueSpec),
    Rule(Option<crate::scaled::Scaled>),
    Box(crate::scaled::Scaled),
    Unset(crate::scaled::Scaled),
    Disc(PageListId),
    Image(crate::scaled::Scaled),
    Math(crate::scaled::Scaled),
    Ignored,
}

const _: () = assert!(core::mem::size_of::<HorizontalNode>() <= 48);

/// Borrowed reference to one immutable [`Node`].
#[derive(Clone, Copy)]
pub struct DirectNodeView<'a> {
    node: &'a Node,
}

impl<'a> DirectNodeView<'a> {
    #[must_use]
    pub const fn owned(node: &'a Node) -> Self {
        Self { node }
    }

    #[must_use]
    pub const fn as_node(self) -> &'a Node {
        self.node
    }

    #[must_use]
    pub fn kind(self) -> Option<crate::node::NodeKind> {
        Some(self.node.kind())
    }

    #[must_use]
    pub(crate) fn tex_memory_words(self, etex_node_sizes: bool) -> (usize, usize) {
        self.node.tex_memory_words(etex_node_sizes)
    }

    #[must_use]
    pub fn character(self) -> Option<(crate::ids::FontId, char, crate::token::OriginId)> {
        match self.node {
            Node::Char { font, ch, origin } => Some((*font, *ch, *origin)),
            _ => None,
        }
    }

    #[must_use]
    pub fn glyph(self) -> Option<(crate::ids::FontId, char)> {
        match self.node {
            Node::Char { font, ch, .. } | Node::Lig { font, ch, .. } => Some((*font, *ch)),
            _ => None,
        }
    }

    #[must_use]
    pub fn kern(self) -> Option<(crate::scaled::Scaled, crate::node::KernKind)> {
        match self.node {
            Node::Kern { amount, kind } => Some((*amount, *kind)),
            _ => None,
        }
    }

    #[must_use]
    pub fn penalty(self) -> Option<i32> {
        match self.node {
            Node::Penalty(value) => Some(*value),
            _ => None,
        }
    }

    #[must_use]
    pub fn glue_kind(self) -> Option<crate::node::GlueKind> {
        match self.node {
            Node::Glue { kind, .. } => Some(*kind),
            _ => None,
        }
    }

    #[must_use]
    pub fn has_glue_leader(self) -> bool {
        matches!(
            self.node,
            Node::Glue {
                leader: Some(_),
                ..
            }
        )
    }

    #[must_use]
    pub fn direction(self) -> Option<crate::node::Direction> {
        match self.node {
            Node::Direction(direction) => Some(*direction),
            _ => None,
        }
    }

    #[must_use]
    pub fn lineage_cell_count(self) -> usize {
        match self.node {
            Node::Char { .. } => 1,
            Node::Lig { orig, .. } => orig.len(),
            _ => 0,
        }
    }

    #[must_use]
    pub fn discretionary(
        self,
    ) -> Option<(
        crate::node::DiscKind,
        PageListId,
        PageListId,
        PageListId,
        u8,
    )> {
        match self.node {
            Node::Disc {
                kind,
                pre,
                post,
                replace,
                physical_replace_count,
            } => Some((
                *kind,
                pre.clone(),
                post.clone(),
                replace.clone(),
                *physical_replace_count,
            )),
            _ => None,
        }
    }

    #[must_use]
    pub fn discretionary_break(self) -> Option<(crate::node::DiscKind, PageListId, PageListId)> {
        match self.node {
            Node::Disc {
                kind, pre, post, ..
            } => Some((*kind, pre.clone(), post.clone())),
            _ => None,
        }
    }

    #[must_use]
    pub fn discretionary_replace(self) -> Option<PageListId> {
        match self.node {
            Node::Disc { replace, .. } => Some(replace.clone()),
            _ => None,
        }
    }

    #[must_use]
    pub fn horizontal(self) -> HorizontalNode {
        match self.node {
            Node::Char { font, ch, .. } | Node::Lig { font, ch, .. } => HorizontalNode::Glyph {
                font: *font,
                ch: *ch,
            },
            Node::Kern { amount, kind } => HorizontalNode::Kern {
                amount: *amount,
                kind: Some(*kind),
            },
            Node::MarginKern { amount, .. } => HorizontalNode::Kern {
                amount: *amount,
                kind: None,
            },
            Node::Glue { spec, .. } => HorizontalNode::Glue(*spec),
            Node::Rule { width, .. } => HorizontalNode::Rule(*width),
            Node::HList(value) | Node::VList(value) => HorizontalNode::Box(value.width),
            Node::Unset(value) => HorizontalNode::Unset(value.width),
            Node::Disc { replace, .. } => HorizontalNode::Disc(replace.clone()),
            Node::Whatsit(
                crate::node::Whatsit::PdfRefXForm { width, .. }
                | crate::node::Whatsit::PdfRefXImage { width, .. },
            ) => HorizontalNode::Image(*width),
            Node::MathOn(width) | Node::MathOff(width) => HorizontalNode::Math(*width),
            _ => HorizontalNode::Ignored,
        }
    }
}

const _: () = assert!(core::mem::size_of::<DirectNodeView<'static>>() <= 24);

/// Borrowed slice cursor over immutable TeX nodes.
#[derive(Clone, Copy)]
pub struct NodeCursor<'a> {
    nodes: &'a [Node],
}

impl core::fmt::Debug for NodeCursor<'_> {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.debug_list().entries(self.iter()).finish()
    }
}

impl PartialEq for NodeCursor<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && self.iter().eq(other.iter())
    }
}

impl<'a> NodeCursor<'a> {
    #[must_use]
    pub const fn empty() -> Self {
        Self { nodes: &[] }
    }

    #[must_use]
    pub const fn nodes(self) -> Self {
        self
    }

    #[must_use]
    pub const fn owned(nodes: &'a [Node]) -> Self {
        Self { nodes }
    }

    #[must_use]
    pub const fn as_slice(self) -> &'a [Node] {
        self.nodes
    }

    #[must_use]
    pub const fn len(&self) -> usize {
        self.nodes.len()
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    #[must_use]
    pub fn get(&self, index: usize) -> Option<NodeView<'a>> {
        self.nodes.get(index).map(NodeView::from)
    }

    #[must_use]
    pub fn get_direct(&self, index: usize) -> Option<DirectNodeView<'a>> {
        self.nodes.get(index).map(DirectNodeView::owned)
    }

    #[doc(hidden)]
    #[must_use]
    pub fn testing_node_address(&self, index: usize) -> Option<*const Node> {
        self.nodes.get(index).map(core::ptr::from_ref)
    }

    #[must_use]
    pub fn first(&self) -> Option<NodeView<'a>> {
        self.get(0)
    }

    #[must_use]
    pub fn last(&self) -> Option<NodeView<'a>> {
        self.nodes.last().map(NodeView::from)
    }

    #[must_use]
    pub fn char_codes(&self, index: usize) -> Option<CharCodes<'a>> {
        CharCodes::new(*self, index)
    }

    #[must_use]
    pub fn char_run(&self, index: usize) -> Option<CharRun<'a>> {
        CharRun::new(*self, index)
    }

    pub fn iter(&self) -> NodeCursorIter<'a> {
        NodeCursorIter(self.nodes.iter())
    }

    pub fn iter_from(&self, start: usize) -> NodeCursorIter<'a> {
        self.iter_range(start..self.nodes.len())
    }

    pub fn iter_range(&self, range: core::ops::Range<usize>) -> NodeCursorIter<'a> {
        let end = range.end.min(self.nodes.len());
        NodeCursorIter(self.nodes[range.start.min(end)..end].iter())
    }

    pub fn for_each(&self, mut visit: impl FnMut(NodeView<'a>)) {
        for node in self.nodes {
            visit(NodeView::from(node));
        }
    }

    pub fn for_each_direct(&self, mut visit: impl FnMut(DirectNodeView<'a>)) {
        for node in self.nodes {
            visit(DirectNodeView::owned(node));
        }
    }

    pub fn try_for_each_range<B>(
        &self,
        selected: core::ops::Range<usize>,
        mut visit: impl FnMut(usize, NodeView<'a>) -> core::ops::ControlFlow<B>,
    ) -> core::ops::ControlFlow<B> {
        assert!(
            selected.start <= selected.end && selected.end <= self.nodes.len(),
            "node traversal range must be in bounds"
        );
        for (offset, node) in self.nodes[selected.clone()].iter().enumerate() {
            if let core::ops::ControlFlow::Break(value) =
                visit(selected.start + offset, NodeView::from(node))
            {
                return core::ops::ControlFlow::Break(value);
            }
        }
        core::ops::ControlFlow::Continue(())
    }

    pub fn try_for_each_direct_range<B>(
        &self,
        selected: core::ops::Range<usize>,
        mut visit: impl FnMut(usize, DirectNodeView<'a>) -> core::ops::ControlFlow<B>,
    ) -> core::ops::ControlFlow<B> {
        assert!(
            selected.start <= selected.end && selected.end <= self.nodes.len(),
            "node traversal range must be in bounds"
        );
        for (offset, node) in self.nodes[selected.clone()].iter().enumerate() {
            if let core::ops::ControlFlow::Break(value) =
                visit(selected.start + offset, DirectNodeView::owned(node))
            {
                return core::ops::ControlFlow::Break(value);
            }
        }
        core::ops::ControlFlow::Continue(())
    }

    pub fn for_each_range(
        &self,
        selected: core::ops::Range<usize>,
        mut visit: impl FnMut(usize, NodeView<'a>),
    ) {
        let _: core::ops::ControlFlow<core::convert::Infallible> =
            self.try_for_each_range(selected, |index, node| {
                visit(index, node);
                core::ops::ControlFlow::Continue(())
            });
    }
}

impl<'a> IntoIterator for NodeCursor<'a> {
    type Item = NodeView<'a>;
    type IntoIter = NodeCursorIter<'a>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

pub struct NodeCursorIter<'a>(core::slice::Iter<'a, Node>);

impl NodeCursorIter<'_> {
    pub fn cloned(self) -> impl DoubleEndedIterator<Item = Node> + ExactSizeIterator {
        self.map(|node| node.to_owned())
    }
}

impl<'a> Iterator for NodeCursorIter<'a> {
    type Item = NodeView<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        self.0.next().map(NodeView::from)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.0.size_hint()
    }
}

impl ExactSizeIterator for NodeCursorIter<'_> {}

impl<'a> DoubleEndedIterator for NodeCursorIter<'a> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.0.next_back().map(NodeView::from)
    }
}

/// Lazy same-font byte-character run.
pub struct CharCodes<'a> {
    nodes: &'a [Node],
    next: usize,
    font: crate::ids::FontId,
}

impl<'a> CharCodes<'a> {
    fn new(cursor: NodeCursor<'a>, index: usize) -> Option<Self> {
        let Node::Char { font, ch, .. } = cursor.nodes.get(index)? else {
            return None;
        };
        u8::try_from(*ch as u32).ok()?;
        Some(Self {
            nodes: cursor.nodes,
            next: index,
            font: *font,
        })
    }

    #[must_use]
    pub const fn font(&self) -> crate::ids::FontId {
        self.font
    }
}

impl Iterator for CharCodes<'_> {
    type Item = u8;

    fn next(&mut self) -> Option<Self::Item> {
        let Node::Char { font, ch, .. } = self.nodes.get(self.next)? else {
            return None;
        };
        if *font != self.font {
            return None;
        }
        let code = u8::try_from(*ch as u32).ok()?;
        self.next += 1;
        Some(code)
    }
}

/// Borrowed maximal run of byte characters with one font.
#[derive(Clone, Copy, Debug)]
pub struct CharRun<'a> {
    nodes: &'a [Node],
    start: usize,
    end: usize,
    font: crate::ids::FontId,
}

impl<'a> CharRun<'a> {
    fn new(cursor: NodeCursor<'a>, start: usize) -> Option<Self> {
        let Node::Char { font, ch, .. } = cursor.nodes.get(start)? else {
            return None;
        };
        u8::try_from(*ch as u32).ok()?;
        let mut end = start + 1;
        while let Some(Node::Char {
            font: candidate,
            ch,
            ..
        }) = cursor.nodes.get(end)
        {
            if candidate != font || u8::try_from(*ch as u32).is_err() {
                break;
            }
            end += 1;
        }
        Some(Self {
            nodes: cursor.nodes,
            start,
            end,
            font: *font,
        })
    }

    #[must_use]
    pub const fn font(self) -> crate::ids::FontId {
        self.font
    }

    #[must_use]
    pub const fn len(self) -> usize {
        self.end - self.start
    }

    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.start == self.end
    }

    pub fn codes(self) -> impl ExactSizeIterator<Item = u8> + 'a {
        self.nodes[self.start..self.end].iter().map(|node| {
            let Node::Char { ch, .. } = node else {
                unreachable!("character-run bounds contain only characters")
            };
            u8::try_from(*ch as u32).expect("character-run bounds contain only byte characters")
        })
    }

    pub fn origins(self) -> impl ExactSizeIterator<Item = crate::token::OriginId> + 'a {
        self.nodes[self.start..self.end].iter().map(|node| {
            let Node::Char { origin, .. } = node else {
                unreachable!("character-run bounds contain only characters")
            };
            *origin
        })
    }
}
