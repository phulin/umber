use core::cell::Cell;
use std::rc::Rc;
use tex_state::token::{Catcode, OriginId, Token, TracedTokenWord};

use super::{CommandRestoreError, CommandSnapshotCursor, CommandSummary, CommandSummaryError};

fn top_source_slot(command: &crate::cmd::CommandState) -> &crate::cmd::input::SourceSlot {
    command
        .input
        .levels
        .top_source()
        .expect("source row is live")
        .1
}

fn word(ch: char) -> TracedTokenWord {
    TracedTokenWord::pack(
        Token::Char {
            ch,
            cat: Catcode::Other,
        },
        OriginId::UNKNOWN,
    )
}

#[derive(Debug)]
struct CountingOwner {
    clones: Rc<Cell<u32>>,
}

impl Clone for CountingOwner {
    fn clone(&self) -> Self {
        self.clones.set(self.clones.get() + 1);
        Self {
            clones: Rc::clone(&self.clones),
        }
    }
}

fn cursor(seed: u32) -> CommandSnapshotCursor {
    CommandSnapshotCursor::new(seed)
}

#[test]
fn summary_is_a_coarse_owner_plus_fixed_restart_coordinates() {
    let clones = Rc::new(Cell::new(0));
    let summary = CommandSummary::new(
        CountingOwner {
            clones: Rc::clone(&clones),
        },
        cursor(13),
        0xfeed_beef,
        Some(1_024),
        None,
        4_096,
    );
    let cloned = summary.clone();
    let (_owner, restored, profile, anchor, identity, retained_bytes) = cloned.into_parts();

    assert_eq!(clones.get(), 1);
    assert_eq!(restored, cursor(13));
    assert_eq!(profile, 0xfeed_beef);
    assert_eq!(anchor, Some(1_024));
    assert_eq!(identity, None);
    assert_eq!(retained_bytes, 4_096);
}

#[test]
fn cursor_is_only_one_copy_small_timeline_identity() {
    fn assert_copy<T: Copy>() {}

    assert_copy::<CommandSnapshotCursor>();
    assert_eq!(std::mem::size_of::<CommandSnapshotCursor>(), 4);

    let mark = cursor(1);
    assert_eq!(mark.command_journal(), 1);
}

#[test]
fn summary_rejection_names_suspended_attempts_separately() {
    assert_eq!(
        CommandSummaryError::AttemptSuspended.to_string(),
        "the command attempt is owned by a suspension"
    );
    assert_eq!(
        CommandSummaryError::ResourceSuspension.to_string(),
        "a command resource request is pending"
    );
}

#[test]
fn terminal_format_close_discards_macro_replay_without_weakening_named_boundaries() {
    let mut command = crate::cmd::CommandState::default();
    command.transient.active_expansion_depth = 1;

    assert!(!command.named_boundary_is_quiescent());
    assert!(command.format_dump_is_quiescent());

    command.close_format_dump_boundary();

    assert!(command.named_boundary_is_quiescent());
    assert_eq!(command.transient.active_expansion_depth, 0);
}

#[test]
fn retained_summary_restores_the_pre_mutation_command_root() {
    crate::cmd::test_harness::with_universe(|universe| {
        let mut command = crate::cmd::CommandState::default();
        let summary = command
            .publish_summary(universe)
            .expect("quiescent command state publishes");

        command.begin_file_name().expect("filename guard opens");
        assert!(command.name_in_progress());

        let restore = command
            .prepare_summary_restore(&summary, universe)
            .expect("retained root validates");
        command
            .apply_prepared_restore(restore)
            .expect("prepared restore applies to its destination");

        assert!(!command.name_in_progress());
    });
}

#[test]
fn invalid_summary_cursor_leaves_live_command_state_unchanged() {
    crate::cmd::test_harness::with_universe(|universe| {
        let mut command = crate::cmd::CommandState::default();
        let mut summary = command
            .publish_summary(universe)
            .expect("quiescent command state publishes");
        let captured = summary.cursor;
        summary.cursor = CommandSnapshotCursor::new(captured.command_journal() + 1);
        command.begin_file_name().expect("filename guard opens");

        assert!(matches!(
            command.prepare_summary_restore(&summary, universe),
            Err(CommandRestoreError::InvalidCursor)
        ));
        assert!(command.name_in_progress());
    });
}

