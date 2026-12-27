use super::*;

fn test_line_break_params(width: i32) -> LineBreakParams {
    LineBreakParams {
        pretolerance: 10_000,
        tolerance: 10_000,
        line_penalty: 0,
        hyphen_penalty: 0,
        ex_hyphen_penalty: 0,
        adj_demerits: 0,
        double_hyphen_demerits: 0,
        final_hyphen_demerits: 0,
        emergency_stretch: Scaled::from_raw(0),
        looseness: 0,
        last_line_fit: 0,
        pdf_adjust_spacing: 0,
        expansion_steps: None,
        pdf_protrude_chars: 0,
        left_skip: GlueSpec::ZERO,
        right_skip: GlueSpec::ZERO,
        par_fill_skip: GlueSpec::ZERO,
        shape: LineShape::natural(Scaled::from_raw(width)),
    }
}

fn test_post_line_break_params(width: i32) -> PostLineBreakParams {
    PostLineBreakParams {
        empty_list: tex_state::page_node_arena::PageListId::empty(),
        left_skip: GlueSpec::ZERO,
        right_skip: GlueSpec::ZERO,
        interline_penalty: 0,
        club_penalty: 0,
        widow_penalties: tex_typeset::linebreak::WidowPenalties {
            selector: tex_typeset::linebreak::WidowPenaltySelector::Ordinary,
            ordinary: tex_typeset::linebreak::PenaltySequence {
                fallback: 0,
                values: Vec::new(),
            },
            display: tex_typeset::linebreak::PenaltySequence {
                fallback: 0,
                values: Vec::new(),
            },
        },
        broken_penalty: 0,
        prev_graf: 0,
        interline_penalties: Vec::new(),
        club_penalties: Vec::new(),
        shape: LineShape::natural(Scaled::from_raw(width)),
    }
}

fn normalize_test_paragraph<G>(
    stores: &mut CommandContext<'_, G>,
    source: tex_state::page_node_arena::PageListId,
) -> tex_state::page_node_arena::PageListId {
    let mut params = snapshot_paragraph_params(&ModeNest::new(), stores);
    let mut effects = DiagnosticEffects::new();
    normalize_paragraph_infinite_shrink(
        stores,
        &mut params,
        source,
        false,
        &crate::pack_report::ExecutionDiagnosticContext::source_free(""),
        &mut effects,
    )
    .expect("paragraph glue normalization succeeds")
}

#[test]
fn production_post_line_discards_an_explicit_kern_chosen_as_a_break() {
    // TeX82 §§822/866 chooses the breakpoint before an explicit kern and
    // discards both that kern and the following glue during post-line breakup.
    crate::test_harness::with_nonstop_plain_universe(|universe| {
        let mut stores = universe.command_context().expect("test state is admitted");
        let rule = || Node::Rule {
            width: Some(Scaled::from_raw(10)),
            height: Some(Scaled::from_raw(1)),
            depth: Some(Scaled::from_raw(0)),
        };
        let source = stores.publish_page_nodes(vec![
            rule(),
            Node::Kern {
                amount: Scaled::from_raw(5),
                kind: KernKind::Explicit,
            },
            Node::Glue {
                origin: tex_state::node::GlueSpecOrigin::Owned,
                spec: GlueSpec::ZERO,
                kind: GlueKind::Normal,
                leader: None,
            },
            rule(),
        ]);
        let line_params = test_line_break_params(10);
        let source_len = source.len();
        let tape = ParagraphTape::analyze_arena_id(
            &crate::typeset_context::TypesetContext::new(&stores),
            source,
            &line_params,
        );
        let mut materializer = ArenaPostLineMaterializer::new(
            tape,
            vec![
                tex_typeset::linebreak::BreakDecision {
                    position: 2,
                    penalty: 0,
                    hyphenated: false,
                },
                tex_typeset::linebreak::BreakDecision {
                    position: source_len,
                    penalty: -10_000,
                    hyphenated: false,
                },
            ],
            test_post_line_break_params(10),
        );

        let first = materializer
            .materialize_next(&mut stores)
            .expect("the first line materializes");
        let first_nodes = stores
            .page_node_list(&first.nodes)
            .expect("the first line remains live")
            .nodes()
            .iter()
            .cloned()
            .collect::<Vec<_>>();
        assert!(matches!(
            first_nodes.as_slice(),
            [
                Node::Rule { .. },
                Node::Glue {
                    kind: GlueKind::RightSkip,
                    ..
                }
            ]
        ));

        let second = materializer
            .materialize_next(&mut stores)
            .expect("the second line materializes");
        let second_nodes = stores
            .page_node_list(&second.nodes)
            .expect("the second line remains live")
            .nodes()
            .iter()
            .cloned()
            .collect::<Vec<_>>();
        assert!(matches!(
            second_nodes.as_slice(),
            [
                Node::Rule { .. },
                Node::Glue {
                    kind: GlueKind::RightSkip,
                    ..
                }
            ]
        ));
        assert!(materializer.materialize_next(&mut stores).is_none());
    });
}

