use super::{
    AdmittedMacroDefinition, DefinitionAllocationError, DefinitionBuildError, DefinitionBuildPhase,
    DefinitionBuilder, DefinitionDestination,
};
use crate::generation::with_generation;
use crate::token::{Catcode, Token, TokenWord};

fn direct_definition(
    arena: &mut super::DefinitionArena,
    destination: DefinitionDestination,
    parameter: &[TokenWord],
    replacement: &[TokenWord],
) -> super::DefinitionRef {
    let build = arena
        .begin_build(destination, crate::token::OriginId::UNKNOWN)
        .expect("definition transaction");
    for &word in parameter {
        arena.push_parameter(build, word).expect("parameter word");
    }
    arena.finish_parameters(build).expect("parameter boundary");
    for &word in replacement {
        arena
            .push_replacement(build, word)
            .expect("replacement word");
    }
    arena.seal_build(build).expect("sealed definition")
}

fn origin(raw: u32) -> crate::token::OriginId {
    crate::token::OriginId::from_raw(raw)
}

fn checked_builder(
    parameter_text: &[TokenWord],
    replacement_text: &[TokenWord],
) -> DefinitionBuilder {
    let mut builder = DefinitionBuilder::new();
    for &word in parameter_text {
        builder.push_parameter(word).expect("parameter word");
    }
    builder.finish_parameters().expect("parameter boundary");
    for &word in replacement_text {
        builder.push_replacement(word).expect("replacement word");
    }
    builder.seal().expect("sealed builder");
    builder
}

#[test]
fn definition_key_and_resident_body_stay_compact() {
    assert_eq!(std::mem::size_of::<super::DefinitionRef>(), 8);
    assert_eq!(std::mem::size_of::<super::ResidentMacroBody>(), 24);
}

#[test]
fn complete_rows_resolve_by_direct_id() {
    with_generation(|mut generation| {
        let parameter = [
            TokenWord::pack(Token::Char {
                ch: '#',
                cat: Catcode::Parameter,
            }),
            TokenWord::pack(Token::param(1)),
            TokenWord::pack(Token::Char {
                ch: b'x'.into(),
                cat: Catcode::Letter,
            }),
        ];
        let replacement = [TokenWord::pack(Token::param(1))];
        let id = generation
            .definitions_mut()
            .allocate(&parameter, &replacement)
            .expect("test fixture is valid");

        let view = generation.definitions().get(id);
        assert_eq!(view.parameter_text(), parameter);
        assert_eq!(view.replacement_text(), replacement);
        assert_eq!(view.parameter_pattern().parameter_count(), 1);
        assert_eq!(view.parameter_pattern().marker_index(0), Some(0));
    });
}

#[test]
fn admitted_definition_writer_builds_releases_and_seals() {
    with_generation(|mut generation| {
        let arena = generation.definitions_mut();
        let build = arena
            .begin_build(DefinitionDestination::Global, origin(3))
            .expect("definition transaction");
        let mut writer = arena
            .admit_build_writer(build, DefinitionBuildPhase::OpenParameters)
            .expect("definition writer admission");
        writer
            .push_parameter(TokenWord::pack(Token::param(1)))
            .expect("parameter marker");
        writer.finish_parameters().expect("parameter boundary");
        writer.set_origin(origin(7));
        let key = arena.release_build_writer(writer).expect("writer release");

        let mut writer = arena
            .admit_build_writer(key, DefinitionBuildPhase::OpenReplacement)
            .expect("definition writer readmission");
        writer
            .push_replacement(TokenWord::pack(Token::param(1)))
            .expect("replacement marker");
        assert_eq!(
            writer.replacement_words(),
            [TokenWord::pack(Token::param(1))]
        );
        let key = arena.release_build_writer(writer).expect("writer release");
        let definition = arena.seal_build(key).expect("sealed definition");

        let view = arena.get(definition);
        assert_eq!(view.parameter_text(), [TokenWord::pack(Token::param(1))]);
        assert_eq!(view.replacement_text(), [TokenWord::pack(Token::param(1))]);
        assert_eq!(view.definition_origin(), origin(7));
    });
}

#[test]
fn aborted_build_leaves_arena_length_and_accounting_unchanged() {
    with_generation(|mut generation| {
        let accounting = generation.memory_accounting();
        let before = accounting.words(false);
        let arena = generation.definitions_mut();
        let build = arena
            .begin_build(DefinitionDestination::Global, origin(1))
            .expect("definition transaction");
        let mut writer = arena
            .admit_build_writer(build, DefinitionBuildPhase::OpenParameters)
            .expect("writer admission");
        writer.finish_parameters().expect("parameter boundary");
        writer
            .push_replacement(TokenWord::pack(Token::frozen_relax()))
            .expect("replacement word");
        let key = arena.release_build_writer(writer).expect("writer release");
        arena.abort_build(key);

        assert!(arena.is_empty());
        assert_eq!(accounting.words(false), before);
    });
}

#[test]
fn local_destination_requires_open_group_and_promotes_cleanly() {
    with_generation(|mut generation| {
        let arena = generation.definitions_mut();
        assert_eq!(
            arena.begin_build(DefinitionDestination::Local, origin(1)),
            Err(DefinitionAllocationError::InvalidDefinition)
        );

        arena.begin_group().expect("open group");
        let word = TokenWord::pack(Token::frozen_relax());
        let local = direct_definition(arena, DefinitionDestination::Local, &[], &[word]);
        let promoted = arena.promote_global(local).expect("promote local");
        arena.end_group();

        assert_eq!(arena.get(promoted).replacement_text(), [word]);
        assert!(arena.contents_equal(local, promoted));
    });
}

