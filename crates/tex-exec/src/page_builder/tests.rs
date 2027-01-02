use super::*;

use crate::cmd::FatalError;
use tex_state::env::banks::{DimenParam, GlueParam, IntParam};
use tex_state::glue::{GlueSpec, Order};
use tex_state::ids::FontId;
use tex_state::math::{
    FractionThickness, MathChoice, MathField, MathFraction, MathListNode, MathNoad, MathStyle,
    NoadClass, NoadKind,
};
use tex_state::node::{
    BoxNode, BoxNodeFields, Direction, DiscKind, KernKind, Sign, UnsetKind, UnsetNode,
    UnsetNodeFields, Whatsit,
};
use tex_state::page::{PageBreak, PageInteger};
use tex_state::scaled::GlueSetRatio;

fn s(raw: i32) -> Scaled {
    Scaled::from_raw(raw)
}

fn glue(
    _stores: &mut Universe,
    width: i32,
    stretch: i32,
    stretch_order: Order,
    shrink: i32,
    shrink_order: Order,
) -> GlueSpec {
    GlueSpec {
        width: s(width),
        stretch: s(stretch),
        stretch_order,
        shrink: s(shrink),
        shrink_order,
    }
}

fn params(stores: &mut Universe, goal: i32, max_depth: i32, top_skip: i32) {
    stores
        .assign_dimen_param(
            DimenParam::V_SIZE,
            s(goal),
            tex_state::AssignmentScope::Global,
        )
        .expect("parameter");
    stores
        .assign_dimen_param(
            DimenParam::MAX_DEPTH,
            s(max_depth),
            tex_state::AssignmentScope::Global,
        )
        .expect("parameter");
    let top = glue(stores, top_skip, 0, Order::Normal, 0, Order::Normal);
    let top = stores.allocate_glue(top).expect("glue");
    stores
        .assign_glue_parameter(
            GlueParam::TOP_SKIP,
            Some(top),
            tex_state::AssignmentScope::Global,
        )
        .expect("parameter");
}

fn freeze_page_specs(stores: &mut Universe, contents: PageContents) {
    let goal = stores.dimen_param(DimenParam::V_SIZE);
    let max_depth = stores.dimen_param(DimenParam::MAX_DEPTH);
    stores.page_mut().freeze_specs(contents, goal, max_depth);
}

fn rule(height: i32, depth: i32) -> Node {
    Node::Rule {
        width: Some(s(1)),
        height: Some(s(height)),
        depth: Some(s(depth)),
    }
}

fn boxed(stores: &mut Universe, height: i32, depth: i32, vertical: bool) -> Node {
    let children = stores.publish_page_nodes(Vec::new());
    let payload = BoxNode::new(BoxNodeFields {
        width: s(1),
        height: s(height),
        depth: s(depth),
        shift: s(0),
        box_lr: tex_state::node::BoxLr::Normal,
        glue_set: GlueSetRatio::ZERO,
        glue_sign: Sign::Normal,
        glue_order: Order::Normal,
        children,
    });
    if vertical {
        Node::VList(payload)
    } else {
        Node::HList(payload)
    }
}

fn ins(
    stores: &mut Universe,
    class: u16,
    size: i32,
    floating_penalty: i32,
    nodes: &[Node],
) -> Node {
    let content = stores.publish_page_nodes(nodes.to_vec());
    Node::Ins {
        class,
        size: s(size),
        split_top_skip: stores
            .glue_param(GlueParam::SPLIT_TOP_SKIP)
            .map_or(GlueSpec::ZERO, |id| stores.glue(id)),
        split_max_depth: Scaled::MAX_DIMEN,
        floating_penalty,
        content,
    }
}

fn ins_class(stores: &mut Universe, class: u16, count: i32, max: i32, skip: i32, stretch: i32) {
    stores
        .assign_count(class, count, tex_state::AssignmentScope::Global)
        .expect("count");
    stores
        .assign_dimension(class, s(max), tex_state::AssignmentScope::Global)
        .expect("dimension");
    let skip = glue(stores, skip, stretch, Order::Normal, 0, Order::Normal);
    let skip = stores.allocate_glue(skip).expect("glue");
    stores
        .assign_glue_register(class, Some(skip), tex_state::AssignmentScope::Global)
        .expect("register");
}

fn effects(stores: &tex_state::Universe) -> String {
    format!("{:?}", stores.world().effect_records())
}

#[test]
fn pdftex_page_top_discards_snapy_but_preserves_other_whatsits() {
    // pdftex.web §§1378-1379 extends the page builder's discardable top
    // material with `pdf_snapy_node` only. `\pdfsnaprefpoint` is the subtype
    // negative control, and saving_vdiscards must retain the discarded node.
    crate::test_harness::with_nonstop_universe(|universe| {
        let stores = &mut *universe;
        params(stores, 1_000, 0, 0);
        stores
            .assign_int_param(
                IntParam::SAVING_V_DISCARDS,
                1,
                tex_state::AssignmentScope::Global,
            )
            .expect("parameter");
        let snap_glue = GlueSpec {
            width: s(7),
            ..GlueSpec::ZERO
        };
        let snap = Node::Whatsit(Whatsit::PdfSnapY { glue: snap_glue });
        let reference = Node::Whatsit(Whatsit::PdfSnapRefPoint);
        let first_box = boxed(stores, 4, 0, false);
        stores.page_mut().push_contribution(snap.clone());
        stores.page_mut().push_contribution(reference.clone());
        stores.page_mut().push_contribution(first_box.clone());

        build_page_without_error_context(stores).expect("page-top snapping classification");

        let discards = stores.page_mut().take_page_discards();
        assert_eq!(
            stores
                .page_node_list(&discards)
                .expect("saved page discards remain live")
                .nodes()
                .first()
                .map(|node| node.to_owned()),
            Some(snap)
        );
        let current_page = stores.current_page_nodes().cloned().collect::<Vec<_>>();
        assert_eq!(
            current_page,
            [
                reference,
                Node::Glue {
                    origin: tex_state::node::GlueSpecOrigin::Owned,
                    spec: stores.glue(stores.glue_param(GlueParam::TOP_SKIP).expect("top skip")),
                    kind: GlueKind::TopSkip,
                    leader: None,
                },
                first_box,
            ]
        );
    });
}