#[test]
fn foreign_timeline_rejection_leaves_live_command_state_unchanged() {
    crate::cmd::test_harness::with_universe(|universe| {
        let mut source = crate::cmd::CommandState::default();
        let summary = source
            .publish_summary(universe)
            .expect("quiescent command state publishes");
        let mut destination = crate::cmd::CommandState::default();
        destination.begin_file_name().expect("filename guard opens");

        assert!(matches!(
            destination.prepare_summary_restore(&summary, universe),
            Err(CommandRestoreError::ForeignGeneration)
        ));
        assert!(destination.name_in_progress());
    });
}

#[test]
fn prepared_restore_cannot_be_applied_to_a_foreign_command_machine() {
    crate::cmd::test_harness::with_universe(|universe| {
        let mut source = crate::cmd::CommandState::default();
        let summary = source
            .publish_summary(universe)
            .expect("quiescent command state publishes");
        let restore = source
            .prepare_summary_restore(&summary, universe)
            .expect("source validates its summary");
        let mut destination = crate::cmd::CommandState::default();
        destination.begin_file_name().expect("filename guard opens");

        assert!(matches!(
            destination.apply_prepared_restore(restore),
            Err(CommandRestoreError::ForeignGeneration)
        ));
        assert!(destination.name_in_progress());
    });
}

#[test]
fn dropping_a_summary_never_mutates_its_physical_timeline() {
    crate::cmd::test_harness::with_universe(|universe| {
        let mut command = crate::cmd::CommandState::default();
        let summary = command
            .publish_summary(universe)
            .expect("quiescent command state publishes");
        assert_eq!(command.timeline.live_frame_count(), 1);

        command
            .begin_file_name()
            .expect("live command root mutates directly");
        drop(summary);
        assert_eq!(command.timeline.live_frame_count(), 1);
    });
}

#[test]
fn checkpoint_release_removes_its_serial_and_rejects_stale_and_foreign_summaries() {
    crate::cmd::test_harness::with_universe(|universe| {
        let mut command = crate::cmd::CommandState::default();
        let root = command
            .publish_summary(universe)
            .expect("root summary publishes");
        let released = command
            .publish_summary(universe)
            .expect("interior summary publishes");
        let receipt = command
            .release_checkpoint_summary(&released, Some(&released))
            .expect("same-owner release validates");
        assert_eq!(receipt.timeline_frames_live(), 1);
        assert_eq!(receipt.timeline_frames_released(), 1);
        assert!(matches!(
            command.release_checkpoint_summary(&released, None),
            Err(CommandRestoreError::InvalidCursor)
        ));
        assert!(matches!(
            command.prepare_summary_restore(&released, universe),
            Err(CommandRestoreError::InvalidCursor)
        ));
        command
            .prepare_summary_restore(&root, universe)
            .expect("surviving summary remains valid");

        let mut foreign = crate::cmd::CommandState::default();
        let foreign_summary = foreign
            .publish_summary(universe)
            .expect("foreign summary publishes");
        assert!(matches!(
            command.release_checkpoint_summary(&foreign_summary, None),
            Err(CommandRestoreError::ForeignGeneration)
        ));
    });
}

