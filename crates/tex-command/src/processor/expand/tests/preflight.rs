//! Preflight command-slot reuse and bounded expansion work.

use super::*;

#[test]
fn expandable_preflight_delivery_uses_one_caller_owned_command_slot() {
    crate::test_harness::with_universe(|universe| {
        let replacement = Token::Char {
            ch: 'A',
            cat: Catcode::Letter,
        };
        let definition = universe
            .allocate_definition(&[], &[TokenWord::pack(replacement)])
            .expect("definition");
        let symbol = universe.intern("m").expect("macro name");
        universe
            .assign_meaning(
                symbol,
                MeaningWord::macro_definition(MeaningFlags::EMPTY, definition),
                AssignmentScope::Global,
            )
            .expect("macro meaning");
        let mut command = CommandState::default();
        crate::test_harness::push(&mut command, [Token::Cs(symbol.symbol())]);
        let mut capabilities = CommandHostCapabilities::default();
        let mut fuel = crate::CommandFuelLedger::new(2).expect("expanded delivery fuel");
        let mut diagnostic_effects = tex_state::diagnostic::DiagnosticEffects::new();
        let mut context = universe.command_context().expect("command context");
        let mut processor = crate::test_harness::processor(
            &mut command,
            &mut context,
            &mut capabilities,
            &mut fuel,
            &mut diagnostic_effects,
        );
        let mut destination = None;
        assert_eq!(
            processor
                .preflight_command_into(&mut destination)
                .expect("preflight delivery"),
            crate::DeliveryStatus::Command
        );
        let settled = destination
            .as_ref()
            .expect("expanded delivery occupies the caller destination");
        assert_eq!(settled.spelling().semantic_token(), replacement);
        assert_eq!(
            settled.meaning(),
            Meaning::CharToken {
                ch: 'A',
                cat: Catcode::Letter
            }
        );
        assert_eq!(processor.fuel.burned(), 2);
    });
}

#[test]
fn source_macro_preflight_materializes_only_when_observed() {
    crate::test_harness::with_universe(|universe| {
        let replacement = Token::Char {
            ch: 'A',
            cat: Catcode::Letter,
        };
        let definition = universe
            .allocate_definition(&[], &[TokenWord::pack(replacement)])
            .expect("definition");
        let symbol = universe.intern("m").expect("macro name");
        universe
            .assign_meaning(
                symbol,
                MeaningWord::macro_definition(MeaningFlags::EMPTY, definition),
                AssignmentScope::Global,
            )
            .expect("macro meaning");

        for observed in [false, true] {
            let mut command = CommandState::default();
            let source = command
                .register_source(crate::SourceRegistration::new(
                    crate::RegisteredSourceKind::Generated,
                    &b"\\m"[..],
                ))
                .expect("source registration");
            command
                .open_registered_source(source)
                .expect("source opening");
            let mut capabilities = CommandHostCapabilities::default();
            let mut fuel = crate::CommandFuelLedger::new(2).expect("preflight fuel");
            let mut effects = tex_state::diagnostic::DiagnosticEffects::new();
            let mut observer = RecordingObserver::default();
            let mut context = universe.command_context().expect("command context");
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
            let mut destination = None;
            assert_eq!(
                processor
                    .preflight_command_into(&mut destination)
                    .expect("source macro preflight"),
                crate::DeliveryStatus::Command
            );
            assert_eq!(
                destination
                    .expect("expanded terminal")
                    .spelling()
                    .semantic_token(),
                replacement
            );
            assert_eq!(processor.fuel.burned(), 2);
            drop(processor);
            let boundaries = observer
                .0
                .iter()
                .filter_map(|observation| match observation {
                    CommandObservation::Command(record) => Some(record.boundary),
                    _ => None,
                })
                .collect::<Vec<_>>();
            if observed {
                assert_eq!(
                    boundaries,
                    [
                        CommandDeliveryBoundary::Raw,
                        CommandDeliveryBoundary::Raw,
                        CommandDeliveryBoundary::Expanded,
                    ]
                );
            } else {
                assert!(boundaries.is_empty());
            }
        }
    });
}

