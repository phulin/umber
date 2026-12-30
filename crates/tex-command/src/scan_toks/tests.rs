use tex_state::env::AssignmentScope;
use tex_state::meaning::{ExpandablePrimitive, Meaning, MeaningFlags, MeaningWord};
use tex_state::token::{Catcode, Token, TokenWord};

use super::{ScanToksMode, reset_runaway_render_count, runaway_render_count};
use crate::{CommandHostCapabilities, CommandSemanticDiagnostic, CommandState, DeliveryStatus};

fn token(ch: char, cat: Catcode) -> Token {
    Token::Char { ch, cat }
}

#[test]
fn case_shift_empty_and_nested_groups_replay_the_final_span_directly() {
    crate::test_harness::with_universe(|universe| {
        let mut command = CommandState::default();
        crate::test_harness::push(
            &mut command,
            [
                token('{', Catcode::BeginGroup),
                token('}', Catcode::EndGroup),
                token('{', Catcode::BeginGroup),
                token('{', Catcode::BeginGroup),
                token('a', Catcode::Letter),
                token('}', Catcode::EndGroup),
                token('b', Catcode::Letter),
                token('}', Catcode::EndGroup),
            ],
        );
        let mut capabilities = CommandHostCapabilities::default();
        let mut fuel = crate::CommandFuelLedger::default();
        let mut diagnostic_effects = tex_state::diagnostic::DiagnosticEffects::new();
        let mut context = universe.command_context().expect("command context");
        let mut processor = crate::test_harness::processor(
            &mut command,
            &mut context,
            &mut capabilities,
            &mut fuel,
            &mut diagnostic_effects,
        );

        processor.shift_case(true).expect("empty case shift");
        processor.shift_case(true).expect("nested case shift");
        let mut shifted = Vec::new();
        for _ in 0..4 {
            shifted.push(
                crate::test_harness::expect_token_command(&mut processor)
                    .spelling()
                    .semantic_token(),
            );
        }
        assert_eq!(
            shifted,
            [
                token('{', Catcode::BeginGroup),
                token('A', Catcode::Letter),
                token('}', Catcode::EndGroup),
                token('B', Catcode::Letter),
            ]
        );
        drop(processor);
    });
}

#[test]
fn balanced_collection_collects_nested_tokens() {
    crate::test_harness::with_universe(|universe| {
        reset_runaway_render_count();
        let mut command = CommandState::default();
        crate::test_harness::push(
            &mut command,
            [
                token('{', Catcode::BeginGroup),
                token('a', Catcode::Letter),
                token('{', Catcode::BeginGroup),
                token('b', Catcode::Letter),
                token('}', Catcode::EndGroup),
                token('}', Catcode::EndGroup),
                token('X', Catcode::Letter),
            ],
        );
        let mut capabilities = CommandHostCapabilities::default();
        let mut fuel = crate::CommandFuelLedger::default();
        let mut diagnostic_effects = tex_state::diagnostic::DiagnosticEffects::new();
        let mut context = universe.command_context().expect("command context");
        let mut processor = crate::test_harness::processor(
            &mut command,
            &mut context,
            &mut capabilities,
            &mut fuel,
            &mut diagnostic_effects,
        );
        let scanned = processor
            .scan_toks(ScanToksMode::General { expanded: false })
            .expect("balanced scan");
        assert_eq!(runaway_render_count(), 0);
        assert_eq!(
            scanned
                .replacement_text
                .iter()
                .map(|word| word.semantic_token())
                .collect::<Vec<_>>(),
            [
                token('a', Catcode::Letter),
                token('{', Catcode::BeginGroup),
                token('b', Catcode::Letter),
                token('}', Catcode::EndGroup),
            ]
        );
        let mut destination = None;
        assert_eq!(
            processor
                .get_x_token_into(&mut destination)
                .expect("following delivery"),
            DeliveryStatus::Command
        );
        assert_eq!(
            destination
                .take()
                .expect("following token")
                .spelling()
                .semantic_token(),
            token('X', Catcode::Letter)
        );
    });
}