#[test]
fn page_state_freezes_specs_and_tracks_sorted_insertion_records() {
    crate::test_harness::with_nonstop_universe(|universe| {
        let stores = &mut *universe;
        params(stores, 1_000, 17, 0);
        freeze_page_specs(stores, PageContents::InsertsOnly);
        assert_eq!(
            stores.page().dimension(PageDimension::Goal, false),
            s(1_000)
        );
        assert_eq!(stores.page().page_max_depth(), s(17));
        stores
            .assign_dimen_param(
                DimenParam::V_SIZE,
                s(2_000),
                tex_state::AssignmentScope::Global,
            )
            .expect("parameter");
        stores
            .assign_dimen_param(
                DimenParam::MAX_DEPTH,
                s(29),
                tex_state::AssignmentScope::Global,
            )
            .expect("parameter");
        assert_eq!(
            stores.page().dimension(PageDimension::Goal, false),
            s(1_000)
        );
        assert_eq!(stores.page().page_max_depth(), s(17));
        for class in [9, 3] {
            ins_class(stores, class, 1_000, 100, 0, 0);
            let node = ins(stores, class, 0, 0, &[]);
            prepare_insertion(
                stores,
                &mut DiagnosticEffects::new(),
                &node,
                &crate::diagnostics::ExecutionDiagnosticContext::default(),
            )
            .expect("white-box operation succeeds");
        }
        assert_eq!(
            stores
                .page()
                .page_insertions()
                .iter()
                .map(|insertion| insertion.class())
                .collect::<Vec<_>>(),
            [3, 9]
        );
    });
}

#[test]
fn page_builder_output_active_boundary_preserves_pending_contributions() {
    crate::test_harness::with_nonstop_universe(|universe| {
        let stores = &mut *universe;
        // TeX.web §§980--990: the frozen page specifications and all accumulated
        // quantities survive calls made while §989's output boundary is pending.
        params(stores, 1_000, 19, 0);
        freeze_page_specs(stores, PageContents::BoxThere);
        for (dimension, value) in [
            (PageDimension::Total, 101),
            (PageDimension::Stretch, 102),
            (PageDimension::FilStretch, 103),
            (PageDimension::FillStretch, 104),
            (PageDimension::FilllStretch, 105),
            (PageDimension::Shrink, 106),
            (PageDimension::Depth, 107),
        ] {
            stores.page_mut().set_dimension(dimension, s(value));
        }
        stores
            .page_mut()
            .set_integer(PageInteger::InsertPenalties, 11);
        stores.page_mut().record_best_break(0, s(23), 0);
        stores.page_mut().record_fire_up(0);
        stores.page_mut().push_contribution(Node::Penalty(17));
        stores.page_mut().push_contribution(rule(5, 2));
        build_page_without_error_context(stores).expect("white-box operation succeeds");
        assert_eq!(
            stores
                .page()
                .contribution()
                .iter()
                .cloned()
                .collect::<Vec<_>>(),
            [Node::Penalty(17), rule(5, 2)]
        );
        assert_eq!(stores.page().contents(), PageContents::BoxThere);
        assert_eq!(
            stores.page().dimension(PageDimension::Goal, false),
            s(1_000)
        );
        assert_eq!(stores.page().page_max_depth(), s(19));
        for (dimension, value) in [
            (PageDimension::Total, 101),
            (PageDimension::Stretch, 102),
            (PageDimension::FilStretch, 103),
            (PageDimension::FillStretch, 104),
            (PageDimension::FilllStretch, 105),
            (PageDimension::Shrink, 106),
            (PageDimension::Depth, 107),
        ] {
            assert_eq!(stores.page().dimension(dimension, false), s(value));
        }
        assert_eq!(stores.page().insert_penalties(), 11);
        assert_eq!(
            stores
                .page()
                .fire_up()
                .expect("white-box operation succeeds")
                .best_size(),
            s(23)
        );
    });
}

#[test]
fn new_current_page_resets_nodes_totals_depth_and_last_item_state() {
    crate::test_harness::with_nonstop_universe(|universe| {
        let stores = &mut *universe;
        params(stores, 1_000, 9, 0);
        freeze_page_specs(stores, PageContents::BoxThere);
        stores.page_mut().push_current_page(Node::Penalty(41));
        for d in [
            PageDimension::Total,
            PageDimension::Stretch,
            PageDimension::FilStretch,
            PageDimension::FillStretch,
            PageDimension::FilllStretch,
            PageDimension::Shrink,
            PageDimension::Depth,
        ] {
            stores.page_mut().set_dimension(d, s(7));
        }
        stores
            .page_mut()
            .set_integer(PageInteger::InsertPenalties, 12);
        stores.page_mut().update_last_from_node(&Node::Kern {
            amount: s(33),
            kind: KernKind::Explicit,
        });
        stores.page_mut().record_best_break(1, s(77), 4);
        stores.page_mut().record_fire_up(1);
        stores.page_mut().start_page_after_output();
        stores
            .page_mut()
            .freeze_specs(PageContents::Empty, Scaled::MAX_DIMEN, s(0));
        assert_eq!(stores.page().contents(), PageContents::Empty);
        assert_eq!(stores.page().current_page_len(), 0);
        assert_eq!(stores.page().page_max_depth(), s(0));
        assert_eq!(stores.page().insert_penalties(), 0);
        assert_eq!(stores.page().fire_up(), None);
        assert!(!stores.page().has_last_glue());
        assert_eq!(stores.page().last_penalty(), 0);
        assert_eq!(stores.page().last_kern(), s(0));
        assert_eq!(
            stores.page().dimension(PageDimension::Goal, false),
            Scaled::MAX_DIMEN
        );
        for d in [
            PageDimension::Total,
            PageDimension::Stretch,
            PageDimension::FilStretch,
            PageDimension::FillStretch,
            PageDimension::FilllStretch,
            PageDimension::Shrink,
            PageDimension::Depth,
        ] {
            assert_eq!(stores.page().dimension(d, false), s(0));
        }
    });
}

