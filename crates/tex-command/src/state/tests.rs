use tex_state::token::{Catcode, OriginId, Token, TracedTokenWord};

use super::{CommandGroupError, CommandSemanticDiagnostic, CommandState};
use crate::execution_scratch::ArgumentSetId;
use crate::processor::AlignmentIdentity;
use crate::token_collector::ClassifiedToken;
use crate::{CommandObservation, CommandObserver, InputReason, InputTransition};

fn admit_braced_macro_frame(state: &mut CommandState) -> ArgumentSetId {
    let matching = state.scratch.begin_macro_match().expect("macro match");
    let mut writer = state
        .scratch
        .begin_argument_writer(&matching)
        .expect("argument writer");
    for (token, depth) in [
        (
            Token::Char {
                ch: '[',
                cat: Catcode::BeginGroup,
            },
            1,
        ),
        (
            Token::Char {
                ch: 'x',
                cat: Catcode::Other,
            },
            1,
        ),
        (
            Token::Char {
                ch: ']',
                cat: Catcode::EndGroup,
            },
            0,
        ),
    ] {
        let word = TracedTokenWord::pack(token, OriginId::UNKNOWN);
        assert_eq!(
            state
                .scratch
                .append_argument_token(&mut writer, ClassifiedToken::from_word(word, None), true)
                .expect("argument append"),
            depth
        );
    }
    state
        .scratch
        .publish_argument(writer)
        .expect("argument publication");
    state
        .scratch
        .commit_macro_match(matching)
        .expect("sealed macro frame")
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

#[test]
#[cfg(feature = "profiling")]
fn active_source_lookup_is_one_top_read_at_one_and_4096_replay_levels() {
    fn run(depth: usize) -> ((u64, u64, u64, u64), u64, u64, u64) {
        crate::test_harness::with_universe(|universe| {
            let mut state = CommandState::default();
            let source = state
                .register_source(crate::SourceRegistration::new(
                    crate::RegisteredSourceKind::Generated,
                    std::sync::Arc::<[u8]>::from(&b"x"[..]),
                ))
                .expect("source context fixture source");
            state
                .open_registered_source(source)
                .expect("source context fixture opens");
            let tokens = universe
                .command_context()
                .expect("source context fixture token context")
                .allocate_token_list(&[word('x').token_word()])
                .expect("source context fixture token list");
            for _ in 0..depth {
                state.push_everypar(
                    &universe
                        .command_context()
                        .expect("source context fixture replay context"),
                    tokens.clone(),
                );
            }

            assert_eq!(state.current_file_source_id(), Some(source));
            state.profile_reset_input_source_context_counters();
            let copies_before = state.profile_timeline_counters().full_frame_history_clones;
            let owner = tex_state::measurement::HotCoreAllocationOwner::DeliveryAndScan;
            let before = tex_state::measurement::hot_core_thread_allocation_measurement(owner);
            {
                let _scope = tex_state::measurement::hot_core_allocation_scope(owner);
                for _ in 0..4_096 {
                    std::hint::black_box(state.current_file_source_id());
                }
            }
            let after = tex_state::measurement::hot_core_thread_allocation_measurement(owner);
            let copies_after = state.profile_timeline_counters().full_frame_history_clones;
            (
                state.profile_input_source_context_counters(),
                after.calls - before.calls,
                after.requested_bytes - before.requested_bytes,
                copies_after - copies_before,
            )
        })
    }

    let shallow = run(1);
    let deep = run(4_096);
    assert_eq!(shallow, ((4_096, 0, 0, 0), 0, 0, 0));
    assert_eq!(deep, shallow);
}

#[test]
#[cfg(feature = "profiling")]
fn source_lexer_mutation_borrows_its_checked_slot_once() {
    crate::test_harness::with_universe(|universe| {
        let mut state = CommandState::default();
        let source = state
            .register_source(crate::SourceRegistration::new(
                crate::RegisteredSourceKind::Generated,
                std::sync::Arc::<[u8]>::from(&b"x"[..]),
            ))
            .expect("source lexer fixture source");
        state
            .open_registered_source(source)
            .expect("source lexer fixture opens");
        state.profile_prepare_source_line(13);
        let summary = state
            .publish_summary(universe)
            .expect("source lexer fixture checkpoint");
        state.profile_repeated_source_lex_mutations(1);
        state
            .restore_summary(&summary, universe)
            .expect("source lexer fixture warm restore");

        state.profile_reset_input_source_context_counters();
        let owner = tex_state::measurement::HotCoreAllocationOwner::DeliveryAndScan;
        let before = tex_state::measurement::hot_core_thread_allocation_measurement(owner);
        {
            let _scope = tex_state::measurement::hot_core_allocation_scope(owner);
            state.profile_repeated_source_lex_mutations(4_096);
        }
        let after = tex_state::measurement::hot_core_thread_allocation_measurement(owner);
        assert_eq!(
            state.profile_input_source_context_counters(),
            (0, 0, 0, 4_096)
        );
        assert_eq!(after.calls - before.calls, 0);
        assert_eq!(after.requested_bytes - before.requested_bytes, 0);
    });
}

#[test]
fn semantic_diagnostic_transfer_moves_the_ordered_allocation_without_allocating() {
    let mut state = CommandState::default();
    state
        .semantic_diagnostics
        .push(CommandSemanticDiagnostic::Trace {
            text: "first".to_owned(),
            force_newline: false,
        });
    state
        .semantic_diagnostics
        .push(CommandSemanticDiagnostic::MissingNumber {
            context: "second".to_owned(),
            site: None,
        });
    state
        .semantic_diagnostics
        .push(CommandSemanticDiagnostic::PdfExpansionMessage {
            text: "third".to_owned(),
        });
    let allocation = state.semantic_diagnostics.as_ptr();
    let capacity = state.semantic_diagnostics.capacity();

    #[cfg(feature = "profiling")]
    let owner = tex_state::measurement::HotCoreAllocationOwner::DeliveryAndScan;
    #[cfg(feature = "profiling")]
    let before = tex_state::measurement::hot_core_thread_allocation_measurement(owner);
    let diagnostics;
    {
        #[cfg(feature = "profiling")]
        let _scope = tex_state::measurement::hot_core_allocation_scope(owner);
        diagnostics = state.take_semantic_diagnostics();
    }
    #[cfg(feature = "profiling")]
    let after = tex_state::measurement::hot_core_thread_allocation_measurement(owner);

    #[cfg(feature = "profiling")]
    assert_eq!(after.calls - before.calls, 0);
    #[cfg(feature = "profiling")]
    assert_eq!(after.requested_bytes - before.requested_bytes, 0);
    assert_eq!(diagnostics.as_ptr(), allocation);
    assert_eq!(diagnostics.capacity(), capacity);
    assert!(state.semantic_diagnostics.is_empty());
    assert_eq!(state.semantic_diagnostics.capacity(), 0);
    assert!(matches!(
        &diagnostics[..],
        [
            CommandSemanticDiagnostic::Trace {
                text,
                force_newline: false,
            },
            CommandSemanticDiagnostic::MissingNumber { context, site: None },
            CommandSemanticDiagnostic::PdfExpansionMessage { text: pdf_text },
        ] if text == "first" && context == "second" && pdf_text == "third"
    ));
}

#[derive(Default)]
struct NamedPushObserver(Vec<CommandObservation>);

impl CommandObserver for NamedPushObserver {
    fn committed(&mut self, observation: CommandObservation) {
        self.0.push(observation);
    }
}

#[test]
fn named_token_list_pushes_publish_directly_to_the_optional_observer_in_order() {
    crate::test_harness::with_universe(|universe| {
        let tokens = universe
            .command_context()
            .expect("named-push token context")
            .allocate_token_list(&[word('x').token_word()])
            .expect("named-push token list");
        let mut state = CommandState::default();
        let context = universe
            .command_context()
            .expect("named-push installation context");
        state.push_everypar(&context, tokens.clone());
        state.push_everymath(&context, tokens, false);
        drop(context);

        let mut observer = NamedPushObserver::default();
        let mut diagnostic_effects = tex_state::diagnostic::DiagnosticEffects::new();
        state.publish_named_token_list_pushes(
            &mut universe
                .command_context()
                .expect("named-push publication context"),
            &mut diagnostic_effects,
            Some(&mut observer),
        );

        let reasons: Vec<_> = observer
            .0
            .iter()
            .map(|observation| match observation {
                CommandObservation::Input(record) => {
                    assert_eq!(record.transition, InputTransition::Push);
                    record.reason
                }
                other => panic!("named push emitted non-input observation: {other:?}"),
            })
            .collect();
        assert_eq!(reasons, [InputReason::EveryPar, InputReason::EveryMath]);
        assert!(state.named_token_list_pushes.is_empty());
    });
}

#[cfg(feature = "profiling")]
#[test]
fn unobserved_named_token_list_publication_allocates_nothing_at_depth_4096() {
    crate::test_harness::with_universe(|universe| {
        let tokens = universe
            .command_context()
            .expect("unobserved named-push token context")
            .allocate_token_list(&[word('x').token_word()])
            .expect("unobserved named-push token list");
        let mut state = CommandState::default();
        let context = universe
            .command_context()
            .expect("unobserved named-push installation context");
        for _ in 0..4_096 {
            state.push_everypar(&context, tokens.clone());
        }
        drop(context);

        let owner = tex_state::measurement::HotCoreAllocationOwner::EvidencePublication;
        let before = tex_state::measurement::hot_core_thread_allocation_measurement(owner);
        let mut diagnostic_effects = tex_state::diagnostic::DiagnosticEffects::new();
        {
            let _scope = tex_state::measurement::hot_core_allocation_scope(owner);
            state.publish_named_token_list_pushes(
                &mut universe
                    .command_context()
                    .expect("unobserved named-push publication context"),
                &mut diagnostic_effects,
                None,
            );
        }
        let after = tex_state::measurement::hot_core_thread_allocation_measurement(owner);

        assert_eq!(after.calls - before.calls, 0);
        assert_eq!(after.requested_bytes - before.requested_bytes, 0);
        assert!(state.named_token_list_pushes.is_empty());
    });
}

#[test]
fn operation_rollback_discards_nested_brace_argument_facts_with_the_frame() {
    let mut state = CommandState::default();
    let depth = state.scratch_macro_depth();
    let _frame = admit_braced_macro_frame(&mut state);
    assert_eq!(state.scratch.frame_len(), 1);

    state.rollback_scratch_to(depth);
    assert!(state.scratch.is_quiescent());
}

#[test]
fn warmed_parameterless_macro_rows_copy_only_compact_definition_keys() {
    crate::test_harness::with_universe(|universe| {
        let definition = universe
            .allocate_definition(&[], &[])
            .expect("empty macro definition");
        let name = universe.intern("ownerprobe").expect("macro name").symbol();
        let context = universe.command_context().expect("command context");
        let mut state = CommandState::default();

        let mut run = |activations: u64| {
            let retained_before = tex_state::definition_retain_count();
            for _ in 0..activations {
                let level = state.push_macro_activation(
                    name,
                    context
                        .admit_macro_body(definition)
                        .expect("resident macro body")
                        .2,
                    None,
                    OriginId::UNKNOWN,
                );
                let body = state
                    .input
                    .levels
                    .last()
                    .and_then(crate::input::InputLevel::macro_body)
                    .expect("live macro body");
                assert_eq!(body.body.definition_ref().semantic_owner_count(), 0);
                assert!(
                    state
                        .input
                        .levels
                        .last()
                        .is_some_and(|level| level.macro_body().is_some())
                );
                assert_eq!(state.scratch.frame_len(), 0);
                let retained_before_context = tex_state::definition_retain_count();
                assert!(state.output_open_context(&context).contains("ownerprobe"));
                assert_eq!(
                    tex_state::definition_retain_count(),
                    retained_before_context,
                    "context projection borrows the activation definition"
                );
                state
                    .retire_exhausted_input(level)
                    .expect("empty macro body retirement");
                assert_eq!(definition.semantic_owner_count(), 0);
            }
            assert_eq!(
                tex_state::definition_retain_count() - retained_before,
                0,
                "compact definition keys do not retain per-definition owners"
            );
        };

        // Warm every reusable activation/input/scratch lane before measuring.
        run(1);
        run(1);
        run(4_096);
    });
}

#[test]
fn alignment_state_restores_outer_running_depth_after_nested_lifecycle() {
    crate::test_harness::with_universe(|_universe| {
        let mut state = CommandState::default();
        let outer = AlignmentIdentity::new(1);
        let inner = AlignmentIdentity::new(2);
        state.begin_alignment(outer);
        state.suspend_alignment(outer).expect("suspend outer");
        state.begin_alignment(inner);
        state.finish_alignment(inner).expect("finish inner");
        state.resume_alignment(outer).expect("resume outer");
        state.finish_alignment(outer).expect("finish outer");
        assert_eq!(state.alignment.align_state, 1_000_000);
    });
}

#[test]
fn default_command_state_is_quiescent_at_a_cold_summary_boundary() {
    crate::test_harness::with_universe(|_universe| {
        let state = CommandState::default();
        assert!(state.scanner.is_quiescent());
        assert!(state.input.levels.is_empty());
    });
}

#[test]
fn nested_group_payloads_restore_exact_save_order() {
    crate::test_harness::with_universe(|universe| {
        let mut command = CommandState::default();
        let mut state = universe.command_context().expect("admitted state");
        command
            .begin_group(&mut state, tex_state::GroupKind::Simple, 1)
            .expect("outer group");
        command.save_aftergroup(&state, word('a')).expect("outer a");
        command.save_aftergroup(&state, word('b')).expect("outer b");
        let outer_projection = command.aftergroup_save_stack_projection();
        assert_eq!(outer_projection.0, 2);
        assert!(outer_projection.1.is_some());
        command
            .begin_group(&mut state, tex_state::GroupKind::Math, 2)
            .expect("inner group");
        command.save_aftergroup(&state, word('c')).expect("inner c");
        command.save_aftergroup(&state, word('d')).expect("inner d");
        let nested_projection = command.aftergroup_save_stack_projection();
        assert_eq!(nested_projection.0, 4);
        assert!(nested_projection.1 > outer_projection.1);

        assert_eq!(
            command
                .end_group(&mut state, tex_state::GroupKind::Math)
                .expect("inner closes")
                .into_aftergroup(),
            vec![word('c'), word('d')]
        );
        assert_eq!(
            command.aftergroup_save_stack_projection(),
            outer_projection,
            "closing the inner level restores the outer ordering owner"
        );
        assert_eq!(
            command
                .end_group(&mut state, tex_state::GroupKind::Simple)
                .expect("outer closes")
                .into_aftergroup(),
            vec![word('a'), word('b')]
        );
    });
}

#[test]
fn stale_state_group_rejection_precedes_payload_mutation() {
    crate::test_harness::with_universe(|universe| {
        let mut command = CommandState::default();
        let mut state = universe.command_context().expect("admitted state");
        state
            .begin_group(tex_state::GroupKind::Simple, 1)
            .expect("bypass creates stale state");

        assert_eq!(
            command.set_afterassignment(&state, word('x')),
            Err(CommandGroupError::StaleGroupState)
        );
        assert!(!command.has_afterassignment());
    });
}