fn runaway_partial(diagnostics: &[CommandSemanticDiagnostic]) -> Option<(&'static str, &str)> {
    diagnostics.iter().find_map(|diagnostic| match diagnostic {
        CommandSemanticDiagnostic::Recoverable {
            runaway: Some(runaway),
            ..
        } => Some((runaway.heading, runaway.partial.as_str())),
        _ => None,
    })
}

#[test]
fn eof_recovery_renders_balanced_text_only_after_the_runaway_exists() {
    crate::test_harness::with_universe(|universe| {
        reset_runaway_render_count();
        let mut command = CommandState::default();
        crate::test_harness::push(
            &mut command,
            [
                token('{', Catcode::BeginGroup),
                token('a', Catcode::Letter),
                token('b', Catcode::Letter),
                token('c', Catcode::Letter),
            ],
        );
        let mut capabilities = CommandHostCapabilities::default();
        let mut fuel = crate::CommandFuelLedger::default();
        let mut diagnostic_effects = tex_state::diagnostic::DiagnosticEffects::new();
        let mut context = universe.command_context().expect("command context");
        let mut processor = crate::test_harness::processor(
            &mut command,
            &mut context,
            &mut capabilities,
            &mut fuel,
            &mut diagnostic_effects,
        );

        let scanned = processor
            .scan_toks(ScanToksMode::General { expanded: false })
            .expect("EOF recovery closes the balanced scan");
        assert_eq!(
            scanned
                .replacement_text
                .iter()
                .map(|word| word.semantic_token())
                .collect::<Vec<_>>(),
            [
                token('a', Catcode::Letter),
                token('b', Catcode::Letter),
                token('c', Catcode::Letter),
            ]
        );
        assert_eq!(
            runaway_partial(&processor.command.semantic_diagnostics),
            Some(("Runaway text?", "abc"))
        );
        assert_eq!(runaway_render_count(), 1);
    });
}

#[test]
fn eof_recovery_streams_macro_parameter_and_replacement_slices_once() {
    crate::test_harness::with_universe(|universe| {
        reset_runaway_render_count();
        let mut command = CommandState::default();
        crate::test_harness::push(
            &mut command,
            [
                token('#', Catcode::Parameter),
                token('1', Catcode::Other),
                token('{', Catcode::BeginGroup),
                token('a', Catcode::Letter),
                token('#', Catcode::Parameter),
                token('1', Catcode::Other),
            ],
        );
        let mut capabilities = CommandHostCapabilities::default();
        let mut fuel = crate::CommandFuelLedger::default();
        let mut diagnostic_effects = tex_state::diagnostic::DiagnosticEffects::new();
        let mut context = universe.command_context().expect("command context");
        let mut processor = crate::test_harness::processor(
            &mut command,
            &mut context,
            &mut capabilities,
            &mut fuel,
            &mut diagnostic_effects,
        );

        processor
            .scan_toks_buffers(ScanToksMode::MacroDefinition {
                expanded: false,
                global: false,
            })
            .expect("EOF recovery closes the definition");
        assert_eq!(
            runaway_partial(&processor.command.semantic_diagnostics),
            Some(("Runaway definition?", "#1->a#1"))
        );
        assert_eq!(runaway_render_count(), 1);
    });
}