#[test]
fn equal_definitions_receive_distinct_ids_and_compare_by_content() {
    with_generation(|mut generation| {
        let parameter = [TokenWord::pack(Token::param(1))];
        let replacement = [TokenWord::pack(Token::param(1))];
        let first = generation
            .definitions_mut()
            .allocate(&parameter, &replacement)
            .expect("first definition");
        let second = generation
            .definitions_mut()
            .allocate(&parameter, &replacement)
            .expect("second definition");
        let different = generation
            .definitions_mut()
            .allocate(&[], &[TokenWord::pack(Token::frozen_relax())])
            .expect("different definition");

        assert_ne!(first, second);
        assert!(generation.definitions().contents_equal(first, second));
        assert!(!generation.definitions().contents_equal(first, different));
        assert_eq!(
            generation.definitions().get(first).semantic_identity(),
            generation.definitions().get(second).semantic_identity()
        );
    });
}

#[test]
fn builder_validates_monotonic_phases_parameters_and_reserve_failure() {
    let mut builder = DefinitionBuilder::new();
    assert_eq!(
        builder.push_replacement(TokenWord::pack(Token::frozen_relax())),
        Err(DefinitionBuildError::InvalidPhase)
    );
    assert_eq!(builder.seal(), Err(DefinitionBuildError::InvalidPhase));

    builder
        .push_parameter(TokenWord::pack(Token::param(1)))
        .expect("param 1");
    builder.finish_parameters().expect("finish parameters");
    assert_eq!(
        builder.push_parameter(TokenWord::pack(Token::param(2))),
        Err(DefinitionBuildError::InvalidPhase)
    );
    assert!(matches!(
        builder.push_replacement(TokenWord::pack(Token::param(2))),
        Err(DefinitionBuildError::InvalidProgram(_))
    ));

    builder.force_next_reserve_failure();
    assert_eq!(
        builder.push_replacement(TokenWord::pack(Token::param(1))),
        Err(DefinitionBuildError::AllocationFailed)
    );
    assert!(builder.replacement_text().is_empty());

    builder
        .push_replacement(TokenWord::pack(Token::param(1)))
        .expect("valid replacement");
    builder.seal().expect("seal");
    assert_eq!(builder.phase(), DefinitionBuildPhase::Sealed);

    with_generation(|mut generation| {
        let id = generation
            .definitions_mut()
            .publish(&mut builder)
            .expect("publish");
        assert_eq!(builder.phase(), DefinitionBuildPhase::Published);
        assert_eq!(
            generation.definitions().get(id).replacement_text(),
            [TokenWord::pack(Token::param(1))]
        );
    });
}

#[test]
fn admitted_macro_definition_classifies_empty_simple_and_matching() {
    with_generation(|mut generation| {
        let empty = generation
            .definitions_mut()
            .allocate(&[], &[])
            .expect("empty macro");
        let simple = generation
            .definitions_mut()
            .allocate(&[], &[TokenWord::pack(Token::frozen_relax())])
            .expect("simple macro");
        let mut builder = checked_builder(
            &[TokenWord::pack(Token::param(1))],
            &[TokenWord::pack(Token::param(1))],
        );
        let matching = generation
            .definitions_mut()
            .publish(&mut builder)
            .expect("matching macro");

        assert!(matches!(
            generation.definitions().admit_macro_definition(empty),
            Some(AdmittedMacroDefinition::SimpleMacro { body: None, .. })
        ));
        assert!(matches!(
            generation.definitions().admit_macro_definition(simple),
            Some(AdmittedMacroDefinition::SimpleMacro { body: Some(_), .. })
        ));
        assert!(matches!(
            generation.definitions().admit_macro_definition(matching),
            Some(AdmittedMacroDefinition::MatchingMacro {
                parameter_len: 1,
                ..
            })
        ));
    });
}

#[test]
fn resident_body_reads_restores_and_lends_contiguous_spans() {
    with_generation(|mut generation| {
        let words: Vec<TokenWord> = (0..5_000)
            .map(|i| {
                TokenWord::pack(Token::Char {
                    ch: char::from(b'a' + (i % 26) as u8),
                    cat: Catcode::Letter,
                })
            })
            .collect();
        let id = generation
            .definitions_mut()
            .allocate(&[], &words)
            .expect("large macro");
        let (_, _, mut body) = generation
            .definitions()
            .admit_macro_body(id)
            .expect("admitted body");

        assert_eq!(body.len(), words.len());
        for (i, &expected) in words.iter().enumerate() {
            assert_eq!(body.load_current_word(), Some(expected));
            assert!(!body.advance_current_word());
            assert_eq!(body.word(i), Some(expected));
        }
        assert_eq!(body.load_current_word(), None);

        body.restore_position(1_234);
        assert_eq!(body.load_current_word(), Some(words[1_234]));
        let span_len = body
            .with_contiguous_span(|span| {
                assert_eq!(span, &words[1_234..]);
                span.len()
            })
            .expect("remaining span");
        assert_eq!(span_len, words.len() - 1_234);
        assert_eq!(body.advance_current_run(10), Some(false));
        assert_eq!(body.load_current_word(), Some(words[1_244]));
    });
}
