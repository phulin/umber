use tex_state::glue::{GlueSpec, Order};
use tex_state::math::MathListNode;
use tex_state::node::{BoxLr, BoxNode, BoxNodeFields, Direction, GlueKind, KernKind, Node, Sign};
use tex_state::scaled::{GlueSetRatio, Scaled};
use tex_state::token::OriginId;

use super::finish_math_lists_owned;

#[test]
fn math_lowering_preserves_native_nodes_and_nested_boxes() {
    crate::test_harness::with_nonstop_plain_universe(|universe| {
        let mut stores = universe.command_context().expect("test state is admitted");
        let leaf_children = stores.publish_page_nodes(vec![Node::Penalty(17)]);
        let nested_box = Node::HList(box_node(leaf_children.clone(), 13));
        let box_children = stores.publish_page_nodes(vec![nested_box]);
        let font = stores.current_font();
        let math_content = stores.publish_page_nodes(vec![
            Node::Penalty(19),
            Node::Kern {
                amount: Scaled::from_raw(23),
                kind: KernKind::Explicit,
            },
            Node::Glue {
                origin: tex_state::node::GlueSpecOrigin::Owned,
                spec: GlueSpec::ZERO,
                kind: GlueKind::Normal,
                leader: None,
            },
            Node::Rule {
                width: Some(Scaled::from_raw(29)),
                height: Some(Scaled::from_raw(31)),
                depth: Some(Scaled::from_raw(37)),
            },
            Node::Char {
                font,
                ch: 'x',
                origin: OriginId::UNKNOWN,
            },
            Node::HList(box_node(box_children.clone(), 41)),
            Node::VList(box_node(box_children.clone(), 43)),
            Node::Direction(Direction::BeginL),
        ]);
        let source = stores.publish_page_nodes(vec![
            Node::Penalty(111),
            Node::MathList(MathListNode {
                display: false,
                content: math_content,
            }),
            Node::Penalty(222),
        ]);

        let lowered = finish_math_lists_owned(
            &mut stores,
            &mut tex_state::diagnostic::DiagnosticEffects::new(),
            &mut crate::geometry::IgnorePackGeometry,
            source,
            true,
        );

        let lowered = stores
            .page_node_list(&lowered)
            .expect("lowered math belongs to the page arena");
        assert_eq!(lowered.len(), 12);
        assert!(matches!(
            lowered.get(0),
            Some(tex_state::NodeView::Penalty(111))
        ));
        assert!(matches!(
            lowered.get(1),
            Some(tex_state::NodeView::MathOn(_))
        ));
        assert!(matches!(
            lowered.get(10),
            Some(tex_state::NodeView::MathOff(_))
        ));
        assert!(matches!(
            lowered.get(11),
            Some(tex_state::NodeView::Penalty(222))
        ));
        for index in [7, 8] {
            let children = match lowered.get(index) {
                Some(tex_state::NodeView::HList(boxed) | tex_state::NodeView::VList(boxed)) => {
                    boxed.children
                }
                other => panic!("source box survives at {index}: {other:?}"),
            };
            assert_eq!(children, box_children);
            let nested = stores
                .page_node_list(&children)
                .expect("retained nested list remains live");
            let nested_children = match nested.get(0) {
                Some(tex_state::NodeView::HList(boxed)) => boxed.children,
                other => panic!("nested hlist survives: {other:?}"),
            };
            assert_eq!(nested_children, leaf_children);
        }
    });
}

#[test]
fn math_lowering_appends_exactly_the_mu_rewrites() {
    crate::test_harness::with_nonstop_plain_universe(|universe| {
        let mut stores = universe.command_context().expect("test state is admitted");
        let math_content = stores.publish_page_nodes(vec![
            Node::Kern {
                amount: Scaled::from_raw(2 * Scaled::UNITY),
                kind: KernKind::Mu,
            },
            Node::Glue {
                origin: tex_state::node::GlueSpecOrigin::Owned,
                spec: GlueSpec {
                    width: Scaled::from_raw(3 * Scaled::UNITY),
                    ..GlueSpec::ZERO
                },
                kind: GlueKind::MuSkip,
                leader: None,
            },
        ]);
        let wrapper = stores.publish_page_nodes(vec![Node::MathList(MathListNode {
            display: false,
            content: math_content,
        })]);

        let lowered = finish_math_lists_owned(
            &mut stores,
            &mut tex_state::diagnostic::DiagnosticEffects::new(),
            &mut crate::geometry::IgnorePackGeometry,
            wrapper,
            true,
        );

        let lowered = stores
            .page_node_list(&lowered)
            .expect("lowered math belongs to the page arena");
        assert!(matches!(
            lowered.get(1),
            Some(tex_state::NodeView::Kern {
                kind: KernKind::Explicit,
                ..
            })
        ));
        assert!(matches!(
            lowered.get(2),
            Some(tex_state::NodeView::Glue {
                kind: GlueKind::Normal,
                ..
            })
        ));
    });
}

fn box_node(children: tex_state::page_node_arena::PageListId, width: i32) -> BoxNode {
    BoxNode::new(BoxNodeFields {
        width: Scaled::from_raw(width),
        height: Scaled::from_raw(5),
        depth: Scaled::from_raw(3),
        shift: Scaled::from_raw(0),
        box_lr: BoxLr::Normal,
        glue_set: GlueSetRatio::ZERO,
        glue_sign: Sign::Normal,
        glue_order: Order::Normal,
        children,
    })
}