#[test]
fn outer_recovery_renders_only_the_collected_balanced_prefix() {
    crate::test_harness::with_universe(|universe| {
        reset_runaway_render_count();
        let definition = universe
            .allocate_definition(&[], &[])
            .expect("outer macro definition");
        let outer = universe.intern("outermacro").expect("outer macro name");
        universe
            .assign_meaning(
                outer,
                MeaningWord::macro_definition(MeaningFlags::OUTER, definition),
                AssignmentScope::Global,
            )
            .expect("outer macro meaning");
        let mut command = CommandState::default();
        crate::test_harness::push(
            &mut command,
            [
                token('{', Catcode::BeginGroup),
                token('a', Catcode::Letter),
                Token::Cs(outer.symbol()),
            ],
        );
        let mut capabilities = CommandHostCapabilities::default();
        let mut fuel = crate::CommandFuelLedger::default();
        let mut diagnostic_effects = tex_state::diagnostic::DiagnosticEffects::new();
        let mut context = universe.command_context().expect("command context");
        let mut processor = crate::test_harness::processor(
            &mut command,
            &mut context,
            &mut capabilities,
            &mut fuel,
            &mut diagnostic_effects,
        );

        processor
            .scan_toks(ScanToksMode::General { expanded: false })
            .expect("outer recovery closes the scan");
        assert_eq!(
            runaway_partial(&processor.command.semantic_diagnostics),
            Some(("Runaway text?", "a"))
        );
        assert_eq!(runaway_render_count(), 1);
    });
}

#[test]
fn expanded_collection_keeps_its_builder_live_across_nested_macro_retirement() {
    crate::test_harness::with_universe(|universe| {
        let replacement = token('a', Catcode::Letter);
        let definition = universe
            .allocate_definition(&[], &[TokenWord::pack(replacement)])
            .expect("macro definition");
        let symbol = universe.intern("scanmacro").expect("macro name");
        universe
            .assign_meaning(
                symbol,
                MeaningWord::macro_definition(MeaningFlags::EMPTY, definition),
                AssignmentScope::Global,
            )
            .expect("macro meaning");
        let mut command = CommandState::default();
        crate::test_harness::push(
            &mut command,
            [
                token('{', Catcode::BeginGroup),
                Token::Cs(symbol.symbol()),
                token('}', Catcode::EndGroup),
                token('X', Catcode::Letter),
            ],
        );
        let mut capabilities = CommandHostCapabilities::default();
        let mut fuel = crate::CommandFuelLedger::default();
        let mut diagnostic_effects = tex_state::diagnostic::DiagnosticEffects::new();
        let mut context = universe.command_context().expect("command context");
        let mut processor = crate::test_harness::processor(
            &mut command,
            &mut context,
            &mut capabilities,
            &mut fuel,
            &mut diagnostic_effects,
        );

        let scanned = processor
            .scan_toks(ScanToksMode::General { expanded: true })
            .expect("expanded scan");
        assert_eq!(
            scanned
                .replacement_text
                .iter()
                .map(|word| word.semantic_token())
                .collect::<Vec<_>>(),
            [replacement]
        );
        let mut destination = None;
        assert_eq!(
            processor
                .get_x_token_into(&mut destination)
                .expect("following delivery"),
            DeliveryStatus::Command
        );
        assert_eq!(
            destination
                .take()
                .expect("following token")
                .spelling()
                .semantic_token(),
            token('X', Catcode::Letter)
        );
    });
}

