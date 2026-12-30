use tex_state::meaning::Meaning;
use tex_state::token::{Catcode, OriginId, Token, TokenWord, TracedTokenWord};

use crate::input::{
    PackedTokenSpanHandle, ReplayTrace, RetirementBehavior, StoredReplayReason, TokenBehavior,
};
use crate::{
    AlignmentIdentity, CommandDeliveryBoundary, CommandHostCapabilities, CommandObservation,
    CommandObserver, CommandState, DeliveryStatus, InputReason, InputTransition,
};

#[derive(Default)]
struct RecordingObserver {
    observations: Vec<CommandObservation>,
}

impl CommandObserver for RecordingObserver {
    fn committed(&mut self, observation: CommandObservation) {
        self.observations.push(observation);
    }
}

#[test]
fn replay_completion_is_published_by_its_direct_retirement() {
    crate::test_harness::with_universe(|universe| {
        let token = Token::Char {
            ch: 'x',
            cat: Catcode::Letter,
        };
        let tokens = universe
            .allocate_token_list(&[TokenWord::pack(token)])
            .expect("replay token list");
        let mut command = CommandState::default();
        let episode = {
            let context = universe.command_context().expect("command context");
            command.push_discretionary_episode(&context, tokens)
        };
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
        let mut destination = None;

        assert_eq!(
            processor
                .get_x_token_with_replay_completion_into(&mut destination)
                .expect("replay token"),
            DeliveryStatus::Command
        );
        assert_eq!(
            destination
                .take()
                .expect("replay command")
                .spelling()
                .semantic_token(),
            token
        );
        assert_eq!(
            processor
                .get_x_token_with_replay_completion_into(&mut destination)
                .expect("replay completion"),
            DeliveryStatus::ReplayCompleted(episode)
        );
        assert!(destination.is_none());
    });
}

#[test]
fn stack_conservation_remains_an_explicit_counted_retirement_branch() {
    crate::test_harness::with_universe(|universe| {
        let mut command = CommandState::default();
        for _ in 0..2 {
            command.push_token_level(
                PackedTokenSpanHandle::transient([]),
                TokenBehavior::Ordinary,
                RetirementBehavior::Pop,
                ReplayTrace::Inserted,
            );
        }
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

        processor
            .conserve_input_stack()
            .expect("explicit conservation drains exhausted levels");

        assert_eq!(processor.command.input_level_count(), 0);
    });
}

