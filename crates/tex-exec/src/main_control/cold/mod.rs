//! Typed cold-command boundary for main control.
//!
//! Ranked commands remain in the persistent interpreter's direct hot path.
//! This module owns only uncommon operations whose operands or semantic work
//! are large enough to justify crossing a typed borrow barrier.

mod alignment;
mod apply;
mod operation;
mod pdf;
mod scan;
mod support;

#[cfg(test)]
pub(super) use alignment::detached_showgroups;
pub(super) use apply::{enter_group, leave_group_payloads};
pub(super) use operation::*;
pub(super) use pdf::*;
pub(super) use scan::scan as scan_cold_operation;
pub(super) use scan::{partoken_context_replays, report_incomplete_conditions, scan_off_save};
pub(super) use support::*;

pub(super) type ColdOperationSlot = Option<ColdOperation>;

/// Temporary stack slot holding a delivered command while `cold/scan.rs`
/// scans its operands. Removed when `cold/scan.rs` is retired.
#[derive(Default)]
pub(super) struct ScannedCommand(pub(super) Option<tex_command::CurrentCommand>);

impl ScannedCommand {
    pub(super) fn new(command: tex_command::CurrentCommand) -> Self {
        Self(Some(command))
    }

    pub(super) fn current(&self) -> &tex_command::CurrentCommand {
        self.0
            .as_ref()
            .expect("scanned command slot owns its delivered command")
    }

    pub(super) fn take_current(&mut self) -> tex_command::CurrentCommand {
        self.0
            .take()
            .expect("scanned command slot owns its delivered command")
    }

    pub(super) fn replace_current(&mut self, command: tex_command::CurrentCommand) {
        self.0 = Some(command);
    }
}

impl std::ops::Deref for ScannedCommand {
    type Target = tex_command::CurrentCommand;

    fn deref(&self) -> &Self::Target {
        self.current()
    }
}

pub(super) fn retain_cold_operation(
    _command: &mut ScannedCommand,
    cold: &mut ColdOperationSlot,
    operation: ColdOperation,
) -> Result<(), crate::ExecError> {
    assert!(cold.is_none(), "one operation owns one cold leaf");
    *cold = Some(operation);
    Ok(())
}