#[test]
fn output_page_reset_retains_totals_until_the_next_page_starts() {
    crate::test_harness::with_nonstop_universe(|universe| {
        let stores = &mut *universe;
        params(stores, 1_000, 9, 0);
        freeze_page_specs(stores, PageContents::BoxThere);
        stores.page_mut().push_current_page(Node::Penalty(41));
        stores.page_mut().set_dimension(PageDimension::Total, s(52));
        stores
            .page_mut()
            .set_dimension(PageDimension::Shrink, s(51));

        stores.page_mut().start_page_after_output();

        assert_eq!(stores.page().contents(), PageContents::Empty);
        assert_eq!(stores.page().current_page_len(), 0);
        assert_eq!(stores.page().dimension(PageDimension::Total, false), s(0));
        assert_eq!(stores.page().dimension(PageDimension::Shrink, false), s(0));
        assert_eq!(stores.page().dimension(PageDimension::Total, true), s(52));
        assert_eq!(stores.page().dimension(PageDimension::Shrink, true), s(51));

        freeze_page_specs(stores, PageContents::BoxThere);
        assert_eq!(stores.page().dimension(PageDimension::Total, false), s(0));
        assert_eq!(stores.page().dimension(PageDimension::Shrink, false), s(0));
        assert_eq!(stores.page().dimension(PageDimension::Total, true), s(0));
        assert_eq!(stores.page().dimension(PageDimension::Shrink, true), s(0));
    });
}

#[test]
fn box_error_and_ensure_vbox_recover_only_invalid_live_boxes() {
    crate::test_harness::with_nonstop_universe(|universe| {
        let stores = &mut *universe;
        assert_eq!(
            insertion_box_size(
                stores,
                &mut DiagnosticEffects::new(),
                4,
                &crate::diagnostics::ExecutionDiagnosticContext::default(),
            )
            .expect("white-box operation succeeds"),
            s(0)
        );
        let node = boxed(stores, 11, 3, true);
        let list = stores.publish_page_nodes(vec![node]);
        stores.assign_page_box(4, Some(list), tex_state::AssignmentScope::Local);
        assert_eq!(
            insertion_box_size(
                stores,
                &mut DiagnosticEffects::new(),
                4,
                &crate::diagnostics::ExecutionDiagnosticContext::default(),
            )
            .expect("white-box operation succeeds"),
            s(14)
        );
        assert!(stores.copy_box_to_page(4).is_some());
        let node = boxed(stores, 9, 2, false);
        let list = stores.publish_page_nodes(vec![node]);
        stores.assign_page_box(5, Some(list), tex_state::AssignmentScope::Local);
        assert_eq!(
            insertion_box_size(
                stores,
                &mut DiagnosticEffects::new(),
                5,
                &crate::diagnostics::ExecutionDiagnosticContext::default(),
            )
            .expect("white-box operation succeeds"),
            s(0)
        );
        assert!(stores.copy_box_to_page(5).is_none());
        assert!(effects(universe).contains("Insertions can only be added to a vbox"));
    });
}

#[test]
fn box_error_voids_the_register_without_creating_local_assignment_history() {
    fn install_box(stores: &mut Universe, register: u16, vertical: bool) {
        let node = boxed(stores, 9, 2, vertical);
        let list = stores.publish_page_nodes(vec![node]);
        stores.assign_page_box_global(register, list);
    }

    fn enable_restoration_trace(stores: &mut Universe) {
        for (parameter, value) in [
            (IntParam::TRACING_RESTORES, 1),
            (IntParam::NEWLINE_CHAR, 0),
            (IntParam::ESCAPE_CHAR, i32::from(b'\\')),
        ] {
            stores
                .assign_int_param(parameter, value, tex_state::AssignmentScope::Global)
                .expect("parameter");
        }
    }

    fn log_text(stores: &tex_state::Universe) -> String {
        let physical = stores
            .world()
            .effect_records()
            .iter()
            .filter_map(|effect| match effect {
                tex_state::EffectRecord::StreamWrite {
                    sink: tex_state::PrintSink::Log | tex_state::PrintSink::TerminalAndLog,
                    text,
                } => Some(text.as_str()),
                _ => None,
            })
            .collect::<String>();
        tex_state::print::without_line_breaks(&physical)
    }

    let register = 5;
    let recovered_effects = crate::test_harness::with_nonstop_universe(|universe| {
        let stores = &mut *universe;
        let mut diagnostic_effects = DiagnosticEffects::new();
        enable_restoration_trace(stores);
        install_box(stores, register, false);
        stores
            .begin_group(tex_state::GroupKind::Simple, 0)
            .expect("group");
        assert_eq!(
            insertion_box_size(
                stores,
                &mut DiagnosticEffects::new(),
                register,
                &crate::diagnostics::ExecutionDiagnosticContext::default(),
            )
            .expect("section 993 recovery is nonfatal"),
            s(0)
        );
        install_box(stores, register, true);
        let receipt = stores
            .end_group(tex_state::GroupKind::Simple)
            .expect("group");
        crate::assignments::tracing::trace_group_restorations(
            stores,
            &mut diagnostic_effects,
            &receipt,
        );
        assert!(stores.copy_box_to_page(register).is_some());
        universe
            .world_mut()
            .publish_diagnostic_effects(diagnostic_effects);
        log_text(universe)
    });
    assert!(
        !recovered_effects.contains("retaining \\box5="),
        "section 993 direct mutation must not create a restore record: {recovered_effects}"
    );

    // Negative control: the ordinary local assignment barrier must still
    // save and report the retained global value under TeX82 §§275/283.
    let assigned_effects = crate::test_harness::with_nonstop_universe(|universe| {
        let stores = &mut *universe;
        let mut diagnostic_effects = DiagnosticEffects::new();
        enable_restoration_trace(stores);
        install_box(stores, register, false);
        stores
            .begin_group(tex_state::GroupKind::Simple, 0)
            .expect("group");
        stores.assign_page_box(register, None, tex_state::AssignmentScope::Local);
        install_box(stores, register, true);
        let receipt = stores
            .end_group(tex_state::GroupKind::Simple)
            .expect("group");
        crate::assignments::tracing::trace_group_restorations(
            stores,
            &mut diagnostic_effects,
            &receipt,
        );
        universe
            .world_mut()
            .publish_diagnostic_effects(diagnostic_effects);
        log_text(universe)
    });
    assert!(
        assigned_effects.contains("retaining \\box5="),
        "ordinary assignments remain save-stack visible: {assigned_effects}"
    );
}

