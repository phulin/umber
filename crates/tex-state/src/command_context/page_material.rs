//! Ref-counted page-material node-list operations on [`CommandContext`].

use super::*;
use crate::page_node_arena::{PageListError, PageMaterialActiveListBuilder};

impl crate::Universe {
    #[must_use]
    pub fn page_node_semantic_identity_enabled(&self) -> bool {
        self.page.identity_enabled()
    }

    /// Publishes one complete page-lifetime list inside this admitted episode.
    pub fn publish_page_nodes(&mut self, nodes: Vec<crate::node::Node>) -> PageListId {
        let etex_node_sizes = self.command_retained.engine_usage.uses_etex_node_sizes();
        let words = nodes.iter().fold((0_usize, 0_usize), |words, node| {
            let node_words = node.tex_memory_words(etex_node_sizes);
            (
                words.0.saturating_add(node_words.0),
                words.1.saturating_add(node_words.1),
            )
        });
        for node in &nodes {
            self.assert_live_node_font_roots(node);
        }
        let list = PageListId::from_vec(nodes, self.page.identity_enabled());
        self.command_retained
            .engine_usage
            .observe_transient_memory(words.0, words.1);
        list
    }

    /// Constructs one generated page node directly into a single-node list.
    pub fn construct_page_node(
        &mut self,
        initialize: impl FnOnce(crate::NodeDestination<'_>),
    ) -> PageListId {
        let mut slot = None;
        initialize(crate::NodeDestination::new(&mut slot));
        let node = slot.expect("node destination initialized its slot");
        self.publish_page_nodes(vec![node])
    }

    pub fn append_page_nodes(&mut self, left: PageListId, right: PageListId) -> PageListId {
        PageListId::append(left, right, self.page.identity_enabled())
    }

    pub fn open_page_active_list(&mut self, builder: &mut PageMaterialActiveListBuilder) {
        builder.open(self.page.identity_enabled());
    }

    pub fn push_page_active_list(
        &mut self,
        builder: &mut PageMaterialActiveListBuilder,
        node: crate::node::Node,
    ) {
        self.assert_live_node_font_roots(&node);
        let etex_node_sizes = self.command_retained.engine_usage.uses_etex_node_sizes();
        let words = node.tex_memory_words(etex_node_sizes);
        self.command_retained
            .engine_usage
            .observe_transient_memory(words.0, words.1);
        builder.push(node);
    }

    pub fn construct_page_active_list(
        &mut self,
        builder: &mut PageMaterialActiveListBuilder,
        initialize: impl FnOnce(crate::NodeDestination<'_>),
    ) {
        let mut slot = None;
        initialize(crate::NodeDestination::new(&mut slot));
        let node = slot.expect("node destination initialized its slot");
        self.push_page_active_list(builder, node);
    }

    pub fn append_page_active_list(
        &mut self,
        builder: &mut PageMaterialActiveListBuilder,
        list: &PageListId,
    ) {
        builder.append_list(list);
    }

    pub fn append_page_active_list_range(
        &mut self,
        builder: &mut PageMaterialActiveListBuilder,
        list: &PageListId,
        selected: core::ops::Range<usize>,
    ) {
        builder
            .append_range(list, selected)
            .expect("page active-list source range is in bounds");
    }

    pub fn finalize_page_active_list(
        &mut self,
        builder: &mut PageMaterialActiveListBuilder,
    ) -> PageListId {
        builder.finalize()
    }

    pub fn rollback_page_active_list(&mut self, builder: &mut PageMaterialActiveListBuilder) {
        builder.rollback();
    }

    pub fn compose_page_node_sequences(&mut self, inputs: &[PageListId]) -> PageListId {
        PageListId::compose(inputs, self.page.identity_enabled())
    }

    pub fn slice_page_node_sequence(
        &mut self,
        sequence: &PageListId,
        range: core::ops::Range<usize>,
    ) -> PageListId {
        sequence
            .slice(range, self.page.identity_enabled())
            .expect("page sequence range is in bounds")
    }

    pub fn project_unboxed_children(
        &mut self,
        children: PageListId,
        remove_margin_kerns: bool,
    ) -> PageListId {
        let is_margin_kern = |node: &crate::node::Node| {
            matches!(
                node,
                crate::node::Node::MarginKern { .. }
                    | crate::node::Node::Kern {
                        kind: crate::node::KernKind::LeftMargin
                            | crate::node::KernKind::RightMargin,
                        ..
                    }
            )
        };
        if !remove_margin_kerns || !children.as_slice().iter().any(is_margin_kern) {
            return children;
        }
        let filtered: Vec<_> = children
            .as_slice()
            .iter()
            .filter(|node| !is_margin_kern(node))
            .cloned()
            .collect();
        PageListId::from_vec(filtered, self.page.identity_enabled())
    }

    /// Reads box register `index` for `\shipout\copy` without copying its children.
    pub fn pin_box_for_shipout(&mut self, index: u16) -> Option<crate::node::Node> {
        self.durable_boxes
            .value(index)
            .and_then(|list| list.as_slice().first().cloned())
    }

    pub fn shipout_scratch_nodes(
        &self,
        list: ShipoutScratchListId,
    ) -> Option<&[crate::ShipoutScratchNode]> {
        self.shipout_scratch.get(list)
    }

    pub fn copy_page_list_to_shipout_scratch(
        &mut self,
        root: &PageListId,
    ) -> Result<ShipoutScratchListId, PageListError> {
        fn copy(
            context: &mut crate::Universe,
            source: &PageListId,
            copied: &mut std::collections::HashMap<PageListId, ShipoutScratchListId>,
        ) -> Result<ShipoutScratchListId, PageListError> {
            if let Some(destination) = copied.get(source) {
                return Ok(*destination);
            }
            let nodes: Vec<_> = source.as_slice().to_vec();
            let destination = context.begin_shipout_scratch_list();
            copied.insert(source.clone(), destination);
            for node in nodes {
                let node = node.map_lists(|child| {
                    copy(context, &child, copied).expect("page closure copies to shipout scratch")
                });
                context.push_shipout_scratch_node(destination, node);
            }
            Ok(destination)
        }

        copy(self, root, &mut std::collections::HashMap::new())
    }

    pub fn begin_shipout_scratch_list(&mut self) -> ShipoutScratchListId {
        self.shipout_scratch.begin_list()
    }

    pub fn push_shipout_scratch_node(
        &mut self,
        list: ShipoutScratchListId,
        node: crate::ShipoutScratchNode,
    ) {
        self.shipout_scratch.push(list, node);
    }

    pub fn visit_shipout_tokens<E>(
        &self,
        source: crate::ShipoutTokenSource,
        mut visit: impl FnMut(TokenWord) -> Result<(), E>,
    ) -> Result<(), E> {
        fn payload<'a, List, Glue, Tokens: Copy>(
            node: crate::NodeView<'a, List, Glue, Tokens>,
            field: crate::ShipoutTokenField,
        ) -> Option<Tokens> {
            match (node, field) {
                (
                    crate::NodeView::Whatsit(crate::node::Whatsit::DeferredWrite {
                        tokens, ..
                    }),
                    crate::ShipoutTokenField::DeferredWrite,
                )
                | (
                    crate::NodeView::Whatsit(crate::node::Whatsit::DeferredSpecial {
                        tokens, ..
                    }),
                    crate::ShipoutTokenField::DeferredSpecial,
                )
                | (
                    crate::NodeView::Whatsit(crate::node::Whatsit::DeferredPdfLiteral {
                        tokens,
                        ..
                    }),
                    crate::ShipoutTokenField::DeferredPdfLiteral,
                ) => Some(tokens),
                (
                    crate::NodeView::Whatsit(crate::node::Whatsit::PdfThread(thread)),
                    crate::ShipoutTokenField::PdfThreadAttributes,
                ) => Some(thread.attributes),
                _ => None,
            }
        }

        fn identifier<'a, List, Glue, Tokens: Copy>(
            node: crate::NodeView<'a, List, Glue, Tokens>,
            field: crate::ShipoutTokenField,
        ) -> Option<Tokens> {
            let identifier = match (node, field) {
                (
                    crate::NodeView::Whatsit(crate::node::Whatsit::PdfThread(thread)),
                    crate::ShipoutTokenField::PdfThreadIdentifier,
                ) => thread.identifier,
                (
                    crate::NodeView::Whatsit(crate::node::Whatsit::PdfDestination(destination)),
                    crate::ShipoutTokenField::PdfDestinationIdentifier,
                ) => destination.identifier,
                _ => return None,
            };
            match identifier {
                crate::node::NodePdfActionIdentifier::Name(tokens)
                | crate::node::NodePdfActionIdentifier::Raw(tokens) => Some(tokens),
                crate::node::NodePdfActionIdentifier::Number(_) => None,
            }
        }

        match source.list {
            crate::ShipoutListId::Page(list) => {
                let tokens = list
                    .cursor()
                    .get(source.index)
                    .expect("shipout token source belongs to the live page row");
                let key = identifier(tokens.clone(), source.field)
                    .or_else(|| payload(tokens, source.field))
                    .expect("shipout token field belongs to its page source");
                self.core_ref()
                    .node_token_words(key)
                    .expect("page shipout token key belongs to the admitted generation")
                    .iter()
                    .copied()
                    .try_for_each(&mut visit)
            }
            crate::ShipoutListId::Scratch(list) => {
                let node = self
                    .shipout_scratch
                    .get(list)
                    .and_then(|nodes| nodes.get(source.index))
                    .expect("shipout token source belongs to the active scratch row");
                let node = crate::NodeView::from(node);
                let key = identifier(node.clone(), source.field)
                    .or_else(|| payload(node, source.field))
                    .expect("shipout token field belongs to its scratch source");
                self.core_ref()
                    .node_token_words(key)
                    .expect("scratch shipout token key belongs to the admitted generation")
                    .iter()
                    .copied()
                    .try_for_each(&mut visit)
            }
        }
    }