#[test]
fn final_font_expansion_includes_the_preceding_margin_kern_width() {
    // pdftex.web §1061 inserts marginal kerns before §822's final
    // `hpack(..., cal_expand_ratio)`, so their negative width participates in
    // the ratio that §823 uses to select expanded fonts.
    crate::test_harness::with_nonstop_plain_universe(|universe| {
        let mut stores = universe.command_context().expect("test state is admitted");
        let mut characters = vec![None; 256];
        for code in *b"A." {
            characters[usize::from(code)] = Some(tex_fonts::CharMetrics {
                width: Scaled::from_raw(1_000),
                height: Scaled::from_raw(0),
                depth: Scaled::from_raw(0),
                italic_correction: Scaled::from_raw(0),
                tag: tex_fonts::metrics::CharTag::None,
            });
        }
        let mut parameters = vec![Scaled::from_raw(0); 7];
        parameters[5] = Scaled::from_raw(1_000);
        let font = stores.intern_font(tex_fonts::LoadedFont::new(
            "post-line-expansion",
            "post-line-expansion.tfm",
            [17; 8],
            0,
            Scaled::from_raw(1_000),
            Scaled::from_raw(1_000),
            parameters,
            tex_fonts::FontMetrics::new(characters, Vec::new(), None, None, Vec::new()),
        ));
        stores
            .configure_font_expansion(
                font,
                tex_state::font::FontExpansion {
                    stretch: 20,
                    shrink: 20,
                    step: 1,
                    auto_expand: true,
                },
            )
            .expect("font expansion configuration is valid");
        for code in *b"A." {
            stores.set_pdf_font_code(PdfFontCode::Ef, font, code, 1_000);
        }
        stores.set_pdf_font_code(PdfFontCode::Rp, font, b'.', 100);

        let mut source_nodes = vec![
            Node::Char {
                font,
                ch: 'A',
                origin: tex_state::token::OriginId::UNKNOWN,
            };
            99
        ];
        source_nodes.push(Node::Char {
            font,
            ch: '.',
            origin: tex_state::token::OriginId::UNKNOWN,
        });
        let source = stores.publish_page_nodes(source_nodes);
        let target = Scaled::from_raw(100_108);

        let without_protrusion =
            materialize_pdf_line_list(&mut stores, source.clone(), 0, target, true, false)
                .expect("ordinary expansion materializes");
        let without_font = match stores
            .page_node_list(&without_protrusion)
            .expect("ordinary expanded line remains live")
            .nodes()
            .get(0)
            .expect("ordinary expanded line has a first glyph")
        {
            tex_state::NodeView::Char { font, .. } => font,
            node => panic!("expected a character, got {node:?}"),
        };
        assert!(matches!(
            stores.font_construction(without_font),
            tex_fonts::FontConstruction::Expanded { ratio: 1, .. }
        ));

        let protruded = materialize_pdf_line_list(&mut stores, source, 0, target, true, true)
            .expect("protruded expansion materializes");
        let protruded_nodes = stores
            .page_node_list(&protruded)
            .expect("protruded expanded line remains live")
            .nodes()
            .iter()
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(protruded_nodes.len(), 101);
        for node in protruded_nodes {
            let expanded = match node {
                Node::Char { font, .. } | Node::MarginKern { font, .. } => font,
                node => panic!("expected character or margin kern, got {node:?}"),
            };
            assert!(matches!(
                stores.font_construction(expanded),
                tex_fonts::FontConstruction::Expanded { ratio: 2, .. }
            ));
        }
    });
}

#[test]
fn paragraph_glue_normalization_rewrites_infinite_shrink_without_mutating_source() {
    const VALUES: usize = 4_096;
    const OFFENDING_STEP: usize = 257;

    crate::test_harness::with_nonstop_plain_universe(|universe| {
        let mut stores = universe.command_context().expect("test state is admitted");
        let infinite = GlueSpec {
            shrink: Scaled::from_raw(1),
            shrink_order: Order::Fil,
            ..GlueSpec::ZERO
        };
        let source_nodes = (0..VALUES)
            .map(|index| {
                if index.is_multiple_of(OFFENDING_STEP) {
                    Node::Glue {
                        origin: tex_state::node::GlueSpecOrigin::Owned,
                        spec: infinite,
                        kind: GlueKind::Normal,
                        leader: None,
                    }
                } else {
                    Node::Penalty(index as i32)
                }
            })
            .collect::<Vec<_>>();
        let source = stores.publish_page_nodes(source_nodes.clone());
        let output = normalize_test_paragraph(&mut stores, source.clone());
        let normalized = stores
            .page_node_list(&output)
            .expect("normalized paragraph remains live")
            .nodes()
            .iter()
            .cloned()
            .collect::<Vec<_>>();

        assert_eq!(normalized.len(), VALUES);
        for (index, (before, after)) in source_nodes.iter().zip(&normalized).enumerate() {
            match (before, after) {
                (Node::Glue { spec: old, .. }, Node::Glue { spec: new, .. })
                    if index.is_multiple_of(OFFENDING_STEP) =>
                {
                    assert_eq!(old.shrink_order, Order::Fil);
                    assert_eq!(new.shrink_order, Order::Normal);
                    assert_eq!(new.shrink, old.shrink);
                }
                _ => assert_eq!(before, after),
            }
        }
        assert_eq!(
            stores
                .page_node_list(&source)
                .expect("source remains live")
                .nodes()
                .iter()
                .cloned()
                .collect::<Vec<_>>(),
            source_nodes,
            "output appends never mutate the admitted source"
        );
    });
}
