//! Resident command episodes and typed cold-operation boundaries.

use super::*;

/// The small command-delivery choice at the front of one operation.
pub(super) enum OperationDelivery {
    Replay,
    /// The caller-owned command episode contains the sole live command and
    /// its compact delivery coordinates.
    Command,
    /// Ordinary application completed in the admitted command context.
    AppliedDirect(Option<ExecError>),
    /// Ordinary preflight completed delivery and scanning in its admitted
    /// context; the adjacent typed slot contains the cold operation.
    ResidentCold,
}

#[derive(Clone, Debug)]
pub(super) enum LeaderGlueResult {
    Payload {
        kind: GlueKind,
        payload: LeaderPayload,
    },
    Register {
        kind: GlueKind,
        index: u16,
        copy: bool,
    },
}

/// Caller-owned storage for the scanned operation leaf.
pub(super) type ColdOperationSlot = Option<ColdOperation>;

pub(super) struct ColdExecutionEpisode<'operation> {
    pub(super) operation: &'operation mut ColdOperation,
    pub(super) alignment_preamble: Option<PreparedAlignmentPreamble>,
    pub(super) font_resource: Option<tex_command::FontResource>,
    pub(super) output_start: OperationOutputStart,
}

pub(super) enum TypedOperationError {
    Preparation(ExecError),
    Application(ExecError),
}

impl TypedOperationError {
    pub(super) fn into_exec_error(self) -> ExecError {
        match self {
            Self::Preparation(error) | Self::Application(error) => error,
        }
    }
}

/// Resident delivery state for one command attempt.
#[derive(Default)]
pub(super) struct CommandEpisode {
    pub(super) command: Option<tex_command::CurrentCommand>,
    pub(super) cursor: Option<tex_command::CommandDeliveryCursor>,
    pub(super) source_role: Option<tex_command::SourceRole>,
}

impl CommandEpisode {
    pub(super) fn admit_settled(
        &mut self,
        command: tex_command::CurrentCommand,
        cursor: Option<tex_command::CommandDeliveryCursor>,
    ) {
        assert!(self.command.replace(command).is_none());
        self.cursor = cursor;
    }

    pub(super) fn current(&self) -> &tex_command::CurrentCommand {
        self.command
            .as_ref()
            .expect("live operation frame owns its admitted command")
    }

    pub(super) fn current_option(&self) -> Option<&tex_command::CurrentCommand> {
        self.command.as_ref()
    }

    pub(super) fn take_current(&mut self) -> tex_command::CurrentCommand {
        self.command
            .take()
            .expect("live operation frame owns its admitted command")
    }

    pub(super) fn replace_current(&mut self, command: tex_command::CurrentCommand) {
        self.command = Some(command);
    }

    pub(super) fn discard_resident_command(&mut self) {
        self.command = None;
    }

    pub(super) fn clear_preflight(&mut self) {
        self.command = None;
        self.cursor = None;
    }

    pub(super) fn retain_source_role(&mut self) {
        self.source_role = self
            .current_option()
            .and_then(tex_command::CurrentCommand::active_source_role);
    }

    pub(super) fn operation_source_role(&self) -> Option<tex_command::SourceRole> {
        self.current_option()
            .and_then(tex_command::CurrentCommand::active_source_role)
            .or(self.source_role)
    }

    pub(super) fn clear_operation_origin(&mut self) {
        self.source_role = None;
    }

    pub(super) fn assert_empty(&self) {
        assert!(
            self.command.is_none() && self.cursor.is_none() && self.source_role.is_none(),
            "one command attempt owns one empty operation frame"
        );
    }
}

impl std::ops::Deref for CommandEpisode {
    type Target = tex_command::CurrentCommand;

    fn deref(&self) -> &Self::Target {
        self.current()
    }
}

pub(super) fn retain_cold_operation(
    _frame: &mut CommandEpisode,
    cold: &mut ColdOperationSlot,
    operation: ColdOperation,
) -> Result<(), ExecError> {
    write_cold_scan!(cold, operation);
    Ok(())
}
