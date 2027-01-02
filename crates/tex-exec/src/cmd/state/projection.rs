//! Allocation-free views of the authoritative command state.

use super::{CommandSemanticDiagnostic, CommandStateRoots, LiveTokenBuilder};
use crate::cmd::input::{InputLevelId, StoredReplayReason};

impl CommandStateRoots {
    pub(crate) fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(self.input.retained_bytes())
            .saturating_add(
                self.conditions
                    .frames
                    .capacity()
                    .saturating_mul(
                        std::mem::size_of::<crate::cmd::conditionals::ConditionFrame>(),
                    ),
            )
            .saturating_add(
                self.alignment
                    .align_stack
                    .capacity()
                    .saturating_mul(std::mem::size_of::<i32>()),
            )
            .saturating_add(self.alignment.suspended.capacity().saturating_mul(
                std::mem::size_of::<crate::cmd::processor::alignment::SuspendedAlignment>(),
            ))
            .saturating_add(
                self.replay_completions
                    .capacity()
                    .saturating_mul(std::mem::size_of::<super::ReplayCompletionFence>()),
            )
            .saturating_add(
                self.semantic_diagnostics
                    .capacity()
                    .saturating_mul(std::mem::size_of::<CommandSemanticDiagnostic>()),
            )
            .saturating_add(
                self.group_payloads
                    .capacity()
                    .saturating_mul(std::mem::size_of::<super::CommandGroupPayload>()),
            )
            .saturating_add(
                self.aftergroup_payloads
                    .capacity()
                    .saturating_mul(std::mem::size_of::<super::CommandPayload>()),
            )
            .saturating_add(self.named_token_list_pushes.capacity().saturating_mul(
                std::mem::size_of::<(InputLevelId, StoredReplayReason, tex_state::TokenListId)>(),
            ))
            .saturating_add(
                self.transient
                    .builders
                    .capacity()
                    .saturating_mul(std::mem::size_of::<LiveTokenBuilder>()),
            )
            .saturating_add(
                self.transient
                    .rollback_roots
                    .capacity()
                    .saturating_mul(std::mem::size_of::<u64>()),
            )
    }
}
