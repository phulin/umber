use tex_state::env::AssignmentScope;
use tex_state::meaning::{Meaning, MeaningWord, UnexpandablePrimitive};
use tex_state::token::{Catcode, Token};

use crate::{CommandHostCapabilities, CommandProfile, CommandState, processor::DeliveryStatus};

fn other(ch: char) -> Token {
    Token::Char {
        ch,
        cat: Catcode::Other,
    }
}

#[test]
fn signs_before_parentheses_leave_the_invalid_factor_for_recovery() {
    // etex.ch [53a]'s factor admission tests '(' before TeX82 §§440--445
    // scans signs. The sign does not turn a parenthesis into a number.
    crate::test_harness::with_universe(|universe| {
        for signs in ["-", "+", "--"] {
            let mut command = CommandState::new(CommandProfile::ETEX26);
            crate::test_harness::push(
                &mut command,
                signs.chars().chain("(1+2)X".chars()).map(other),
            );
            let mut capabilities = CommandHostCapabilities::default();
            let mut fuel = crate::CommandFuelLedger::default();
            let mut effects = tex_state::diagnostic::DiagnosticEffects::new();
            let mut context = universe.command_context().expect("command context");
            let mut processor = crate::test_harness::processor(
                &mut command,
                &mut context,
                &mut capabilities,
                &mut fuel,
                &mut effects,
            );
            assert!(matches!(
                processor
                    .scan_expression_primitive(UnexpandablePrimitive::NumExpr)
                    .expect("missing-number recovery"),
                crate::InternalValue::Integer(0)
            ));
            assert_eq!(
                crate::test_harness::expect_expanded_command(&mut processor)
                    .spelling()
                    .semantic_token(),
                other('('),
                "the invalid factor remains available after {signs}"
            );
        }
    });
}

#[test]
fn numexpr_honors_precedence_and_leaves_its_relax_terminator_consumed() {
    crate::test_harness::with_universe(|universe| {
        let numexpr = universe.intern("numexpr").expect("numexpr");
        universe
            .assign_meaning(
                numexpr,
                MeaningWord::from_static(Meaning::UnexpandablePrimitive(
                    UnexpandablePrimitive::NumExpr,
                )),
                AssignmentScope::Global,
            )
            .expect("numexpr meaning");
        let relax = universe.intern("relax").expect("relax");
        universe
            .assign_meaning(
                relax,
                MeaningWord::from_static(Meaning::Relax),
                AssignmentScope::Global,
            )
            .expect("relax meaning");
        let mut command = CommandState::new(CommandProfile::ETEX26);
        crate::test_harness::push(
            &mut command,
            [
                Token::Cs(numexpr.symbol()),
                other('2'),
                other('+'),
                other('3'),
                other('*'),
                other('4'),
                Token::Cs(relax.symbol()),
                other('X'),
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
        let scanned = processor.scan_integer().expect("integer");
        assert_eq!(scanned.value, 14);
        let mut following = None;
        assert_eq!(
            processor
                .get_x_token_into(&mut following)
                .expect("following"),
            DeliveryStatus::Command
        );
        assert_eq!(
            following
                .expect("following token")
                .spelling()
                .semantic_token(),
            other('X')
        );
    });
}