#[test]
fn outer_vertical_contribution_routes_every_node_kind_canonically() {
    crate::test_harness::with_nonstop_universe(|universe| {
        let stores = &mut *universe;
        params(stores, 10_000, 10, 10);
        stores
            .assign_int_param(
                IntParam::SAVING_V_DISCARDS,
                1,
                tex_state::AssignmentScope::Global,
            )
            .expect("parameter");
        let leading = glue(stores, 2, 0, Order::Normal, 0, Order::Normal);
        let mark = tex_state::node::NodeTokenKey::default();
        stores.page_mut().push_contribution(Node::Glue {
            origin: tex_state::node::GlueSpecOrigin::Owned,
            spec: leading,
            kind: GlueKind::Normal,
            leader: None,
        });
        stores.page_mut().push_contribution(Node::Kern {
            amount: s(3),
            kind: KernKind::Explicit,
        });
        stores.page_mut().push_contribution(Node::Penalty(4));
        stores.page_mut().push_contribution(Node::Mark {
            class: 2,
            tokens: mark,
        });
        stores.page_mut().push_contribution(rule(5, 1));
        stores
            .page_mut()
            .push_contribution(Node::Penalty(INF_PENALTY));
        build_page_without_error_context(stores).expect("white-box operation succeeds");
        assert_eq!(stores.page_mut().take_page_discards().len(), 3);
        let current_page = stores.current_page_nodes().cloned().collect::<Vec<_>>();
        assert!(matches!(current_page[0], Node::Mark { class: 2, .. }));
        assert!(matches!(
            current_page[1],
            Node::Glue {
                kind: GlueKind::TopSkip,
                ..
            }
        ));
        assert!(matches!(current_page[2], Node::Rule { .. }));
        assert_eq!(current_page[3], Node::Penalty(INF_PENALTY));
        assert!(stores.page().contribution().is_empty());
    });
}

#[test]
fn page_builder_rejects_impossible_contribution_nodes_with_page_confusion() {
    let empty = tex_state::page_node_arena::PageListId::empty();
    let impossible = [
        Node::Char {
            font: FontId::testing_new(0),
            ch: 'x',
            origin: tex_state::token::OriginId::UNKNOWN,
        },
        Node::Lig {
            font: FontId::testing_new(0),
            ch: 'x',
            orig: vec!['x'],
            origins: vec![tex_state::token::OriginId::UNKNOWN],
            left_hit: false,
            right_hit: false,
        },
        Node::Unset(UnsetNode::new(UnsetNodeFields {
            kind: UnsetKind::VBox,
            width: s(1),
            height: s(2),
            depth: s(3),
            span_count: 0,
            stretch: s(0),
            stretch_order: Order::Normal,
            shrink: s(0),
            shrink_order: Order::Normal,
            children: empty.clone(),
        })),
        Node::Disc {
            kind: DiscKind::Discretionary,
            pre: empty.clone(),
            post: empty.clone(),
            replace: empty.clone(),
            physical_replace_count: 0,
        },
        Node::MathOn(s(1)),
        Node::MathOff(s(1)),
        Node::Direction(Direction::BeginR),
        Node::MathNoad(MathNoad::new(
            NoadKind::Normal(NoadClass::Ord),
            MathField::Empty,
        )),
        Node::FractionNoad(MathFraction {
            numerator: empty.clone(),
            denominator: empty.clone(),
            thickness: FractionThickness::Default,
            left_delimiter: None,
            right_delimiter: None,
        }),
        Node::MathStyle(MathStyle::Text),
        Node::MathChoice(MathChoice {
            display: empty.clone(),
            text: empty.clone(),
            script: empty.clone(),
            script_script: empty.clone(),
        }),
        Node::MathList(MathListNode {
            display: false,
            content: empty.clone(),
        }),
        Node::Nonscript,
        Node::Adjust(tex_state::node::AdjustNode {
            content: empty,
            pre: false,
        }),
    ];

    for node in impossible {
        crate::test_harness::with_nonstop_universe(|universe| {
            let stores = &mut *universe;
            params(stores, 1_000, 17, 0);
            stores.page_mut().set_contents(PageContents::BoxThere);
            stores.page_mut().set_dimension(PageDimension::Total, s(23));
            stores.page_mut().set_dimension(PageDimension::Depth, s(5));
            stores.page_mut().push_current_page(Node::Penalty(41));
            stores.page_mut().update_last_from_node(&Node::Kern {
                amount: s(33),
                kind: KernKind::Explicit,
            });
            stores.page_mut().push_contribution(node.clone());

            let error = build_page_without_error_context(stores)
                .expect_err("impossible page node must be fatal");

            assert_eq!(error.as_fatal(), Some(FatalError::confusion("page")));
            assert_eq!(stores.page().contribution().len(), 1);
            assert_eq!(
                stores
                    .page()
                    .contribution_front()
                    .map(|view| view.to_owned()),
                Some(node)
            );
            assert_eq!(
                stores.current_page_nodes().cloned().collect::<Vec<_>>(),
                [Node::Penalty(41)]
            );
            assert_eq!(stores.page().contents(), PageContents::BoxThere);
            assert_eq!(stores.page().dimension(PageDimension::Total, false), s(23));
            assert_eq!(stores.page().dimension(PageDimension::Depth, false), s(5));
            assert_eq!(stores.page().last_kern(), s(33));
        });
    }
}