#[test]
fn in_place_retirement_preserves_semantic_transition_order() {
    crate::test_harness::with_universe(|universe| {
        let token = Token::Char {
            ch: 'x',
            cat: Catcode::Letter,
        };
        let mut command = CommandState::default();
        crate::test_harness::push(&mut command, [token]);
        command.push_token_level(
            PackedTokenSpanHandle::transient([]),
            TokenBehavior::Ordinary,
            RetirementBehavior::Pop,
            ReplayTrace::Stored(StoredReplayReason::EveryPar),
        );
        command.push_token_level(
            PackedTokenSpanHandle::transient([]),
            TokenBehavior::Ordinary,
            RetirementBehavior::Pop,
            ReplayTrace::BackedUp,
        );
        command.push_token_level(
            PackedTokenSpanHandle::transient([]),
            TokenBehavior::Recovery,
            RetirementBehavior::Pop,
            ReplayTrace::Inserted,
        );
        let mut capabilities = CommandHostCapabilities::default();
        let mut fuel = crate::CommandFuelLedger::default();
        let mut diagnostic_effects = tex_state::diagnostic::DiagnosticEffects::new();
        let mut observer = RecordingObserver::default();
        let mut context = universe.command_context().expect("command context");
        let mut destination = None;
        {
            let mut processor = crate::test_harness::processor(
                &mut command,
                &mut context,
                &mut capabilities,
                &mut fuel,
                &mut diagnostic_effects,
            )
            .with_observer(&mut observer);
            assert_eq!(
                processor
                    .get_next_into(&mut destination)
                    .expect("delivery after retirements"),
                DeliveryStatus::Command
            );
        }

        let reasons = observer
            .observations
            .iter()
            .filter_map(|observation| match observation {
                CommandObservation::Input(record)
                    if record.transition == InputTransition::Retire =>
                {
                    Some(record.reason)
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(
            reasons,
            [
                InputReason::Recovery,
                InputReason::Backup,
                InputReason::EveryPar
            ]
        );
        assert_eq!(
            destination
                .expect("delivered command")
                .spelling()
                .semantic_token(),
            token
        );
    });
}

#[test]
fn awaiting_v_template_retires_in_resident_delivery_before_parent_token() {
    crate::test_harness::with_universe(|universe| {
        let token = Token::Char {
            ch: 'x',
            cat: Catcode::Letter,
        };
        let mut command = CommandState::default();
        crate::test_harness::push(&mut command, [token]);
        command.push_token_level(
            PackedTokenSpanHandle::transient([]),
            TokenBehavior::VTemplate,
            RetirementBehavior::AwaitingVTemplateRetirement,
            ReplayTrace::VTemplate,
        );
        let mut capabilities = CommandHostCapabilities::default();
        let mut fuel = crate::CommandFuelLedger::default();
        let mut diagnostic_effects = tex_state::diagnostic::DiagnosticEffects::new();
        let mut observer = RecordingObserver::default();
        let mut context = universe.command_context().expect("command context");
        let mut destination = None;
        {
            let mut processor = crate::test_harness::processor(
                &mut command,
                &mut context,
                &mut capabilities,
                &mut fuel,
                &mut diagnostic_effects,
            )
            .with_observer(&mut observer);
            assert_eq!(
                processor
                    .get_next_into(&mut destination)
                    .expect("delivery after awaiting v-template"),
                DeliveryStatus::Command
            );
        }

        let retirement_reasons = observer
            .observations
            .iter()
            .filter_map(|observation| match observation {
                CommandObservation::Input(record)
                    if record.transition == InputTransition::Retire =>
                {
                    Some(record.reason)
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(retirement_reasons, [InputReason::AlignmentVTemplate]);
        assert_eq!(
            destination
                .expect("parent command delivered after v-template retirement")
                .spelling()
                .semantic_token(),
            token
        );
    });
}

#[test]
fn processor_episode_borrows_generation_and_delivers_one_current_command() {
    crate::test_harness::with_universe(|universe| {
        let token = Token::Char {
            ch: 'x',
            cat: Catcode::Letter,
        };
        let mut command = CommandState::default();
        crate::test_harness::push(&mut command, [token]);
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

        let delivered = crate::test_harness::expect_expanded_command(&mut processor);
        assert_eq!(delivered.spelling().semantic_token(), token);
        assert_eq!(
            delivered.meaning(),
            Meaning::CharToken {
                ch: 'x',
                cat: Catcode::Letter,
            }
        );
        {
            let mut destination = None;
            assert_eq!(
                processor.get_x_token_into(&mut destination).expect("end"),
                crate::DeliveryStatus::End
            );
            assert!(destination.is_none());
        };
    });
}

#[test]
fn unobserved_resident_delivery_leaves_sequence_metadata_untouched() {
    crate::test_harness::with_universe(|universe| {
        let tokens = [
            Token::Char {
                ch: 'a',
                cat: Catcode::Letter,
            },
            Token::Char {
                ch: 'b',
                cat: Catcode::Letter,
            },
        ];
        let mut command = CommandState::default();
        crate::test_harness::push(&mut command, tokens);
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

        assert_eq!(processor.next_delivery_sequence, 0);
        assert_eq!(
            processor.delivery_authority,
            super::DeliveryAuthority::Unavailable
        );
        for token in tokens {
            assert_eq!(
                crate::test_harness::expect_token_command(&mut processor)
                    .spelling()
                    .semantic_token(),
                token
            );
            assert_eq!(processor.next_delivery_sequence, 0);
            assert_eq!(
                processor.delivery_authority,
                super::DeliveryAuthority::Resident
            );
        }
    });
}

#[test]
fn direct_source_delivery_uses_one_explicit_freshness_authority() {
    crate::test_harness::with_universe(|universe| {
        let mut command = CommandState::default();
        let source = command
            .register_source(crate::SourceRegistration::new(
                crate::RegisteredSourceKind::Generated,
                &b"ab"[..],
            ))
            .expect("source registration");
        command
            .open_registered_source(source)
            .expect("source opening");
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

        let first = crate::test_harness::expect_token_command(&mut processor);
        assert!(matches!(
            processor.delivery_authority,
            super::DeliveryAuthority::Explicit(_)
        ));
        let stale = first.copy_for_backup();
        let second = crate::test_harness::expect_token_command(&mut processor);
        assert_ne!(first.delivery_stamp(), second.delivery_stamp());
        assert!(matches!(
            processor.delivery_authority,
            super::DeliveryAuthority::Explicit(_)
        ));
        assert_eq!(
            processor.back_input(stale),
            Err(crate::CommandError::StaleDelivery)
        );
        processor
            .back_input(second)
            .expect("latest source command remains fresh");
        assert_eq!(
            processor.delivery_authority,
            super::DeliveryAuthority::Unavailable
        );
    });
}

#[test]
fn destination_raw_delivery_mints_fresh_stamps_and_reverses_backup_once() {
    crate::test_harness::with_universe(|universe| {
        let brace = Token::Char {
            ch: '{',
            cat: Catcode::BeginGroup,
        };
        let mut command = CommandState::default();
        crate::test_harness::push(&mut command, [brace]);
        let initial_align_state = command.alignment.align_state;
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

        let mut first = None;
        assert_eq!(
            processor.get_next_into(&mut first).expect("first delivery"),
            DeliveryStatus::Command
        );
        let first = first.expect("first command");
        let first_stamp = first.delivery_stamp();
        let stale_copy = first.copy_for_backup();
        assert_eq!(
            processor.command.alignment.align_state,
            initial_align_state + 1
        );

        processor.back_input(first).expect("first backup");
        assert_eq!(processor.command.alignment.align_state, initial_align_state);
        assert_eq!(
            processor.back_input(stale_copy),
            Err(crate::CommandError::StaleDelivery)
        );
        assert_eq!(processor.command.alignment.align_state, initial_align_state);

        let mut replay = None;
        assert_eq!(
            processor
                .get_next_into(&mut replay)
                .expect("backup redelivery"),
            DeliveryStatus::Command
        );
        let replay = replay.expect("replayed command");
        assert_eq!(replay.spelling().semantic_token(), brace);
        assert_ne!(replay.delivery_stamp(), first_stamp);
        assert_eq!(
            processor.command.alignment.align_state,
            initial_align_state + 1
        );
    });
}

#[test]
fn saved_futurelet_and_post_next_deliveries_keep_exact_backup_freshness() {
    crate::test_harness::with_universe(|universe| {
        let first_token = Token::Char {
            ch: 'a',
            cat: Catcode::Letter,
        };
        let second_token = Token::Char {
            ch: 'b',
            cat: Catcode::Letter,
        };
        let mut command = CommandState::default();
        crate::test_harness::push(&mut command, [first_token, second_token]);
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

        let first = crate::test_harness::expect_token_command(&mut processor);
        let saved_first = first.copy_for_backup();
        let second = crate::test_harness::expect_token_command(&mut processor);
        assert_eq!(
            processor.back_input(first),
            Err(crate::CommandError::StaleDelivery),
            "a later raw delivery invalidates ordinary backup"
        );

        processor
            .back_input(second)
            .expect("fresh second delivery backs up");
        processor
            .back_input_saved(saved_first)
            .expect("TeX82 §326 saved first token backs up without freshness");
        assert_eq!(
            crate::test_harness::expect_token_command(&mut processor)
                .spelling()
                .semantic_token(),
            first_token
        );
        assert_eq!(
            crate::test_harness::expect_token_command(&mut processor)
                .spelling()
                .semantic_token(),
            second_token
        );
    });
}

#[test]
fn cursor_resume_rejects_delivery_until_retained_command_is_readmitted() {
    crate::test_harness::with_universe(|universe| {
        let token = Token::Char {
            ch: 'r',
            cat: Catcode::Letter,
        };
        let mut command = CommandState::default();
        crate::test_harness::push(&mut command, [token]);
        let mut capabilities = CommandHostCapabilities::default();
        let mut fuel = crate::CommandFuelLedger::default();
        let mut diagnostic_effects = tex_state::diagnostic::DiagnosticEffects::new();
        let mut context = universe.command_context().expect("command context");

        let (delivered, cursor) = {
            let mut processor = crate::test_harness::processor(
                &mut command,
                &mut context,
                &mut capabilities,
                &mut fuel,
                &mut diagnostic_effects,
            );
            let delivered = crate::test_harness::expect_token_command(&mut processor);
            let cursor = processor.delivery_cursor();
            (delivered, cursor)
        };
        let stale_copy = delivered.copy_for_backup();

        {
            let mut processor = crate::test_harness::processor(
                &mut command,
                &mut context,
                &mut capabilities,
                &mut fuel,
                &mut diagnostic_effects,
            );
            processor.resume_delivery_cursor(cursor);
            assert_eq!(
                processor.back_input(stale_copy),
                Err(crate::CommandError::StaleDelivery),
                "cursor-only resume admits no current command"
            );
        }

        let mut processor = crate::test_harness::processor(
            &mut command,
            &mut context,
            &mut capabilities,
            &mut fuel,
            &mut diagnostic_effects,
        );
        processor.resume_delivery_cursor(cursor);
        processor.resume_current_command(&delivered);
        processor
            .back_input(delivered)
            .expect("retained current command is explicitly readmitted");
        assert_eq!(
            processor.delivery_authority,
            super::DeliveryAuthority::Unavailable
        );
    });
}

#[test]
fn resident_stopper_stamp_retires_exact_level_and_invalidates_freshness() {
    crate::test_harness::with_universe(|universe| {
        crate::install_tex82_unexpandable_primitives(universe);
        let endwrite = universe.primitive_token("endwrite").expect("write stopper");
        let mut command = CommandState::default();
        crate::test_harness::push(&mut command, [endwrite]);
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

        let stopper = crate::test_harness::expect_token_command(&mut processor);
        let stale = stopper.copy_for_backup();
        processor
            .retire_delivery_level(stopper.delivery_stamp())
            .expect("resident stamp retires its exact exhausted level");
        assert_eq!(
            processor.delivery_authority,
            super::DeliveryAuthority::Unavailable
        );
        assert_eq!(
            processor.back_input(stale),
            Err(crate::CommandError::StaleDelivery)
        );
    });
}

#[test]
fn scalar_and_surface_alignment_handoffs_consume_coordinate_freshness() {
    crate::test_harness::with_universe(|universe| {
        let tab = Token::Char {
            ch: '&',
            cat: Catcode::AlignmentTab,
        };
        let empty_template = universe
            .command_context()
            .expect("template context")
            .allocate_token_list(&[])
            .expect("empty v-template");
        let mut capabilities = CommandHostCapabilities::default();
        let mut fuel = crate::CommandFuelLedger::default();
        let mut diagnostic_effects = tex_state::diagnostic::DiagnosticEffects::new();

        let mut scalar_command = CommandState::default();
        let scalar_alignment = AlignmentIdentity::new(31);
        scalar_command.begin_alignment(scalar_alignment);
        scalar_command
            .begin_prepared_alignment_cell(
                scalar_alignment,
                crate::PreparedAlignmentCellTemplates {
                    u_template: None,
                    v_template: empty_template.clone(),
                },
            )
            .expect("scalar active cell");
        scalar_command
            .install_alignment_omit_cell_template(scalar_alignment)
            .expect("scalar cell base");
        crate::test_harness::push(&mut scalar_command, [tab]);
        {
            let mut context = universe.command_context().expect("scalar context");
            let mut processor = crate::test_harness::processor(
                &mut scalar_command,
                &mut context,
                &mut capabilities,
                &mut fuel,
                &mut diagnostic_effects,
            );
            let mut destination = None;
            assert_eq!(
                processor
                    .get_next_with_replay_completion_into(&mut destination)
                    .expect("scalar delimiter delivery"),
                DeliveryStatus::Command
            );
            let delimiter = destination.expect("scalar delimiter filled caller slot");
            assert!(matches!(
                delimiter.alignment_adjustment(),
                super::AlignmentDeliveryAdjustment::Delimiter(_)
            ));
            processor
                .begin_scalar_alignment_v_template(&delimiter)
                .expect("fresh scalar delimiter handoff");
            assert_eq!(
                processor.delivery_authority,
                super::DeliveryAuthority::Unavailable
            );
            assert_eq!(
                processor.begin_scalar_alignment_v_template(&delimiter),
                Err(crate::CommandError::StaleDelivery)
            );
        }

        let mut surface_command = CommandState::default();
        let surface_alignment = AlignmentIdentity::new(32);
        surface_command.begin_alignment(surface_alignment);
        surface_command
            .begin_prepared_alignment_cell(
                surface_alignment,
                crate::PreparedAlignmentCellTemplates {
                    u_template: None,
                    v_template: empty_template,
                },
            )
            .expect("surface active cell");
        surface_command
            .install_alignment_omit_cell_template(surface_alignment)
            .expect("surface cell base");
        crate::test_harness::push(&mut surface_command, [tab]);
        let mut context = universe.command_context().expect("surface context");
        let mut processor = crate::test_harness::processor(
            &mut surface_command,
            &mut context,
            &mut capabilities,
            &mut fuel,
            &mut diagnostic_effects,
        );
        let mut destination = None;
        let status = processor
            .get_x_alignment_delivery_into(false, &mut destination)
            .expect("surface delimiter delivery");
        assert_eq!(status, crate::DeliveryStatus::AlignmentEndTemplate);
        let event = crate::AlignmentDeliveryEvent::EndTemplate(
            destination.expect("surface delimiter initializes caller slot"),
        );
        let stale_event = match &event {
            crate::AlignmentDeliveryEvent::EndTemplate(delimiter) => {
                crate::AlignmentDeliveryEvent::EndTemplate(delimiter.copy_for_backup())
            }
            crate::AlignmentDeliveryEvent::ClosingBrace(_) => {
                panic!("surface control expects end-template")
            }
        };
        processor
            .begin_alignment_v_template(surface_alignment, event)
            .expect("fresh surface delimiter handoff");
        assert_eq!(
            processor.delivery_authority,
            super::DeliveryAuthority::Unavailable
        );
        assert_eq!(
            processor.begin_alignment_v_template(surface_alignment, stale_event),
            Err(crate::CommandError::StaleDelivery)
        );
    });
}

#[test]
fn failed_raw_delivery_clears_its_partially_written_final_slot() {
    crate::test_harness::with_universe(|universe| {
        let mut command = CommandState::default();
        // A parameter reference without an active macro frame is malformed.
        // Raw delivery writes it before replay validation discovers that fact.
        crate::test_harness::push(&mut command, [Token::Param(1)]);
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
        let mut destination = None;

        assert!(matches!(
            processor.get_next_into(&mut destination),
            Err(crate::CommandError::InputInvariant(_))
        ));
        assert!(destination.is_none());
        assert_eq!(
            processor.delivery_authority,
            super::DeliveryAuthority::Unavailable
        );
    });
}

#[test]
fn ordinary_raw_delivery_bypasses_out_parameter_interception() {
    crate::test_harness::with_universe(|universe| {
        let mut command = CommandState::default();
        let source = command
            .register_source(crate::SourceRegistration::new(
                crate::RegisteredSourceKind::Generated,
                &b"ab"[..],
            ))
            .expect("source registration");
        command
            .open_registered_source(source)
            .expect("source opening");
        let mut capabilities = CommandHostCapabilities::default();
        let mut fuel = crate::CommandFuelLedger::default();
        let mut diagnostic_effects = tex_state::diagnostic::DiagnosticEffects::new();
        let mut context = universe.command_context().expect("command context");
        {
            let mut processor = crate::test_harness::processor(
                &mut command,
                &mut context,
                &mut capabilities,
                &mut fuel,
                &mut diagnostic_effects,
            );
            assert_eq!(
                crate::test_harness::expect_raw_command(&mut processor)
                    .spelling()
                    .semantic_token(),
                Token::Char {
                    ch: 'a',
                    cat: Catcode::Letter,
                }
            );
            assert_eq!(
                crate::test_harness::expect_raw_command(&mut processor)
                    .spelling()
                    .semantic_token(),
                Token::Char {
                    ch: 'b',
                    cat: Catcode::Letter,
                }
            );
        }

        let ordinary = Token::Char {
            ch: 't',
            cat: Catcode::Letter,
        };
        let mut command = CommandState::default();
        crate::test_harness::push(&mut command, [ordinary, Token::Param(1)]);
        let mut processor = crate::test_harness::processor(
            &mut command,
            &mut context,
            &mut capabilities,
            &mut fuel,
            &mut diagnostic_effects,
        );
        assert_eq!(
            crate::test_harness::expect_raw_command(&mut processor)
                .spelling()
                .semantic_token(),
            ordinary
        );
        let mut destination = None;
        assert!(processor.get_next_into(&mut destination).is_err());
        assert!(destination.is_none());
    });
}

#[test]
fn raw_observation_follows_alignment_and_borrows_direct_source_provenance() {
    crate::test_harness::with_universe(|universe| {
        universe
            .assign_code(
                tex_state::env::CodeTableKind::Catcode,
                '{',
                i64::from(Catcode::BeginGroup as u8),
                tex_state::env::AssignmentScope::Global,
            )
            .expect("opening-brace catcode");
        let mut command = CommandState::default();
        command.begin_alignment(AlignmentIdentity::new(7));
        let source = command
            .register_source(
                crate::SourceRegistration::new(crate::RegisteredSourceKind::Generated, &b"{"[..])
                    .with_name("raw-order.tex"),
            )
            .expect("source registration");
        command
            .open_registered_source(source)
            .expect("source opening");
        let mut capabilities = CommandHostCapabilities::default();
        let mut fuel = crate::CommandFuelLedger::default();
        let mut diagnostic_effects = tex_state::diagnostic::DiagnosticEffects::new();
        let mut observer = RecordingObserver::default();
        let (stamp, source_range, source_location) = {
            let mut context = universe.command_context().expect("command context");
            let mut processor = crate::test_harness::processor(
                &mut command,
                &mut context,
                &mut capabilities,
                &mut fuel,
                &mut diagnostic_effects,
            )
            .with_observer(&mut observer);

            let mut destination = None;
            assert_eq!(
                processor
                    .get_next_into(&mut destination)
                    .expect("raw delivery"),
                DeliveryStatus::Command
            );
            let delivered = destination.as_ref().expect("delivered command");
            let provenance = processor
                .source_provenance(delivered)
                .expect("source provenance");
            (
                delivered.delivery_stamp(),
                provenance.range(),
                provenance.location(),
            )
        };

        let alignment_index = observer
            .observations
            .iter()
            .position(|observation| {
                matches!(
                    observation,
                    CommandObservation::Alignment(record)
                        if record.transition == "begin_group"
                )
            })
            .expect("alignment observation");
        let (raw_index, raw) = observer
            .observations
            .iter()
            .enumerate()
            .find_map(|(index, observation)| match observation {
                CommandObservation::Command(record)
                    if record.boundary == CommandDeliveryBoundary::Raw =>
                {
                    Some((index, record))
                }
                _ => None,
            })
            .expect("raw observation");
        assert!(alignment_index < raw_index);
        assert_eq!(raw.provenance.input_level, stamp.input_level());
        assert_eq!(raw.provenance.position, stamp.position());
        assert_eq!(raw.provenance.delivery_sequence, 0);
        assert_eq!(raw.provenance.source_range, Some(source_range));
        assert_eq!(raw.provenance.source_location, Some(source_location));
    });
}

#[test]
fn direct_source_command_captures_its_physical_line_before_retirement() {
    crate::test_harness::with_universe(|universe| {
        let mut command = CommandState::default();
        let source = command
            .register_source(
                crate::SourceRegistration::new(crate::RegisteredSourceKind::Generated, &b"\nX"[..])
                    .with_name("two-lines.tex"),
            )
            .expect("source registration");
        command
            .open_registered_source(source)
            .expect("source opening");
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

        loop {
            let delivered = crate::test_harness::expect_raw_command(&mut processor);
            if delivered.spelling().semantic_token()
                == (Token::Char {
                    ch: 'X',
                    cat: Catcode::Letter,
                })
            {
                assert_eq!(delivered.direct_source_line_number(), Some(2));
                break;
            }
        }
    });
}

#[test]
fn empty_direct_source_registers_provenance_before_observed_retirement() {
    crate::test_harness::with_universe(|universe| {
        let mut command = CommandState::default();
        let source = command
            .register_source(
                crate::SourceRegistration::new(crate::RegisteredSourceKind::Generated, &b""[..])
                    .with_name("empty-root.tex"),
            )
            .expect("source registration");
        command
            .open_registered_source(source)
            .expect("source opening");
        let mut capabilities = CommandHostCapabilities::default();
        let mut fuel = crate::CommandFuelLedger::default();
        let mut diagnostic_effects = tex_state::diagnostic::DiagnosticEffects::new();
        let mut observer = RecordingObserver::default();
        let mut context = universe.command_context().expect("command context");
        {
            let mut processor = crate::test_harness::processor(
                &mut command,
                &mut context,
                &mut capabilities,
                &mut fuel,
                &mut diagnostic_effects,
            )
            .with_observer(&mut observer);
            {
                let mut destination = None;
                assert_eq!(
                    processor
                        .get_next_into(&mut destination)
                        .expect("empty source retirement"),
                    crate::DeliveryStatus::End
                );
                assert!(destination.is_none());
            };
        }

        let origin = context.source_range_origin(source, 0, 0);
        assert_ne!(origin, OriginId::UNKNOWN);
        let recipe = context
            .detach_artifact_source_recipe(origin)
            .expect("retired empty source remains registered for provenance");
        assert_eq!(recipe.logical_path, "empty-root.tex");
        assert_eq!((recipe.start, recipe.end), (0, 0));
        assert!(observer.observations.iter().any(|observation| {
            matches!(
                observation,
                CommandObservation::Input(record)
                    if record.transition == InputTransition::Retire
                        && record.reason == InputReason::Source
                        && record.source == Some(source)
            )
        }));
    });
}

#[test]
fn forced_eof_before_production_acquisition_registers_source_before_retirement() {
    crate::test_harness::with_universe(|universe| {
        let mut command = CommandState::default();
        let source = command
            .register_source(
                crate::SourceRegistration::new(
                    crate::RegisteredSourceKind::Generated,
                    &b"unread"[..],
                )
                .with_name("forced-eof.tex"),
            )
            .expect("source registration");
        command
            .open_registered_source(source)
            .expect("source opening");
        command
            .input
            .levels
            .mutate_top_source_cursor(|_, slot| {
                let line = slot
                    .cursor
                    .load_next_line(13)
                    .expect("line is acquired outside production delivery");
                line.cursor.byte_cursor = line.retained_end;
                line.cursor.endline_delivered = true;
            })
            .expect("source is active");
        assert!(command.end_current_source_after_current_line());
        let mut capabilities = CommandHostCapabilities::default();
        let mut fuel = crate::CommandFuelLedger::default();
        let mut diagnostic_effects = tex_state::diagnostic::DiagnosticEffects::new();
        let mut observer = RecordingObserver::default();
        let mut context = universe.command_context().expect("command context");
        {
            let mut processor = crate::test_harness::processor(
                &mut command,
                &mut context,
                &mut capabilities,
                &mut fuel,
                &mut diagnostic_effects,
            )
            .with_observer(&mut observer);
            {
                let mut destination = None;
                assert_eq!(
                    processor
                        .get_next_into(&mut destination)
                        .expect("forced source retirement"),
                    crate::DeliveryStatus::End
                );
                assert!(destination.is_none());
            };
        }

        let origin = context.source_range_origin(source, 0, 6);
        let recipe = context
            .detach_artifact_source_recipe(origin)
            .expect("forced-EOF source is registered before retirement");
        assert_eq!(recipe.logical_path, "forced-eof.tex");
        assert_eq!((recipe.start, recipe.end), (0, 6));
        assert!(observer.observations.iter().any(|observation| {
            matches!(
                observation,
                CommandObservation::Input(record)
                    if record.transition == InputTransition::Retire
                        && record.reason == InputReason::Source
                        && record.source == Some(source)
            )
        }));
    });
}

#[test]
fn failed_source_map_registration_does_not_mark_cursor_registered() {
    crate::test_harness::with_universe(|universe| {
        let mut command = CommandState::default();
        let source = command
            .register_source(crate::SourceRegistration::new(
                crate::RegisteredSourceKind::Generated,
                &b"x"[..],
            ))
            .expect("source registration");
        command
            .open_registered_source(source)
            .expect("source opening");
        let mut capabilities = CommandHostCapabilities::default();
        let mut fuel = crate::CommandFuelLedger::default();
        let mut diagnostic_effects = tex_state::diagnostic::DiagnosticEffects::new();
        let mut context = universe.command_context().expect("command context");
        context
            .register_source(
                source,
                tex_state::source_map::SourceDescriptor::generated(std::sync::Arc::from(
                    &b"conflict"[..],
                )),
            )
            .expect("conflicting source id seed");
        {
            let mut processor = crate::test_harness::processor(
                &mut command,
                &mut context,
                &mut capabilities,
                &mut fuel,
                &mut diagnostic_effects,
            );
            assert_eq!(
                crate::test_harness::expect_raw_command(&mut processor)
                    .spelling()
                    .semantic_token(),
                Token::Char {
                    ch: 'x',
                    cat: Catcode::Letter,
                }
            );
        }
        let (_, source) = command
            .input
            .levels
            .top_source()
            .expect("source remains live after its first token");
        assert!(!source.cursor.backing_registered);

        {
            let mut processor = crate::test_harness::processor(
                &mut command,
                &mut context,
                &mut capabilities,
                &mut fuel,
                &mut diagnostic_effects,
            );
            {
                let mut destination = None;
                assert_eq!(
                    processor
                        .get_next_into(&mut destination)
                        .expect("source retirement retries registration"),
                    crate::DeliveryStatus::End
                );
                assert!(destination.is_none());
            };
        }
    });
}

#[test]
fn pausing_replacement_keeps_file_diagnostic_columns_without_rehoming_token_bytes() {
    // tex.web §§363/342: replacement changes the current buffer, not the
    // file's name or line. A longer replacement can have a column beyond the
    // immutable file line; a shorter one must not keep the old column.
    for (file_line, replacement, last, column) in [("A", "LONGER", 'R', 5), ("LONGER", "B", 'B', 0)]
    {
        crate::test_harness::with_universe(|universe| {
            universe.set_interaction_mode(tex_state::InteractionMode::ErrorStop);
            for line in ["", replacement] {
                universe
                    .world_mut()
                    .push_memory_terminal_line(line)
                    .expect("pausing response");
            }
            universe
                .assign_int_param(
                    tex_state::env::banks::IntParam::PAUSING,
                    1,
                    tex_state::env::AssignmentScope::Global,
                )
                .expect("enable pausing");
            let mut command = CommandState::default();
            let file = format!("X\n{file_line}");
            let source = command
                .register_source(crate::SourceRegistration::new(
                    crate::RegisteredSourceKind::Generated,
                    file.into_bytes(),
                ))
                .expect("source registration");
            command
                .open_registered_source(source)
                .expect("source opening");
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
            for _ in 0..16 {
                let delivered = crate::test_harness::expect_raw_command(&mut processor);
                if delivered.spelling().semantic_token()
                    == (Token::Char {
                        ch: last,
                        cat: Catcode::Letter,
                    })
                {
                    let token_source = processor
                        .source_provenance(&delivered)
                        .expect("replacement retains its own token backing")
                        .location()
                        .source();
                    assert_ne!(token_source, source);
                    assert_eq!(
                        processor.command.last_diagnostic_location(),
                        Some(crate::DiagnosticLocation::new(source, 2, column))
                    );
                    return;
                }
            }
            panic!("replacement's final letter was not delivered");
        });
    }
}

#[test]
fn alignment_delimiter_does_not_commit_a_diagnostic_command_site() {
    // tex.web §§789/342: `get_next` restarts through the v-template after
    // intercepting `&`; the diagnostic hook at its exit never sees that tab.
    for (text, commands_before_tab, expected_column) in [("abc&", 3, 2), ("abc   &", 4, 3)] {
        crate::test_harness::with_universe(|universe| {
            universe
                .assign_code(
                    tex_state::env::CodeTableKind::Catcode,
                    '&',
                    i64::from(Catcode::AlignmentTab as u8),
                    tex_state::env::AssignmentScope::Global,
                )
                .expect("alignment tab catcode");
            let template = universe
                .command_context()
                .expect("template context")
                .allocate_token_list(&[])
                .expect("empty v-template");
            let mut command = CommandState::default();
            let alignment = AlignmentIdentity::new(1);
            command.begin_alignment(alignment);
            command
                .begin_prepared_alignment_cell(
                    alignment,
                    crate::PreparedAlignmentCellTemplates {
                        u_template: None,
                        v_template: template,
                    },
                )
                .expect("active cell");
            command
                .install_alignment_omit_cell_template(alignment)
                .expect("omit cell template");
            let source = command
                .register_source(crate::SourceRegistration::new(
                    crate::RegisteredSourceKind::Generated,
                    text.as_bytes(),
                ))
                .expect("source registration");
            command
                .open_registered_source(source)
                .expect("source opening");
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
            for _ in 0..commands_before_tab {
                crate::test_harness::expect_raw_command(&mut processor);
            }
            let expected = Some(crate::DiagnosticLocation::new(source, 1, expected_column));
            assert_eq!(processor.command.last_diagnostic_location(), expected);
            crate::test_harness::expect_raw_command(&mut processor);
            assert_eq!(processor.command.last_diagnostic_location(), expected);
        });
    }
}

#[test]
fn terminal_raw_delivery_preserves_last_file_diagnostic_site() {
    // §342's observer requires `name>17`; §71 terminal input has name 0.
    crate::test_harness::with_universe(|universe| {
        let mut command = CommandState::default();
        let file = command
            .register_source(crate::SourceRegistration::new(
                crate::RegisteredSourceKind::Generated,
                &b"A"[..],
            ))
            .expect("file registration");
        command.open_registered_source(file).expect("file opening");
        let mut capabilities = CommandHostCapabilities::default();
        let mut fuel = crate::CommandFuelLedger::default();
        let mut effects = tex_state::diagnostic::DiagnosticEffects::new();
        {
            let mut context = universe.command_context().expect("file context");
            let mut processor = crate::test_harness::processor(
                &mut command,
                &mut context,
                &mut capabilities,
                &mut fuel,
                &mut effects,
            );
            crate::test_harness::expect_raw_command(&mut processor);
        }
        let site = command.last_diagnostic_location();
        assert_eq!(site, Some(crate::DiagnosticLocation::new(file, 1, 0)));
        let terminal = command
            .register_source(crate::SourceRegistration::new(
                crate::RegisteredSourceKind::Generated,
                &b"B"[..],
            ))
            .expect("terminal registration");
        command
            .open_registered_source_as(terminal, crate::SourceNameClass::Terminal)
            .expect("terminal opening");
        let mut context = universe.command_context().expect("terminal context");
        let mut processor = crate::test_harness::processor(
            &mut command,
            &mut context,
            &mut capabilities,
            &mut fuel,
            &mut effects,
        );
        crate::test_harness::expect_raw_command(&mut processor);
        assert_eq!(processor.command.last_diagnostic_location(), site);
    });
}

#[test]
fn input_top_transition_refills_only_at_line_boundary_and_backup_clears_direct_source() {
    crate::test_harness::with_universe(|universe| {
        let mut command = CommandState::default();
        let source = command
            .register_source(crate::SourceRegistration::new(
                crate::RegisteredSourceKind::Generated,
                &b"ab\n"[..],
            ))
            .expect("source registration");
        command
            .open_registered_source(source)
            .expect("source opening");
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

        let first = crate::test_harness::expect_raw_command(&mut processor);
        assert_eq!(
            first.spelling().semantic_token(),
            Token::Char {
                ch: 'a',
                cat: Catcode::Letter,
            }
        );
        assert_eq!(first.direct_source_line_number(), Some(1));
        assert_eq!(processor.command.input.current_file_line_number(), 1);
        let first_line_number = match processor.command.input.levels.top_source() {
            Some((_, source)) => source
                .cursor
                .line
                .as_ref()
                .expect("the acquired line remains active")
                .physical
                .number(),
            _ => panic!("the source remains active"),
        };

        let second = crate::test_harness::expect_raw_command(&mut processor);
        assert_eq!(
            second.spelling().semantic_token(),
            Token::Char {
                ch: 'b',
                cat: Catcode::Letter,
            }
        );
        let second_provenance = processor.source_provenance(&second);
        assert_eq!(second.direct_source_line_number(), Some(1));
        assert_eq!(processor.command.input.current_file_line_number(), 1);
        let second_line_number = match processor.command.input.levels.top_source() {
            Some((_, source)) => source
                .cursor
                .line
                .as_ref()
                .expect("the same physical line remains active")
                .physical
                .number(),
            _ => panic!("the source remains active"),
        };
        assert_eq!(second_line_number, first_line_number);

        processor.back_input(second).expect("backup");
        let replayed = crate::test_harness::expect_raw_command(&mut processor);
        assert_eq!(processor.source_provenance(&replayed), second_provenance);
        assert_eq!(replayed.direct_source_line_number(), None);
        assert_eq!(processor.command.input.current_file_line_number(), 1);
    });
}

#[test]
fn direct_source_control_sequences_preserve_creation_policy_after_compact_delivery() {
    crate::test_harness::with_universe(|universe| {
        let mut command = CommandState::default();
        let source = command
            .register_source(crate::SourceRegistration::new(
                crate::RegisteredSourceKind::Generated,
                &br"\previouslyunseen \previouslyunseen"[..],
            ))
            .expect("source registration");
        command
            .open_registered_source(source)
            .expect("source opening");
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

        let forbidden = crate::test_harness::expect_raw_command(&mut processor);
        assert!(
            forbidden
                .spelling()
                .semantic_token()
                .is_undefined_control_sequence()
        );
        assert_eq!(forbidden.control_sequence(), None);

        let allowed = crate::test_harness::expect_token_command(&mut processor);
        assert!(matches!(allowed.spelling().semantic_token(), Token::Cs(_)));
        assert!(allowed.control_sequence().is_some());
        assert_eq!(allowed.meaning(), Meaning::Undefined);
    });
}

fn assert_superscript_control_word_identity(profile: crate::CommandProfile, source_text: &str) {
    crate::test_harness::with_universe(|universe| {
        universe
            .assign_code(
                tex_state::env::CodeTableKind::Catcode,
                '^',
                i64::from(Catcode::Superscript as u8),
                tex_state::env::AssignmentScope::Global,
            )
            .expect("superscript catcode");
        let mut command = CommandState::new(profile);
        let source = command
            .register_source(crate::SourceRegistration::new(
                crate::RegisteredSourceKind::Generated,
                std::sync::Arc::<[u8]>::from(source_text.as_bytes()),
            ))
            .expect("source registration");
        command
            .open_registered_source(source)
            .expect("source opening");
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

        let transformed_mutable = crate::test_harness::expect_token_command(&mut processor)
            .spelling()
            .semantic_token();
        let literal_mutable = crate::test_harness::expect_token_command(&mut processor)
            .spelling()
            .semantic_token();
        let transformed_readonly = crate::test_harness::expect_raw_command(&mut processor)
            .spelling()
            .semantic_token();
        let literal_readonly = crate::test_harness::expect_raw_command(&mut processor)
            .spelling()
            .semantic_token();

        assert_eq!(transformed_mutable, literal_mutable);
        assert_eq!(transformed_readonly, transformed_mutable);
        assert_eq!(literal_readonly, transformed_mutable);
        assert!(matches!(transformed_mutable, Token::Cs(_)));
    });
}

#[test]
fn superscript_control_words_share_literal_identity_in_exact_and_unicode_paths() {
    assert_superscript_control_word_identity(
        crate::CommandProfile::TEX82,
        r"\^^61bc \abc \^^61bc \abc",
    );
    assert_superscript_control_word_identity(
        crate::CommandProfile::unicode_extended(crate::CommandDialect::Tex82),
        r"\^^^^0061bc \abc \^^^^0061bc \abc",
    );
}

#[test]
fn frozen_macro_primitive_observation_retains_endwrite_identity() {
    crate::test_harness::with_universe(|universe| {
        crate::install_tex82_unexpandable_primitives(universe);
        let endwrite = universe.primitive_token("endwrite").expect("write stopper");
        let mut command = CommandState::default();
        let mut capabilities = CommandHostCapabilities::default();
        let mut fuel = crate::CommandFuelLedger::default();
        let mut diagnostic_effects = tex_state::diagnostic::DiagnosticEffects::new();
        let mut context = universe.command_context().expect("command context");
        let processor = crate::test_harness::processor(
            &mut command,
            &mut context,
            &mut capabilities,
            &mut fuel,
            &mut diagnostic_effects,
        );

        assert_eq!(
            processor.observed_token(TracedTokenWord::pack(endwrite, OriginId::UNKNOWN)),
            crate::observation::ObservedToken::FrozenPrimitive("endwrite".into())
        );
    });
}
