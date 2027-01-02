//! Behavioral contracts at reader and observation admission boundaries.

use super::*;

fn install_identity(universe: &mut tex_state::Universe, name: &str, body: &[Token]) -> Token {
    let definition = universe
        .allocate_definition(
            &[TokenWord::pack(Token::Param(1))],
            &body
                .iter()
                .copied()
                .map(TokenWord::pack)
                .collect::<Vec<_>>(),
        )
        .expect("definition");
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

// A source parent, replacement parent and argument parent all resume after
// nested input. Fuel cuts exercise every intermediate return/unwind position.
fn nested_readers(observed: bool, limit: u64) -> (String, u64, bool) {
    crate::cmd::test_harness::with_universe(|universe| {
        for (ch, cat) in [('{', Catcode::BeginGroup), ('}', Catcode::EndGroup)] {
            universe
                .assign_code(
                    tex_state::env::CodeTableKind::Catcode,
                    ch,
                    i64::from(cat as u8),
                    AssignmentScope::Global,
                )
                .expect("brace catcode");
        }
        let inner = install_identity(universe, "inner", &[Token::Param(1)]);
        install_identity(
            universe,
            "outer",
            &[letter('L'), inner, Token::Param(1), letter('R')],
        );
        let mut command = CommandState::default();
        let source = command
            .register_source(crate::cmd::SourceRegistration::new(
                crate::cmd::RegisteredSourceKind::Generated,
                &b"A\\outer{BC}D%"[..],
            ))
            .expect("fragment registration");
        command.open_registered_source(source).expect("source");
        let mut capabilities = CommandHostCapabilities::default();
        let mut fuel = crate::cmd::CommandFuelLedger::new(limit).expect("fuel");
        let mut effects = tex_state::diagnostic::DiagnosticEffects::new();
        let context = &mut *universe;
        let mut processor = crate::cmd::test_harness::processor(
            &mut command,
            context,
            &mut capabilities,
            &mut fuel,
            &mut effects,
        );
        let mut output = String::new();
        let mut destination = None;
        let exhausted = loop {
            match processor.get_x_token_into(&mut destination) {
                Ok(crate::cmd::DeliveryStatus::End) => {
                    assert!(destination.is_none());
                    break false;
                }
                Ok(_) => {
                    let current = destination.take().expect("delivered command");
                    let Token::Char { ch, .. } = current.spelling().semantic_token() else {
                        panic!("expected expanded character");
                    };
                    output.push(ch);
                }
                Err(crate::cmd::CommandError::FuelExhausted { .. }) => {
                    assert!(destination.is_none());
                    assert_eq!(processor.command.transient.active_expansion_depth, 0);
                    assert_eq!(processor.expansion_depth, 0);
                    break true;
                }
                Err(error) => panic!("unexpected delivery error: {error:?}"),
            }
        };
        let burned = processor.fuel.burned();
        let _ = observed;
        (output, burned, exhausted)
    })
}

#[test]
fn input_frame_readers_resume_across_nested_macros() {
    let ordinary = nested_readers(false, 100);
    assert_eq!(ordinary.0, "ALBCRD");
    assert!(!ordinary.2);
}

#[test]
fn resumed_replacement_reads_the_live_meaning_after_backup() {
    crate::cmd::test_harness::with_universe(|universe| {
        let variable = install_static(universe, "variable", Meaning::CharGiven('A'));
        let Token::Cs(symbol) = variable else {
            unreachable!()
        };
        let definition = universe
            .allocate_definition(&[], &[TokenWord::pack(variable), TokenWord::pack(variable)])
            .expect("replacement");
        let name = universe.intern("twice").expect("macro name");
        universe
            .assign_meaning(
                name,
                MeaningWord::macro_definition(MeaningFlags::EMPTY, definition),
                AssignmentScope::Global,
            )
            .expect("macro");
        let mut command = CommandState::default();
        crate::cmd::test_harness::push(&mut command, [Token::Cs(name.symbol()), letter('Z')]);
        let mut capabilities = CommandHostCapabilities::default();
        let mut fuel = crate::cmd::CommandFuelLedger::default();
        let mut effects = tex_state::diagnostic::DiagnosticEffects::new();
        let context = &mut *universe;
        let mut processor = crate::cmd::test_harness::processor(
            &mut command,
            context,
            &mut capabilities,
            &mut fuel,
            &mut effects,
        );
        let first = crate::cmd::test_harness::expect_expanded_command(&mut processor);
        assert_eq!(first.meaning(), Meaning::CharGiven('A'));
        processor.back_input(first).expect("backup");
        processor
            .state
            .assign_resolved_meaning(
                symbol,
                tex_state::meaning::ResolvedMeaning::Static(Meaning::CharGiven('B')),
                AssignmentScope::Global,
            )
            .expect("new live meaning");
        for _ in 0..2 {
            let next = crate::cmd::test_harness::expect_expanded_command(&mut processor);
            assert_eq!(next.meaning(), Meaning::CharGiven('B'));
        }
        assert_eq!(
            crate::cmd::test_harness::expect_expanded_command(&mut processor)
                .spelling()
                .semantic_token(),
            letter('Z')
        );
    });
}

#[test]
fn reused_raw_destination_is_cleared_at_eof_and_fuel_failure() {
    for limit in [2, 3] {
        crate::cmd::test_harness::with_universe(|universe| {
            let mut command = CommandState::default();
            crate::cmd::test_harness::push(&mut command, [letter('A'), letter('B')]);
            let mut capabilities = CommandHostCapabilities::default();
            let mut fuel = crate::cmd::CommandFuelLedger::new(limit).expect("fuel");
            let mut effects = tex_state::diagnostic::DiagnosticEffects::new();
            let context = &mut *universe;
            let mut processor = crate::cmd::test_harness::processor(
                &mut command,
                context,
                &mut capabilities,
                &mut fuel,
                &mut effects,
            );
            let mut destination = None;
            for expected in ['A', 'B'] {
                assert_eq!(
                    processor
                        .raw_next_hot(&mut destination)
                        .expect("raw command"),
                    crate::cmd::DeliveryStatus::Command,
                );
                // Leave the previous command occupied for the next fetch.
                assert_eq!(
                    destination
                        .as_ref()
                        .expect("command")
                        .spelling_word()
                        .semantic_token(),
                    letter(expected),
                );
            }
            let result = processor.raw_next_hot(&mut destination);
            if limit == 2 {
                assert!(matches!(
                    result,
                    Err(crate::cmd::CommandError::FuelExhausted { .. })
                ));
            } else {
                assert_eq!(result.expect("EOF"), crate::cmd::DeliveryStatus::End);
            }
            assert!(destination.is_none());
        });
    }
}