#[test]
fn page_topskip_totals_depth_and_terminal_kern_boundaries_match_tex82() {
    crate::test_harness::with_nonstop_universe(|universe| {
        let stores = &mut *universe;
        params(stores, 10_000, 3, 10);
        stores.page_mut().push_contribution(rule(5, 4));
        stores.page_mut().push_contribution(Node::Kern {
            amount: s(2),
            kind: KernKind::Explicit,
        });
        build_page_without_error_context(stores).expect("white-box operation succeeds");
        assert_eq!(stores.page().dimension(PageDimension::Total, false), s(11));
        assert_eq!(stores.page().dimension(PageDimension::Depth, false), s(3));
        assert!(matches!(
            stores.page().contribution_front(),
            Some(tex_state::NodeView::Kern { .. })
        ));
        stores
            .page_mut()
            .push_contribution(Node::Penalty(INF_PENALTY));
        build_page_without_error_context(stores).expect("white-box operation succeeds");
        assert_eq!(stores.page().dimension(PageDimension::Total, false), s(16));
        assert_eq!(stores.page().dimension(PageDimension::Depth, false), s(0));
        assert!(stores.page().contribution().is_empty());
    });
}

#[test]
fn page_contribution_last_items_and_max_depth_matrix() {
    // TeX.web §§994--1004: each contribution refreshes the last-item
    // enquiries, while §1004 corrects the preceding depth immediately before
    // the next node is linked to the current page.
    crate::test_harness::with_nonstop_universe(|universe| {
        let stores = &mut *universe;
        params(stores, 10_000, 3, 0);

        stores.page_mut().push_contribution(rule(5, 7));
        build_page_without_error_context(stores).expect("box contribution succeeds");
        assert!(!stores.page().has_last_glue());
        assert_eq!(stores.page().last_penalty(), 0);
        assert_eq!(stores.page().last_kern(), s(0));
        assert_eq!(stores.page().dimension(PageDimension::Total, false), s(9));
        assert_eq!(stores.page().dimension(PageDimension::Depth, false), s(3));

        let zero_glue = glue(stores, 0, 0, Order::Normal, 0, Order::Normal);
        stores.page_mut().push_contribution(Node::Glue {
            origin: tex_state::node::GlueSpecOrigin::Owned,
            spec: zero_glue,
            kind: GlueKind::Normal,
            leader: None,
        });
        build_page_without_error_context(stores).expect("glue contribution succeeds");
        assert!(stores.page().has_last_glue());
        assert_eq!(stores.page().last_skip(), Some(GlueSpec::ZERO));
        assert_eq!(stores.page().dimension(PageDimension::Total, false), s(12));
        assert_eq!(stores.page().dimension(PageDimension::Depth, false), s(0));

        stores.page_mut().push_contribution(Node::Kern {
            amount: s(11),
            kind: KernKind::Explicit,
        });
        build_page_without_error_context(stores).expect("terminal kern remains pending");
        assert_eq!(stores.page().last_kern(), s(11));
        assert_eq!(stores.page().current_page_len(), 3);
        assert!(matches!(
            stores.page().contribution_front(),
            Some(tex_state::NodeView::Kern { .. })
        ));

        stores.page_mut().push_contribution(Node::Penalty(23));
        build_page_without_error_context(stores).expect("kern and penalty contributions succeed");
        assert!(!stores.page().has_last_glue());
        assert_eq!(stores.page().last_penalty(), 23);
        assert_eq!(stores.page().last_kern(), s(0));
        assert_eq!(stores.page().dimension(PageDimension::Total, false), s(23));

        let mark = tex_state::node::NodeTokenKey::default();
        stores.page_mut().push_contribution(Node::Mark {
            class: 4,
            tokens: mark,
        });
        build_page_without_error_context(stores).expect("mark contribution succeeds");
        assert!(!stores.page().has_last_glue());
        assert_eq!(stores.page().last_penalty(), 0);
        assert_eq!(stores.page().last_kern(), s(0));
    });
}