#[test]
fn source_owner_candidate_reject_restores_prior_and_accept_promotes_current() {
    crate::cmd::test_harness::with_universe(|universe| {
        let mut command = crate::cmd::CommandState::default();
        let source = command
            .register_source(crate::cmd::SourceRegistration::new(
                crate::cmd::RegisteredSourceKind::Generated,
                &b"AB"[..],
            ))
            .expect("source registration");
        command
            .open_registered_source(source)
            .expect("source opening");
        let early = command.publish_summary(universe).expect("pre-line summary");
        let mut capabilities = crate::cmd::CommandHostCapabilities::default();
        let mut fuel = crate::cmd::CommandFuelLedger::default();
        let mut diagnostic_effects = tex_state::diagnostic::DiagnosticEffects::new();

        macro_rules! deliver {
            ($command:expr) => {{
                let context = &mut *universe;
                let mut processor = crate::cmd::test_harness::processor(
                    $command,
                    context,
                    &mut capabilities,
                    &mut fuel,
                    &mut diagnostic_effects,
                );
                crate::cmd::test_harness::expect_raw_command(&mut processor)
                    .spelling()
                    .semantic_token()
            }};
        }

        assert_eq!(
            deliver!(&mut command),
            Token::Char {
                ch: 'A',
                cat: Catcode::Letter,
            }
        );

        let mut rejected = command
            .fork_summary(&early, universe, universe)
            .expect("source prefix forks");
        assert_eq!(
            deliver!(&mut rejected),
            Token::Char {
                ch: 'A',
                cat: Catcode::Letter,
            }
        );
        drop(rejected);
        let original_source = top_source_slot(&command);
        assert_eq!(
            original_source
                .cursor
                .line
                .as_ref()
                .map(|line| line.cursor.byte_cursor),
            Some(1)
        );
        assert_eq!(
            deliver!(&mut command),
            Token::Char {
                ch: 'B',
                cat: Catcode::Letter,
            }
        );

        let mut accepted = command
            .fork_summary(&early, universe, universe)
            .expect("source prefix forks again");
        assert_eq!(
            deliver!(&mut accepted),
            Token::Char {
                ch: 'A',
                cat: Catcode::Letter,
            }
        );
        assert_eq!(
            deliver!(&mut accepted),
            Token::Char {
                ch: 'B',
                cat: Catcode::Letter,
            }
        );
    });
}

#[test]
fn surviving_summary_restarts_identically_after_a_newer_summary_is_dropped() {
    crate::cmd::test_harness::with_universe(|universe| {
        let mut command = crate::cmd::CommandState::default();
        let survivor = command
            .publish_summary(universe)
            .expect("surviving summary publishes");
        command.begin_file_name().expect("later state mutates");
        let discarded = command
            .publish_summary(universe)
            .expect("newer summary publishes");

        drop(discarded);
        command
            .restore_summary(&survivor, universe)
            .expect("surviving summary restores");

        assert!(!command.name_in_progress());
    });
}

#[test]
fn stale_cursor_cannot_resolve_through_a_later_summary_owner() {
    crate::cmd::test_harness::with_universe(|universe| {
        let mut command = crate::cmd::CommandState::default();
        let stale = command
            .publish_summary(universe)
            .expect("first summary publishes")
            .cursor();
        let mut later = command
            .publish_summary(universe)
            .expect("later summary publishes");
        later.cursor = stale;
        command.begin_file_name().expect("live state mutates");

        assert!(matches!(
            command.prepare_summary_restore(&later, universe),
            Err(CommandRestoreError::InvalidCursor)
        ));
        assert!(command.name_in_progress());
    });
}

#[test]
fn command_fork_reject_and_accept_preserve_prefix_marks() {
    crate::cmd::test_harness::with_universe(|universe| {
        let mut command = crate::cmd::CommandState::default();
        let owner = command.timeline.owner;
        let early = command
            .publish_summary(universe)
            .expect("early summary publishes");
        {
            let state = &*universe;
            command
                .set_afterassignment(state, word('x'))
                .expect("accepted suffix mutates");
        }
        let later = command
            .publish_summary(universe)
            .expect("later summary publishes");

        let mut rejected = command
            .fork_summary(&early, universe, universe)
            .expect("early command prefix forks");
        {
            let state = &*universe;
            rejected
                .set_afterassignment(state, word('y'))
                .expect("candidate suffix mutates");
        }
        drop(rejected);
        assert_eq!(command.timeline.owner, owner);
        assert!(command.has_afterassignment());
        command
            .prepare_summary_restore(&later, universe)
            .expect("accepted suffix mark stays intact after rejected fork");

        let mut accepted = command
            .fork_summary(&early, universe, universe)
            .expect("same prefix forks again");
        {
            let state = &*universe;
            accepted
                .set_afterassignment(state, word('z'))
                .expect("replacement suffix mutates");
        }
        assert_eq!(accepted.timeline.owner, owner);
        accepted
            .prepare_summary_restore(&early, universe)
            .expect("unchanged prefix mark survives fork");
        assert!(matches!(
            accepted.prepare_summary_restore(&later, universe),
            Err(CommandRestoreError::InvalidCursor)
        ));
    });
}