#[test]
fn expanded_scan_adopts_unexpanded_child_tokens_without_recursive_expansion() {
    crate::test_harness::with_universe(|universe| {
        let unexpanded = universe.intern("unexpanded").expect("unexpanded primitive");
        universe
            .assign_meaning(
                unexpanded,
                MeaningWord::from_static(Meaning::ExpandablePrimitive(
                    ExpandablePrimitive::Unexpanded,
                )),
                AssignmentScope::Global,
            )
            .expect("unexpanded meaning");
        let replacement = token('y', Catcode::Letter);
        let definition = universe
            .allocate_definition(&[], &[TokenWord::pack(replacement)])
            .expect("nested macro definition");
        let nested = universe.intern("unexpandedpayload").expect("nested macro");
        universe
            .assign_meaning(
                nested,
                MeaningWord::macro_definition(MeaningFlags::EMPTY, definition),
                AssignmentScope::Global,
            )
            .expect("nested macro meaning");

        let mut command = CommandState::default();
        crate::test_harness::push(
            &mut command,
            [
                token('{', Catcode::BeginGroup),
                Token::Cs(unexpanded.symbol()),
                token('{', Catcode::BeginGroup),
                Token::Cs(nested.symbol()),
                token('{', Catcode::BeginGroup),
                token('z', Catcode::Letter),
                token('}', Catcode::EndGroup),
                token('}', Catcode::EndGroup),
                token('}', Catcode::EndGroup),
            ],
        );
        let mut capabilities = CommandHostCapabilities::default();
        let mut fuel = crate::CommandFuelLedger::default();
        let mut diagnostic_effects = tex_state::diagnostic::DiagnosticEffects::new();
        let mut context = universe.command_context().expect("command context");
        let mut processor = crate::test_harness::processor(
            &mut command,
            &mut context,
            &mut capabilities,
            &mut fuel,
            &mut diagnostic_effects,
        );

        let scanned = processor
            .scan_toks(ScanToksMode::General { expanded: true })
            .expect("expanded parent scan");
        let words = &scanned.replacement_text;
        assert_eq!(
            words
                .iter()
                .map(|word| word.semantic_token())
                .collect::<Vec<_>>(),
            [
                Token::Cs(nested.symbol()),
                token('{', Catcode::BeginGroup),
                token('z', Catcode::Letter),
                token('}', Catcode::EndGroup),
            ]
        );
    });
}

#[test]
fn macro_definition_scan_shares_one_checked_builder_coordinate() {
    crate::test_harness::with_universe(|universe| {
        let mut command = CommandState::default();
        crate::test_harness::push(
            &mut command,
            [
                token('#', Catcode::Parameter),
                token('1', Catcode::Other),
                token('{', Catcode::BeginGroup),
                token('#', Catcode::Parameter),
                token('1', Catcode::Other),
                token('}', Catcode::EndGroup),
            ],
        );
        let mut capabilities = CommandHostCapabilities::default();
        let mut fuel = crate::CommandFuelLedger::default();
        let mut diagnostic_effects = tex_state::diagnostic::DiagnosticEffects::new();
        let mut context = universe.command_context().expect("command context");
        let mut processor = crate::test_harness::processor(
            &mut command,
            &mut context,
            &mut capabilities,
            &mut fuel,
            &mut diagnostic_effects,
        );
        let scanned = processor
            .scan_toks_buffers(ScanToksMode::MacroDefinition {
                expanded: false,
                global: false,
            })
            .expect("definition scan");
        assert!(!scanned.malformed_parameter);
        let definition = scanned.definition().expect("definition builder result");
        let definition = processor.state.definition(definition);
        assert!(!definition.parameter_text().is_empty());
        assert_eq!(
            definition
                .replacement_text()
                .iter()
                .last()
                .map(|word| word.semantic_token()),
            Some(Token::Param(1))
        );
    });
}

#[test]
fn macro_definition_hash_brace_shares_one_checked_builder_boundary() {
    crate::test_harness::with_universe(|universe| {
        let mut command = CommandState::default();
        crate::test_harness::push(
            &mut command,
            [
                token('#', Catcode::Parameter),
                token('{', Catcode::BeginGroup),
                token('x', Catcode::Letter),
                token('}', Catcode::EndGroup),
            ],
        );
        let mut capabilities = CommandHostCapabilities::default();
        let mut fuel = crate::CommandFuelLedger::default();
        let mut diagnostic_effects = tex_state::diagnostic::DiagnosticEffects::new();
        let mut context = universe.command_context().expect("command context");
        let mut processor = crate::test_harness::processor(
            &mut command,
            &mut context,
            &mut capabilities,
            &mut fuel,
            &mut diagnostic_effects,
        );

        let scanned = processor
            .scan_toks_buffers(ScanToksMode::MacroDefinition {
                expanded: false,
                global: false,
            })
            .expect("hash-brace definition scan");
        let definition = scanned.definition().expect("definition builder result");
        let definition = processor.state.definition(definition);
        assert_eq!(
            definition
                .parameter_text()
                .iter()
                .map(|word| word.semantic_token())
                .collect::<Vec<_>>(),
            [token('{', Catcode::BeginGroup)]
        );
        assert_eq!(
            definition
                .replacement_text()
                .iter()
                .map(|word| word.semantic_token())
                .collect::<Vec<_>>(),
            [token('x', Catcode::Letter), token('{', Catcode::BeginGroup),]
        );
    });
}