#[test]
fn page_infinite_shrink_recovery_normalizes_only_the_offending_glue() {
    // TeX82 §§1004--1006 test the first glue as a legal breakpoint and
    // display its page cost before updating its measurements diagnoses the
    // glue's infinite shrink. The operation-local trace must be published
    // before the synchronous error dialogue without changing either event.
    crate::test_harness::with_nonstop_universe(|universe| {
        let stores = &mut *universe;
        params(stores, 10_000, 10, 0);
        stores
            .assign_int_param(
                IntParam::TRACING_PAGES,
                1,
                tex_state::AssignmentScope::Global,
            )
            .expect("parameter");
        stores.page_mut().push_contribution(rule(1, 0));
        let bad = glue(stores, 2, 0, Order::Normal, 5, Order::Fil);
        let good = glue(stores, 3, 0, Order::Normal, 7, Order::Normal);
        stores.page_mut().push_contribution(Node::Glue {
            origin: tex_state::node::GlueSpecOrigin::Owned,
            spec: bad,
            kind: GlueKind::Normal,
            leader: None,
        });
        stores.page_mut().push_contribution(Node::Glue {
            origin: tex_state::node::GlueSpecOrigin::Owned,
            spec: good,
            kind: GlueKind::Normal,
            leader: None,
        });
        reset_page_context_render_measurement();
        build_page_with_error_context(
            stores,
            &mut tex_state::diagnostic::DiagnosticEffects::new(),
            "l.27 published page continuation",
        )
        .expect("white-box operation succeeds");
        assert_eq!(
            page_context_render_measurement(),
            PageContextRenderMeasurement {
                renders: 1,
                owned_allocations: 1,
                owned_bytes: "l.27 published page continuation".len(),
            },
            "the owned context is materialized exactly at the diagnostic branch"
        );
        let specs = stores
            .current_page_nodes()
            .filter_map(|node| match node {
                tex_state::NodeView::Glue {
                    spec,
                    kind: GlueKind::Normal,
                    ..
                } => Some(spec),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(specs.len(), 2);
        assert_eq!(
            (specs[0].shrink_order, specs[0].shrink),
            (Order::Normal, s(5))
        );
        assert_eq!(
            (specs[1].shrink_order, specs[1].shrink),
            (Order::Normal, s(7))
        );
        assert_eq!(stores.page().dimension(PageDimension::Shrink, false), s(12));
        let output = universe
            .world()
            .effect_records()
            .iter()
            .filter_map(|effect| match effect {
                tex_state::EffectRecord::StreamWrite {
                    sink: tex_state::PrintSink::Log | tex_state::PrintSink::TerminalAndLog,
                    text,
                } => Some(text.as_str()),
                _ => None,
            })
            .collect::<String>();
        let output = tex_state::print::without_line_breaks(&output);
        let page_cost = output.find("% t=").expect("page-break cost trace");
        let infinite_shrink = output
            .find("Infinite glue shrinkage found on current page")
            .expect("page infinite-shrink error");
        assert!(page_cost < infinite_shrink, "{output}");
        assert!(
            output.contains("l.27 published page continuation"),
            "{output}"
        );
    });
}

#[test]
fn page_break_badness_cost_and_equal_champion_boundaries_match_tex82() {
    // TeX82 §§1005--1007 compute cost 100 from this underfull page and
    // replace the champion on an equal cost, leaving the least cost at 100.
    crate::test_harness::with_nonstop_universe(|universe| {
        let stores = &mut *universe;
        stores.page_mut().set_contents(PageContents::BoxThere);
        stores.page_mut().set_dimension(PageDimension::Goal, s(100));
        stores
            .page_mut()
            .set_dimension(PageDimension::Stretch, s(100));
        assert_eq!(
            page_badness(stores).expect("white-box operation succeeds"),
            100
        );
        check_break(stores, &mut DiagnosticEffects::new(), 0)
            .expect("white-box operation succeeds");
        assert_eq!(stores.page().least_page_cost(), 100);
        let len = stores.page().current_page_len();
        stores.page_mut().record_fire_up(len);
        assert_eq!(
            stores
                .page()
                .fire_up()
                .expect("the first breakpoint becomes champion")
                .best_break(),
            PageBreak::new(0)
        );
        stores.page_mut().push_current_page(Node::Penalty(1));
        check_break(stores, &mut DiagnosticEffects::new(), 0)
            .expect("white-box operation succeeds");
        assert_eq!(stores.page().least_page_cost(), 100);
        let len = stores.page().current_page_len();
        stores.page_mut().record_fire_up(len);
        assert_eq!(
            stores
                .page()
                .fire_up()
                .expect("the equal-cost breakpoint becomes champion")
                .best_break(),
            PageBreak::new(1)
        );
        stores
            .page_mut()
            .set_dimension(PageDimension::FilStretch, s(1));
        assert_eq!(
            page_badness(stores).expect("white-box operation succeeds"),
            0
        );
        stores
            .page_mut()
            .set_dimension(PageDimension::FilStretch, s(0));
        stores
            .page_mut()
            .set_dimension(PageDimension::Total, s(110));
        stores
            .page_mut()
            .set_dimension(PageDimension::Shrink, s(10));
        assert_eq!(
            page_badness(stores).expect("white-box operation succeeds"),
            100
        );
    });
}

#[test]
fn page_break_higher_cost_preserves_the_champion() {
    // Negative control for TeX82 §§1005--1007: changing only the second
    // candidate's penalty makes its cost 101, so it must not replace the
    // cost-100 champion selected at the preceding breakpoint.
    crate::test_harness::with_nonstop_universe(|universe| {
        let stores = &mut *universe;
        stores.page_mut().set_contents(PageContents::BoxThere);
        stores.page_mut().set_dimension(PageDimension::Goal, s(100));
        stores
            .page_mut()
            .set_dimension(PageDimension::Stretch, s(100));

        check_break(stores, &mut DiagnosticEffects::new(), 0)
            .expect("the cost-100 candidate succeeds");
        stores.page_mut().push_current_page(Node::Penalty(1));
        check_break(stores, &mut DiagnosticEffects::new(), 1)
            .expect("the cost-101 candidate succeeds");

        assert_eq!(stores.page().least_page_cost(), 100);
        let len = stores.page().current_page_len();
        stores.page_mut().record_fire_up(len);
        let fire_up = stores
            .page()
            .fire_up()
            .expect("the selected champion can be observed");
        assert_eq!(fire_up.best_break(), PageBreak::new(0));
        assert_eq!(fire_up.best_size(), s(100));
        assert_eq!(fire_up.trigger(), PageBreak::new(1));
    });
}

#[test]
fn page_break_eject_and_awful_cost_paths_fire_the_selected_champion() {
    crate::test_harness::with_nonstop_universe(|universe| {
        let forced = &mut *universe;
        forced.page_mut().set_contents(PageContents::BoxThere);
        forced.page_mut().set_dimension(PageDimension::Goal, s(10));
        forced.page_mut().set_dimension(PageDimension::Total, s(10));
        check_break(forced, &mut DiagnosticEffects::new(), EJECT_PENALTY)
            .expect("white-box operation succeeds");
        assert_eq!(forced.page().least_page_cost(), EJECT_PENALTY);
        assert_eq!(
            forced
                .page()
                .fire_up()
                .expect("white-box operation succeeds")
                .best_break(),
            PageBreak::new(0)
        );
    });
    crate::test_harness::with_nonstop_universe(|universe| {
        let awful = &mut *universe;
        awful.page_mut().set_contents(PageContents::BoxThere);
        awful.page_mut().set_dimension(PageDimension::Goal, s(10));
        awful.page_mut().set_dimension(PageDimension::Total, s(11));
        check_break(awful, &mut DiagnosticEffects::new(), 0).expect("white-box operation succeeds");
        assert_eq!(awful.page().least_page_cost(), AWFUL_BAD);
        assert_eq!(
            awful
                .page()
                .fire_up()
                .expect("white-box operation succeeds")
                .best_break(),
            PageBreak::new(0)
        );
    });

    crate::test_harness::with_nonstop_universe(|universe| {
        let insertion_overflow = &mut *universe;
        insertion_overflow
            .page_mut()
            .set_contents(PageContents::BoxThere);
        insertion_overflow
            .page_mut()
            .set_dimension(PageDimension::Goal, s(10));
        insertion_overflow
            .page_mut()
            .set_dimension(PageDimension::Total, s(10));
        insertion_overflow
            .page_mut()
            .set_integer(PageInteger::InsertPenalties, INF_PENALTY);
        check_break(insertion_overflow, &mut DiagnosticEffects::new(), 0)
            .expect("white-box operation succeeds");
        assert_eq!(insertion_overflow.page().least_page_cost(), AWFUL_BAD);
        assert!(insertion_overflow.page().fire_up().is_some());
    });

    crate::test_harness::with_nonstop_universe(|universe| {
        let prohibited = &mut *universe;
        prohibited.page_mut().set_contents(PageContents::BoxThere);
        prohibited
            .page_mut()
            .set_dimension(PageDimension::Goal, s(10));
        prohibited
            .page_mut()
            .set_dimension(PageDimension::Total, s(10));
        check_break(prohibited, &mut DiagnosticEffects::new(), INF_PENALTY)
            .expect("white-box operation succeeds");
        assert_eq!(prohibited.page().fire_up(), None);
    });
}

#[test]
fn page_insertion_class_order_scaling_skip_and_fit_match_tex82() {
    crate::test_harness::with_nonstop_universe(|universe| {
        let stores = &mut *universe;
        params(stores, 100_000, 0, 0);
        freeze_page_specs(stores, PageContents::InsertsOnly);
        ins_class(stores, 9, 500, 100_000, 10, 3);
        ins_class(stores, 3, 1_000, 100_000, 4, 3);
        let nine = ins(stores, 9, 20_000, 0, &[]);
        prepare_insertion(
            stores,
            &mut DiagnosticEffects::new(),
            &nine,
            &crate::diagnostics::ExecutionDiagnosticContext::default(),
        )
        .expect("white-box operation succeeds");
        let three = ins(stores, 3, 8_000, 0, &[]);
        prepare_insertion(
            stores,
            &mut DiagnosticEffects::new(),
            &three,
            &crate::diagnostics::ExecutionDiagnosticContext::default(),
        )
        .expect("white-box operation succeeds");
        let records = stores.page().page_insertions().to_vec();
        assert_eq!(
            records.iter().map(PageInsertion::class).collect::<Vec<_>>(),
            [3, 9]
        );
        assert_eq!(
            (records[0].height(), records[1].height()),
            (s(8_000), s(20_000))
        );
        assert_eq!(
            stores.page().dimension(PageDimension::Goal, false),
            s(81_986)
        );
        assert_eq!(stores.page().dimension(PageDimension::Stretch, false), s(6));
    });
}

#[test]
fn page_insertion_split_float_penalty_and_invalid_box_recovery_match_tex82() {
    crate::test_harness::with_nonstop_universe(|universe| {
        let stores = &mut *universe;
        params(stores, 1_000, 0, 0);
        freeze_page_specs(stores, PageContents::InsertsOnly);
        ins_class(stores, 7, 1_000, 5, 0, 0);
        let split = ins(stores, 7, 10, 17, &[rule(10, 0), Node::Penalty(51)]);
        prepare_insertion(
            stores,
            &mut DiagnosticEffects::new(),
            &split,
            &crate::diagnostics::ExecutionDiagnosticContext::default(),
        )
        .expect("white-box operation succeeds");
        assert!(matches!(
            stores
                .page()
                .page_insertion(7)
                .expect("white-box operation succeeds")
                .status(),
            PageInsertionStatus::SplitUp { .. }
        ));
        let before = stores.page().insert_penalties();
        prepare_insertion(
            stores,
            &mut DiagnosticEffects::new(),
            &split,
            &crate::diagnostics::ExecutionDiagnosticContext::default(),
        )
        .expect("white-box operation succeeds");
        assert_eq!(stores.page().insert_penalties(), before + 17);
        ins_class(stores, 8, 1_000, 100, 0, 0);
        let hbox = boxed(stores, 4, 2, false);
        let list = stores.publish_page_nodes(vec![hbox]);
        stores.assign_page_box(8, Some(list), tex_state::AssignmentScope::Local);
        let invalid = ins(stores, 8, 0, 0, &[]);
        prepare_insertion(
            stores,
            &mut DiagnosticEffects::new(),
            &invalid,
            &crate::diagnostics::ExecutionDiagnosticContext::default(),
        )
        .expect("white-box operation succeeds");
        assert!(stores.copy_box_to_page(8).is_none());
        assert!(effects(universe).contains("Insertions can only be added to a vbox"));
    });
}

#[test]
fn page_insertion_split_tracing_reports_class_height_and_penalty() {
    crate::test_harness::with_nonstop_universe(|universe| {
        let stores = &mut *universe;
        let mut diagnostic_effects = DiagnosticEffects::new();
        params(stores, 5, 0, 0);
        stores
            .assign_int_param(
                IntParam::TRACING_PAGES,
                1,
                tex_state::AssignmentScope::Global,
            )
            .expect("parameter");
        freeze_page_specs(stores, PageContents::InsertsOnly);
        ins_class(stores, 7, 1_000, 20, 0, 0);
        let split = ins(stores, 7, 10, 0, &[rule(10, 0), Node::Penalty(51)]);

        prepare_insertion(
            stores,
            &mut diagnostic_effects,
            &split,
            &crate::diagnostics::ExecutionDiagnosticContext::default(),
        )
        .expect("traced insertion split succeeds");
        universe
            .world_mut()
            .publish_diagnostic_effects(diagnostic_effects);
        let trace = effects(universe);
        for operand in ["% split", "7", "0.00008", "0.00015", " p=", "51"] {
            assert!(trace.contains(operand), "missing {operand:?} from {trace}");
        }
    });
}

#[test]
fn page_insertion_count_capacity_and_null_split_matrix() {
    // TeX.web §§1008--1011: a class's correction glue is charged once, every
    // repeated insertion is count-scaled, equality fits both the page and the
    // class capacity, and a null split contributes the eject penalty.
    crate::test_harness::with_nonstop_universe(|universe| {
        let repeated = &mut *universe;
        params(repeated, 100_000, 0, 0);
        freeze_page_specs(repeated, PageContents::InsertsOnly);
        ins_class(repeated, 2, 500, 40_000, 7_000, 3_000);
        let first = ins(repeated, 2, 10_000, 0, &[]);
        prepare_insertion(
            repeated,
            &mut DiagnosticEffects::new(),
            &first,
            &crate::diagnostics::ExecutionDiagnosticContext::default(),
        )
        .expect("first insertion fits");
        let second = ins(repeated, 2, 20_000, 0, &[]);
        prepare_insertion(
            repeated,
            &mut DiagnosticEffects::new(),
            &second,
            &crate::diagnostics::ExecutionDiagnosticContext::default(),
        )
        .expect("repeated insertion fits");
        let record = repeated
            .page()
            .page_insertion(2)
            .expect("class record is present");
        assert_eq!(record.height(), s(30_000));
        assert_eq!(record.last_ins_index(), Some(0));
        assert_eq!(
            repeated.page().dimension(PageDimension::Goal, false),
            s(78_000)
        );
        assert_eq!(
            repeated.page().dimension(PageDimension::Stretch, false),
            s(3_000)
        );
    });

    crate::test_harness::with_nonstop_universe(|universe| {
        let exact = &mut *universe;
        params(exact, 10, 0, 0);
        freeze_page_specs(exact, PageContents::InsertsOnly);
        ins_class(exact, 3, 1_000, 10, 0, 0);
        let at_capacity = ins(exact, 3, 10, 0, &[]);
        prepare_insertion(
            exact,
            &mut DiagnosticEffects::new(),
            &at_capacity,
            &crate::diagnostics::ExecutionDiagnosticContext::default(),
        )
        .expect("capacity equality fits");
        assert_eq!(exact.page().dimension(PageDimension::Goal, false), s(0));
        assert_eq!(
            exact.page().page_insertion(3).map(|record| record.height()),
            Some(s(10))
        );
        assert_eq!(
            exact
                .page()
                .page_insertion(3)
                .expect("class record")
                .status(),
            PageInsertionStatus::Inserting
        );
    });

    crate::test_harness::with_nonstop_universe(|universe| {
        let null_split = &mut *universe;
        params(null_split, 0, 0, 0);
        freeze_page_specs(null_split, PageContents::InsertsOnly);
        ins_class(null_split, 5, 1_000, 20, 0, 0);
        let unsplittable = ins(null_split, 5, 9, 37, &[rule(9, 0)]);
        prepare_insertion(
            null_split,
            &mut DiagnosticEffects::new(),
            &unsplittable,
            &crate::diagnostics::ExecutionDiagnosticContext::default(),
        )
        .expect("null split is recorded");
        assert_eq!(
            null_split
                .page()
                .page_insertion(5)
                .map(|record| record.height()),
            Some(s(9))
        );
        assert_eq!(null_split.page().insert_penalties(), EJECT_PENALTY);
        assert!(matches!(
            null_split
                .page()
                .page_insertion(5)
                .expect("class record")
                .status(),
            PageInsertionStatus::SplitUp {
                broken_at: None,
                ..
            }
        ));

        prepare_insertion(
            null_split,
            &mut DiagnosticEffects::new(),
            &unsplittable,
            &crate::diagnostics::ExecutionDiagnosticContext::default(),
        )
        .expect("later insertion in split class is held over");
        assert_eq!(null_split.page().insert_penalties(), EJECT_PENALTY + 37);
    });
}
