//! Executor-facing fact publication from the authoritative command owner.

use super::{CommandSemanticDiagnostic, CommandState};
use crate::input::StoredReplayReason;

fn stored_replay_name(reason: StoredReplayReason) -> &'static str {
    match reason {
        StoredReplayReason::EveryPar => "everypar",
        StoredReplayReason::EveryMath => "everymath",
        StoredReplayReason::EveryDisplay => "everydisplay",
        StoredReplayReason::EveryHBox => "everyhbox",
        StoredReplayReason::EveryVBox => "everyvbox",
        StoredReplayReason::EveryJob => "everyjob",
        StoredReplayReason::EveryCr => "everycr",
        StoredReplayReason::OutputRoutine
        | StoredReplayReason::EveryEof
        | StoredReplayReason::Mark
        | StoredReplayReason::Write
        | StoredReplayReason::Discretionary => {
            unreachable!("only executor-requested named lists are queued here")
        }
    }
}

impl CommandState {
    /// Traces the pushes of executor-requested named token lists, in order.
    pub fn publish_named_token_list_pushes(
        &mut self,
        state: &mut tex_state::Universe,
        diagnostic_effects: &mut tex_state::diagnostic::DiagnosticEffects,
    ) {
        for (_level, reason, tokens) in self.named_token_list_pushes.drain(..) {
            // TeX82 §§323 and 1145 trace a named token list at
            // `begin_token_list`, while its token_type still identifies
            // the list.
            if state.int_param(tex_state::env::banks::IntParam::TRACING_MACROS) > 1 {
                let mut text = String::new();
                crate::processor::expand_render::append_print_esc_text(
                    state,
                    stored_replay_name(reason),
                    &mut text,
                );
                text.push_str("->");
                for word in state.token_list(tokens) {
                    let token = word.token().expect("durable token word is valid");
                    crate::processor::expand_render::append_token_list_token_text(
                        state, token, &mut text,
                    );
                }
                let mut output = state.begin_diagnostic(diagnostic_effects);
                output.print_nl(&text);
                output.end(false);
            }
        }
    }

    /// Transfers semantic diagnostics committed by completed command episodes.
    #[must_use]
    pub fn take_semantic_diagnostics(&mut self) -> Vec<CommandSemanticDiagnostic> {
        std::mem::take(&mut self.semantic_diagnostics)
    }

    /// Reports whether TeX82's alignment-aware `get_next` path is active.
    #[must_use]
    pub fn alignment_scanner_is_active(&self) -> bool {
        self.alignment.active_alignment.is_some()
    }
}