#[test]
fn expanded_macro_definition_keeps_its_builder_across_nested_macro_retirement() {
    crate::test_harness::with_universe(|universe| {
        let expansion = token('a', Catcode::Letter);
        let nested_definition = universe
            .allocate_definition(&[], &[TokenWord::pack(expansion)])
            .expect("nested macro definition");
        let nested = universe.intern("nesteddefscan").expect("nested macro name");
        universe
            .assign_meaning(
                nested,
                MeaningWord::macro_definition(MeaningFlags::EMPTY, nested_definition),
                AssignmentScope::Global,
            )
            .expect("nested macro meaning");
        let mut command = CommandState::default();
        crate::test_harness::push(
            &mut command,
            [
                token('{', Catcode::BeginGroup),
                Token::Cs(nested.symbol()),
                token('}', Catcode::EndGroup),
            ],
        );
        let mut capabilities = CommandHostCapabilities::default();
        let mut fuel = crate::CommandFuelLedger::default();
        let mut diagnostic_effects = tex_state::diagnostic::DiagnosticEffects::new();
        let mut context = universe.command_context().expect("command context");
        let mut processor = crate::test_harness::processor(
            &mut command,
            &mut context,
            &mut capabilities,
            &mut fuel,
            &mut diagnostic_effects,
        );

        let scanned = processor
            .scan_toks_buffers(ScanToksMode::MacroDefinition {
                expanded: true,
                global: false,
            })
            .expect("expanded definition scan");
        let definition = scanned.definition().expect("definition builder result");
        let definition = processor.state.definition(definition);
        assert!(definition.parameter_text().is_empty());
        assert_eq!(definition.replacement_text(), [TokenWord::pack(expansion)]);
    });
}

#[test]
fn ordinary_definition_body_constructs_no_per_token_command() {
    for length in [1, 4096] {
        crate::test_harness::with_universe(|universe| {
            let symbol = universe.intern("retained_in_definition").expect("symbol");
            let mut command = CommandState::default();
            let body = [
                token('a', Catcode::Letter),
                Token::Cs(symbol.symbol()),
                token('{', Catcode::BeginGroup),
                token('}', Catcode::EndGroup),
            ];
            let input = std::iter::once(token('{', Catcode::BeginGroup))
                .chain(body.into_iter().cycle().take(length))
                .chain(std::iter::once(token('}', Catcode::EndGroup)));
            crate::test_harness::push(&mut command, input);
            let mut capabilities = CommandHostCapabilities::default();
            let mut fuel = crate::CommandFuelLedger::default();
            let mut effects = tex_state::diagnostic::DiagnosticEffects::new();
            let mut context = universe.command_context().expect("context");
            let mut processor = crate::test_harness::processor(
                &mut command,
                &mut context,
                &mut capabilities,
                &mut fuel,
                &mut effects,
            );
            let scanned = processor
                .scan_toks_buffers(ScanToksMode::MacroDefinition {
                    expanded: false,
                    global: false,
                })
                .expect("definition");
            let definition = processor
                .state
                .definition(scanned.definition().expect("definition"));
            assert_eq!(definition.replacement_text().len(), length);
            assert_eq!(processor.fuel.burned(), length as u64 + 2);
        });
    }
}