#[test]
fn far_from_head_command_fork_preserves_rejected_siblings_and_accepted_candidate_marks() {
    crate::cmd::test_harness::with_universe(|universe| {
        let mut command = crate::cmd::CommandState::default();
        let root = command
            .publish_summary(universe)
            .expect("root summary publishes");
        let mut accepted = Vec::new();
        for _ in 0..64 {
            command.begin_file_name().expect("accepted scalar mutates");
            let summary = command
                .publish_summary(universe)
                .expect("accepted summary publishes");
            command.end_file_name();
            accepted.push(summary);
        }
        let selected = accepted[7].clone();
        let later_sibling = accepted[47].clone();

        let mut rejected = command
            .fork_summary(&selected, universe, universe)
            .expect("far accepted suffix detaches");
        rejected.end_file_name();
        let rejected_candidate_mark = rejected
            .publish_summary(universe)
            .expect("candidate mark publishes");
        rejected
            .begin_file_name()
            .expect("candidate scalar mutates");
        drop(rejected);

        command
            .prepare_summary_restore(&later_sibling, universe)
            .expect("later accepted sibling stays intact after rejection");
        assert!(matches!(
            command.prepare_summary_restore(&rejected_candidate_mark, universe),
            Err(CommandRestoreError::InvalidCursor)
        ));

        let mut accepted_command = command
            .fork_summary(&selected, universe, universe)
            .expect("same far prefix forks after rejection");
        accepted_command.end_file_name();
        let accepted_candidate_mark = accepted_command
            .publish_summary(universe)
            .expect("replacement candidate mark publishes");

        accepted_command
            .prepare_summary_restore(&root, universe)
            .expect("unchanged prefix root remains valid");
        accepted_command
            .prepare_summary_restore(&accepted_candidate_mark, universe)
            .expect("post-fork candidate mark remains valid");
        assert!(matches!(
            accepted_command.prepare_summary_restore(&later_sibling, universe),
            Err(CommandRestoreError::InvalidCursor)
        ));
    });
}

#[test]
fn summary_restores_group_and_assignment_payload_roots() {
    crate::cmd::test_harness::with_universe(|universe| {
        let mut command = crate::cmd::CommandState::default();
        {
            let state = &mut *universe;
            command
                .begin_group(state, tex_state::GroupKind::Simple, 7)
                .expect("group opens");
            command
                .save_aftergroup(state, word('a'))
                .expect("aftergroup saved");
            command
                .set_afterassignment(state, word('x'))
                .expect("afterassignment saved");
        }
        let summary = command
            .publish_summary(universe)
            .expect("summary captures payloads");
        {
            let state = &*universe;
            command
                .save_aftergroup(state, word('b'))
                .expect("candidate aftergroup");
            command
                .set_afterassignment(state, word('y'))
                .expect("candidate afterassignment");
        }

        command
            .restore_summary(&summary, universe)
            .expect("summary restores payload roots");
        let state = &mut *universe;
        assert_eq!(
            command.take_afterassignment(state).expect("take summary"),
            Some(word('x'))
        );
        assert_eq!(
            command
                .end_group(state, tex_state::GroupKind::Simple)
                .expect("summary group closes")
                .into_aftergroup(),
            vec![word('a')]
        );
    });
}

#[test]
fn mismatched_payload_snapshot_identity_leaves_live_payloads_unchanged() {
    crate::cmd::test_harness::with_universe(|universe| {
        let mut command = crate::cmd::CommandState::default();
        let mut summary = command
            .publish_summary(universe)
            .expect("summary publishes");
        let captured = summary.cursor;
        summary.cursor = CommandSnapshotCursor::new(captured.command_journal() + 1);
        {
            let state = &*universe;
            command
                .set_afterassignment(state, word('z'))
                .expect("live payload");
        }

        assert!(matches!(
            command.prepare_summary_restore(&summary, universe),
            Err(CommandRestoreError::InvalidCursor)
        ));
        assert!(command.has_afterassignment());
    });
}