#[test]
fn preflight_end_template_inserts_and_reads_frozen_endv() {
    crate::test_harness::with_universe(|universe| {
        let template = install_static(
            universe,
            "template",
            Meaning::ExpandablePrimitive(ExpandablePrimitive::EndTemplate),
        );
        let mut command = CommandState::default();
        crate::test_harness::push(&mut command, [template]);
        let mut capabilities = CommandHostCapabilities::default();
        let mut fuel = crate::CommandFuelLedger::new(2).expect("template fuel");
        let mut effects = tex_state::diagnostic::DiagnosticEffects::new();
        let mut context = universe.command_context().expect("command context");
        let mut processor = crate::test_harness::processor(
            &mut command,
            &mut context,
            &mut capabilities,
            &mut fuel,
            &mut effects,
        );
        let mut destination = None;
        assert_eq!(
            processor
                .preflight_command_into(&mut destination)
                .expect("template preflight"),
            crate::DeliveryStatus::Command
        );
        let delivered = destination.expect("frozen endv delivery");
        assert!(delivered.spelling().semantic_token().is_frozen_endv());
        assert_eq!(delivered.meaning(), Meaning::EndV);
        assert_eq!(processor.fuel.burned(), 2);
    });
}

#[test]
fn empty_macro_preflight_reaches_end_without_an_expanded_command() {
    crate::test_harness::with_universe(|universe| {
        let definition = universe.allocate_definition(&[], &[]).expect("definition");
        let symbol = universe.intern("empty").expect("macro name");
        universe
            .assign_meaning(
                symbol,
                MeaningWord::macro_definition(MeaningFlags::EMPTY, definition),
                AssignmentScope::Global,
            )
            .expect("macro meaning");
        let mut command = CommandState::default();
        crate::test_harness::push(&mut command, [Token::Cs(symbol.symbol())]);
        let mut capabilities = CommandHostCapabilities::default();
        let mut fuel = crate::CommandFuelLedger::new(2).expect("preflight fuel");
        let mut effects = tex_state::diagnostic::DiagnosticEffects::new();
        let mut context = universe.command_context().expect("command context");
        let mut processor = crate::test_harness::processor(
            &mut command,
            &mut context,
            &mut capabilities,
            &mut fuel,
            &mut effects,
        );
        let mut destination = None;
        assert_eq!(
            processor
                .preflight_command_into(&mut destination)
                .expect("empty macro preflight"),
            crate::DeliveryStatus::End
        );
        assert!(destination.is_none());
        assert_eq!(processor.fuel.burned(), 2);
    });
}

#[test]
fn unexpandable_preflight_classifies_once_and_reuses_one_slot() {
    crate::test_harness::with_universe(|universe| {
        let token = Token::Char {
            ch: 'A',
            cat: Catcode::Letter,
        };
        let mut command = CommandState::default();
        crate::test_harness::push(&mut command, [token]);
        let mut capabilities = CommandHostCapabilities::default();
        let mut fuel = crate::CommandFuelLedger::new(1).expect("raw delivery fuel");
        let mut diagnostic_effects = tex_state::diagnostic::DiagnosticEffects::new();
        let mut context = universe.command_context().expect("command context");
        let mut processor = crate::test_harness::processor(
            &mut command,
            &mut context,
            &mut capabilities,
            &mut fuel,
            &mut diagnostic_effects,
        );
        let mut destination = None;
        assert_eq!(
            processor
                .preflight_command_into(&mut destination)
                .expect("preflight delivery"),
            crate::DeliveryStatus::Command
        );
        assert_eq!(
            destination
                .as_ref()
                .expect("raw delivery occupies the caller destination")
                .spelling()
                .semantic_token(),
            token
        );
        assert_eq!(processor.fuel.burned(), 1);
    });
}