#[test]
fn direct_definition_collection_matches_observed_recovery_at_every_fuel_cut() {
    struct Observer;
    impl crate::CommandObserver for Observer {
        fn committed(&mut self, _: crate::CommandObservation) {}
    }
    let run = |observed, limit| {
        crate::test_harness::with_universe(|universe| {
            let retained = universe.intern("retained").expect("symbol");
            let mut command = CommandState::default();
            crate::test_harness::push(
                &mut command,
                [
                    token('#', Catcode::Parameter),
                    token('1', Catcode::Other),
                    token('{', Catcode::BeginGroup),
                    token('{', Catcode::BeginGroup),
                    Token::Cs(retained.symbol()),
                    token('}', Catcode::EndGroup),
                    token('#', Catcode::Parameter),
                    token('1', Catcode::Other),
                    token('#', Catcode::Parameter),
                    token('#', Catcode::Parameter),
                    token('#', Catcode::Parameter),
                    token('2', Catcode::Other), // Illegal parameter: back up this token.
                    token('}', Catcode::EndGroup),
                ],
            );
            let mut capabilities = CommandHostCapabilities::default();
            let mut fuel = crate::CommandFuelLedger::new(limit).expect("fuel");
            let mut effects = tex_state::diagnostic::DiagnosticEffects::new();
            let mut observer = Observer;
            let mut context = universe.command_context().expect("context");
            let processor = crate::test_harness::processor(
                &mut command,
                &mut context,
                &mut capabilities,
                &mut fuel,
                &mut effects,
            );
            let mut processor = if observed {
                processor.with_observer(&mut observer)
            } else {
                processor
            };
            let result = processor.scan_toks_buffers(ScanToksMode::MacroDefinition {
                expanded: false,
                global: false,
            });
            let body = match result {
                Ok(scanned) => Some(
                    processor
                        .state
                        .definition(scanned.definition().expect("definition"))
                        .replacement_text()
                        .iter()
                        .map(|word| word.semantic_token())
                        .collect::<Vec<_>>(),
                ),
                Err(crate::CommandError::FuelExhausted { .. }) => None,
                Err(error) => panic!("unexpected scan failure: {error:?}"),
            };
            assert!(matches!(
                processor.command.scanner.status(),
                crate::processor::status::ScannerStatus::Normal
            ));
            (
                body,
                processor.fuel.burned(),
                processor.command.semantic_diagnostics.len(),
                processor.command.roots.alignment.align_state,
            )
        })
    };
    let complete = run(false, 100);
    assert!(complete.0.is_some());
    assert_eq!(
        complete.1, 14,
        "illegal parameter is backed up and read again"
    );
    assert!(
        complete
            .0
            .as_ref()
            .expect("body")
            .ends_with(&[token('#', Catcode::Parameter), token('2', Catcode::Other)])
    );
    assert_eq!(run(true, 100), complete);
    for limit in 1..=complete.1 + 1 {
        assert_eq!(run(false, limit), run(true, limit), "fuel {limit}");
    }
}

