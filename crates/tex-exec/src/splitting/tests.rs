use super::*;
use tex_state::glue::Order;
use tex_state::node::{BoxNode, BoxNodeFields, KernKind, Sign};
use tex_state::scaled::GlueSetRatio;

fn sp(raw: i32) -> Scaled {
    Scaled::from_raw(raw)
}

#[test]
fn tex82_prune_page_top_prefix_and_split_skip_matrix() {
    crate::test_harness::with_nonstop_universe(|universe| {
        let mut stores = universe.command_context().expect("test state is admitted");
        let top = GlueSpec {
            width: sp(10),
            ..GlueSpec::ZERO
        };
        let discarded_glue = GlueSpec {
            width: sp(2),
            ..GlueSpec::ZERO
        };
        let children = tex_state::page_node_arena::PageListId::empty();
        let box_node = Node::HList(BoxNode::new(BoxNodeFields {
            width: sp(1),
            height: sp(4),
            depth: sp(1),
            shift: sp(0),
            box_lr: tex_state::node::BoxLr::Normal,
            glue_set: GlueSetRatio::ZERO,
            glue_sign: Sign::Normal,
            glue_order: Order::Normal,
            children,
        }));
        let source = stores.publish_page_nodes(vec![
            Node::Penalty(5),
            Node::Kern {
                amount: sp(1),
                kind: KernKind::Explicit,
            },
            Node::Glue {
                origin: tex_state::node::GlueSpecOrigin::Owned,
                spec: discarded_glue,
                kind: GlueKind::Normal,
                leader: None,
            },
            box_node,
        ]);
        let (pruned, discarded) = prune_page_top_list_with_discards(&mut stores, source, top);
        let discarded = stores.page_nodes(&discarded).expect("discard root");
        assert_eq!(discarded.len(), 3);
        let pruned = stores.page_nodes(&pruned).expect("retained root");
        let tex_state::NodeView::Glue {
            spec,
            kind: GlueKind::SplitTopSkip,
            ..
        } = pruned.get(0).expect("split top skip")
        else {
            panic!("split top skip")
        };
        assert_eq!(spec.width, sp(6));
        assert!(matches!(
            pruned.get(1).expect("retained box"),
            tex_state::NodeView::HList(_)
        ));
    });
}

#[test]
fn pdftex_prune_page_top_discards_snapy_but_preserves_other_whatsits() {
    // pdftex.web §§1378-1379 adds `pdf_snapy_node` to `prune_page_top`'s
    // discardable prefix without making other whatsit subtypes discardable.
    crate::test_harness::with_nonstop_universe(|universe| {
        let mut stores = universe.command_context().expect("test state is admitted");
        let top = GlueSpec::ZERO;
        let snap_glue = GlueSpec {
            width: sp(7),
            ..GlueSpec::ZERO
        };
        let box_node = Node::HList(BoxNode::new(BoxNodeFields {
            width: sp(1),
            height: sp(2),
            depth: sp(0),
            shift: sp(0),
            box_lr: tex_state::node::BoxLr::Normal,
            glue_set: GlueSetRatio::ZERO,
            glue_sign: Sign::Normal,
            glue_order: Order::Normal,
            children: tex_state::page_node_arena::PageListId::empty(),
        }));

        let source = stores.publish_page_nodes(vec![
            Node::Whatsit(tex_state::node::Whatsit::PdfSnapY { glue: snap_glue }),
            Node::Whatsit(tex_state::node::Whatsit::PdfSnapRefPoint),
            box_node.clone(),
        ]);
        let (pruned, discarded) = prune_page_top_list_with_discards(&mut stores, source, top);

        assert_eq!(
            stores
                .page_nodes(&discarded)
                .expect("discard root")
                .iter()
                .cloned()
                .collect::<Vec<_>>(),
            [Node::Whatsit(tex_state::node::Whatsit::PdfSnapY {
                glue: snap_glue
            })]
        );
        assert_eq!(
            stores
                .page_nodes(&pruned)
                .expect("retained root")
                .iter()
                .cloned()
                .collect::<Vec<_>>(),
            [
                Node::Whatsit(tex_state::node::Whatsit::PdfSnapRefPoint),
                Node::Glue {
                    origin: tex_state::node::GlueSpecOrigin::Owned,
                    spec: top,
                    kind: GlueKind::SplitTopSkip,
                    leader: None,
                },
                box_node,
            ]
        );
    });
}

#[test]
fn split_prune_keeps_interleaved_marks_and_whatsits_in_order() {
    crate::test_harness::with_nonstop_universe(|universe| {
        let mut stores = universe.command_context().expect("test state is admitted");
        let mark = stores
            .allocate_node_token_list(&[])
            .expect("mark payload belongs to this generation");
        let top = GlueSpec {
            width: sp(10),
            ..GlueSpec::ZERO
        };
        let box_node = Node::HList(BoxNode::new(BoxNodeFields {
            width: sp(1),
            height: sp(4),
            depth: sp(0),
            shift: sp(0),
            box_lr: tex_state::node::BoxLr::Normal,
            glue_set: GlueSetRatio::ZERO,
            glue_sign: Sign::Normal,
            glue_order: Order::Normal,
            children: PageListId::empty(),
        }));
        let discard_glue = Node::Glue {
            origin: tex_state::node::GlueSpecOrigin::Owned,
            spec: GlueSpec::ZERO,
            kind: GlueKind::Normal,
            leader: None,
        };
        let mark_node = Node::Mark {
            class: 2,
            tokens: mark,
        };
        let special = Node::Whatsit(Whatsit::PdfSnapRefPoint);
        let source_nodes = vec![
            Node::Penalty(1),
            mark_node.clone(),
            discard_glue.clone(),
            special.clone(),
            Node::Kern {
                amount: sp(2),
                kind: KernKind::Explicit,
            },
            mark_node.clone(),
            box_node.clone(),
            Node::Penalty(2),
            discard_glue.clone(),
        ];
        let source = stores.publish_page_nodes(source_nodes);
        let (retained, discarded) = prune_page_top_list_with_discards(&mut stores, source, top);
        let top_skip = Node::Glue {
            origin: tex_state::node::GlueSpecOrigin::Owned,
            spec: GlueSpec {
                width: sp(6),
                ..top
            },
            kind: GlueKind::SplitTopSkip,
            leader: None,
        };
        assert_eq!(
            stores
                .page_nodes(&retained)
                .expect("retained projection")
                .iter()
                .cloned()
                .collect::<Vec<_>>(),
            [
                mark_node.clone(),
                special,
                mark_node,
                top_skip,
                box_node,
                Node::Penalty(2),
                discard_glue.clone()
            ]
        );
        assert_eq!(
            stores
                .page_nodes(&discarded)
                .expect("discarded projection")
                .iter()
                .cloned()
                .collect::<Vec<_>>(),
            [
                Node::Penalty(1),
                discard_glue,
                Node::Kern {
                    amount: sp(2),
                    kind: KernKind::Explicit
                }
            ]
        );
    });
}