    pub fn admit_shipout_tokens(
        &mut self,
        source: crate::ShipoutTokenSource,
    ) -> Result<TokenListId, DurableAllocationError> {
        let builder = self.begin_token_list_builder()?;
        match source.list {
            crate::ShipoutListId::Page(list) => {
                let node = list
                    .cursor()
                    .get(source.index)
                    .expect("page shipout token index is live");
                let tokens = match (node, source.field) {
                    (
                        crate::NodeView::Whatsit(crate::node::Whatsit::DeferredWrite {
                            tokens,
                            ..
                        }),
                        crate::ShipoutTokenField::DeferredWrite,
                    )
                    | (
                        crate::NodeView::Whatsit(crate::node::Whatsit::DeferredSpecial {
                            tokens,
                            ..
                        }),
                        crate::ShipoutTokenField::DeferredSpecial,
                    )
                    | (
                        crate::NodeView::Whatsit(crate::node::Whatsit::DeferredPdfLiteral {
                            tokens,
                            ..
                        }),
                        crate::ShipoutTokenField::DeferredPdfLiteral,
                    ) => tokens,
                    _ => panic!("page shipout token field matches its source node"),
                };
                self.core_mut()
                    .generation_mut()
                    .token_lists_mut()
                    .append_node_words_to_builder(&builder, tokens)?;
            }
            crate::ShipoutListId::Scratch(list) => {
                let node = self
                    .shipout_scratch
                    .get(list)
                    .and_then(|nodes| nodes.get(source.index))
                    .expect("scratch shipout token source is live");
                let tokens = match (crate::NodeView::from(node), source.field) {
                    (
                        crate::NodeView::Whatsit(crate::node::Whatsit::DeferredWrite {
                            tokens,
                            ..
                        }),
                        crate::ShipoutTokenField::DeferredWrite,
                    )
                    | (
                        crate::NodeView::Whatsit(crate::node::Whatsit::DeferredSpecial {
                            tokens,
                            ..
                        }),
                        crate::ShipoutTokenField::DeferredSpecial,
                    )
                    | (
                        crate::NodeView::Whatsit(crate::node::Whatsit::DeferredPdfLiteral {
                            tokens,
                            ..
                        }),
                        crate::ShipoutTokenField::DeferredPdfLiteral,
                    ) => tokens,
                    _ => panic!("scratch shipout token field matches its source node"),
                };
                self.core_mut()
                    .generation_mut()
                    .token_lists_mut()
                    .append_node_words_to_builder(&builder, tokens)?;
            }
        }
        self.seal_token_list_builder(builder)
    }

    pub fn page_node_list<'b>(
        &self,
        list: &'b PageListId,
    ) -> Result<crate::node_view::NodeCursor<'b>, PageListError> {
        Ok(list.cursor())
    }

    pub fn page_nodes<'b>(
        &self,
        list: &'b PageListId,
    ) -> Result<crate::node_view::NodeCursor<'b>, PageListError> {
        Ok(list.cursor())
    }

    pub fn page_node_sequence<'b>(
        &self,
        sequence: &'b PageListId,
    ) -> Result<crate::node_view::NodeCursor<'b>, PageListError> {
        Ok(sequence.cursor())
    }

    #[doc(hidden)]
    #[must_use]
    pub fn page_node_address_for_test(
        &self,
        root: &PageListId,
        index: usize,
    ) -> Option<*const crate::node::Node> {
        root.cursor().testing_node_address(index)
    }

    /// Borrows the live page-builder sequence for diagnostic rendering only.
    pub fn current_page_nodes(&self) -> crate::node_view::NodeCursorIter<'_> {
        self.page.current_page()
    }
}