/// Unobserved definitions consume plain resident spans as batched runs. The
/// observed scalar path is the reference: both must agree on the stored body,
/// fuel, diagnostics, and `align_state` at every fuel cut, whether the body
/// comes from a macro body or from a substituted macro argument.
#[test]
fn batched_definition_runs_match_scalar_collection_from_resident_sources() {
    struct Observer;
    impl crate::CommandObserver for Observer {
        fn committed(&mut self, _: crate::CommandObservation) {}
    }
    fn install(
        universe: &mut tex_state::Universe,
        name: &str,
        parameters: &[Token],
        replacement: &[Token],
    ) -> Token {
        let pack = |tokens: &[Token]| {
            tokens
                .iter()
                .copied()
                .map(TokenWord::pack)
                .collect::<Vec<_>>()
        };
        let definition = universe
            .allocate_definition(&pack(parameters), &pack(replacement))
            .expect("macro definition");
        let symbol = universe.intern(name).expect("macro name");
        universe
            .assign_meaning(
                symbol,
                MeaningWord::macro_definition(MeaningFlags::EMPTY, definition),
                AssignmentScope::Global,
            )
            .expect("macro meaning");
        Token::Cs(symbol.symbol())
    }
    let run = |from_argument: bool, observed: bool, limit: u64| {
        crate::test_harness::with_universe(|universe| {
            let retained = Token::Cs(universe.intern("retained").expect("symbol").symbol());
            // `x`, then the parameter text `#1`, then a body whose plain
            // spans are interrupted by nested braces, a stored `#1`, a doubled
            // `##`, and an illegal `#2` that is backed up and read again.
            let text = [
                token('x', Catcode::Letter),
                token('#', Catcode::Parameter),
                token('1', Catcode::Other),
                token('{', Catcode::BeginGroup),
                token('a', Catcode::Letter),
                token('{', Catcode::BeginGroup),
                token('b', Catcode::Letter),
                retained,
                token('}', Catcode::EndGroup),
                token('c', Catcode::Letter),
                token('#', Catcode::Parameter),
                token('1', Catcode::Other),
                token('d', Catcode::Letter),
                token('#', Catcode::Parameter),
                token('#', Catcode::Parameter),
                token('e', Catcode::Letter),
                token('#', Catcode::Parameter),
                token('2', Catcode::Other),
                token('f', Catcode::Letter),
                token('}', Catcode::EndGroup),
            ];
            let input = if from_argument {
                let carrier = install(universe, "carrier", &[Token::Param(1)], &[Token::Param(1)]);
                std::iter::once(carrier)
                    .chain(std::iter::once(token('{', Catcode::BeginGroup)))
                    .chain(text)
                    .chain(std::iter::once(token('}', Catcode::EndGroup)))
                    .collect::<Vec<_>>()
            } else {
                vec![install(universe, "carrier", &[], &text)]
            };
            let mut command = CommandState::default();
            crate::test_harness::push(&mut command, input);
            let mut capabilities = CommandHostCapabilities::default();
            let mut fuel = crate::CommandFuelLedger::new(limit).expect("fuel");
            let mut effects = tex_state::diagnostic::DiagnosticEffects::new();
            let mut observer = Observer;
            let mut context = universe.command_context().expect("context");
            let processor = crate::test_harness::processor(
                &mut command,
                &mut context,
                &mut capabilities,
                &mut fuel,
                &mut effects,
            );
            let mut processor = if observed {
                processor.with_observer(&mut observer)
            } else {
                processor
            };
            // Expanding the carrier leaves its body (or argument) resident.
            let mut destination = None;
            match processor.get_x_token_into(&mut destination) {
                Ok(_) => {}
                Err(crate::CommandError::FuelExhausted { .. }) => return None,
                Err(error) => panic!("unexpected expansion failure: {error:?}"),
            }
            let result = processor.scan_toks_buffers(ScanToksMode::MacroDefinition {
                expanded: false,
                global: false,
            });
            let body = match result {
                Ok(scanned) => Some(
                    processor
                        .state
                        .definition(scanned.definition().expect("definition"))
                        .replacement_text()
                        .iter()
                        .map(|word| word.semantic_token())
                        .collect::<Vec<_>>(),
                ),
                Err(crate::CommandError::FuelExhausted { .. }) => None,
                Err(error) => panic!("unexpected scan failure: {error:?}"),
            };
            Some((
                body,
                processor.fuel.burned(),
                processor.command.semantic_diagnostics.len(),
                processor.command.roots.alignment.align_state,
            ))
        })
    };
    for from_argument in [false, true] {
        let complete = run(from_argument, false, 1_000).expect("carrier expands");
        let body = complete.0.as_ref().expect("body");
        assert_eq!(
            body.len(),
            13,
            "a{{b\\retained}}c#1d#e#2f with a converted #1: {body:?}"
        );
        assert!(body.contains(&Token::Param(1)));
        let fuel = complete.1;
        assert_eq!(run(from_argument, true, 1_000), Some(complete));
        for limit in 1..=fuel + 1 {
            assert_eq!(
                run(from_argument, false, limit),
                run(from_argument, true, limit),
                "argument source {from_argument}, fuel {limit}"
            );
        }
    }
}
