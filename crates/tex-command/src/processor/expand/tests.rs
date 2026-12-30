mod kernel;
mod nesting;
mod resident_runs;

#[path = "tests/delivery.rs"]
mod delivery;
#[path = "tests/expanded_body.rs"]
mod expanded_body;
#[path = "tests/expressions.rs"]
mod expressions;
#[path = "tests/font_and_names.rs"]
mod font_and_names;
#[path = "tests/macro_delivery.rs"]
mod macro_delivery;
#[path = "tests/number_condition.rs"]
mod number_condition;
#[path = "tests/pdf_queries.rs"]
mod pdf_queries;
#[path = "tests/preflight.rs"]
mod preflight;
#[path = "tests/protected_replay.rs"]
mod protected_replay;

use tex_state::env::AssignmentScope;
use tex_state::env::banks::IntParam;
use tex_state::meaning::{ExpandablePrimitive, Meaning, MeaningFlags, MeaningWord};
use tex_state::scaled::Scaled;
use tex_state::token::{Catcode, OriginId, Token, TokenWord};

use crate::{
    CommandDeliveryBoundary, CommandHostCapabilities, CommandObservation, CommandObserver,
    CommandProfile, CommandState, InputTransition, RecoveryKind,
};

#[derive(Default)]
struct RecordingObserver(Vec<CommandObservation>);

impl CommandObserver for RecordingObserver {
    fn committed(&mut self, observation: CommandObservation) {
        self.0.push(observation);
    }
}

fn install_static(universe: &mut tex_state::Universe, name: &str, meaning: Meaning) -> Token {
    let symbol = universe.intern(name).expect("intern primitive");
    universe
        .assign_meaning(
            symbol,
            MeaningWord::from_static(meaning),
            AssignmentScope::Global,
        )
        .expect("install primitive");
    Token::Cs(symbol.symbol())
}

fn collect_expanded_characters(
    universe: &mut tex_state::Universe,
    command: &mut CommandState,
) -> String {
    collect_expanded_meanings(universe, command)
        .into_iter()
        .map(|meaning| match meaning {
            Meaning::CharToken { ch, .. } => ch,
            other => panic!("expected expanded character, found {other:?}"),
        })
        .collect()
}

fn collect_expanded_meanings(
    universe: &mut tex_state::Universe,
    command: &mut CommandState,
) -> Vec<Meaning> {
    let mut capabilities = CommandHostCapabilities::default();
    let mut fuel = crate::CommandFuelLedger::default();
    let mut diagnostic_effects = tex_state::diagnostic::DiagnosticEffects::new();
    let mut context = universe.command_context().expect("command context");
    let mut processor = crate::test_harness::processor(
        command,
        &mut context,
        &mut capabilities,
        &mut fuel,
        &mut diagnostic_effects,
    );
    let mut output = Vec::new();
    loop {
        let mut destination = None;
        match processor
            .get_x_token_into(&mut destination)
            .expect("expanded delivery")
        {
            crate::DeliveryStatus::Command => {}
            crate::DeliveryStatus::End => {
                assert!(destination.is_none());
                break;
            }
            status => panic!("unexpected expanded delivery status: {status:?}"),
        }
        let command = destination.expect("expanded delivery filled caller slot");
        match command.meaning() {
            tex_state::meaning::ResolvedMeaning::Static(meaning) => {
                output.push(meaning);
            }
            other => panic!("expected unexpandable meaning, found {other:?}"),
        }
    }
    output
}

fn other(ch: char) -> Token {
    Token::Char {
        ch,
        cat: Catcode::Other,
    }
}

fn letter(ch: char) -> Token {
    Token::Char {
        ch,
        cat: Catcode::Letter,
    }
}
