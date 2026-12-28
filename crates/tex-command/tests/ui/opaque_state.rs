use tex_command::{CommandState, CommandStateSnapshot, CommandSummary};

fn inspect_state(state: &CommandState) {
    let _ = &state.input;
}

fn inspect_snapshot<Owner>(snapshot: &CommandStateSnapshot<Owner>) {
    let _ = &snapshot.generation;
}

fn inspect_summary<Owner>(summary: &CommandSummary<Owner>) {
    let _ = &summary.generation;
}

fn main() {}
