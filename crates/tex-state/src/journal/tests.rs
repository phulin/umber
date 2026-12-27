use super::cell::JournalCell;
use super::{JournalEntry, Mutation, SaveJournal, canonical_restore_words};
use crate::env::group::{GroupFrame, GroupKind};
use crate::env::{CodeTableKind, FontRuntimeCell, StateCell, StateWord};

enum TestGeneration {}

fn assert_exact_capacity_accounting(journal: &SaveJournal<TestGeneration>) {
    assert_eq!(
        journal.retained_bytes(),
        journal.retained_bytes_census(),
        "constant-time projection must equal the test-only physical census"
    );
}

fn enter_group(journal: &mut SaveJournal<TestGeneration>, lineage: u64) -> GroupFrame {
    let (save_stack_words_before, latest_save_push_before) = journal.save_stack_projection();
    let frame = GroupFrame::for_journal_test(
        GroupKind::Simple,
        lineage,
        u32::try_from(journal.active_groups.len()).expect("test depth fits u32") + 2,
        save_stack_words_before,
        latest_save_push_before,
    );
    journal.record_group_enter(frame);
    frame
}

fn record_saved_count(journal: &mut SaveJournal<TestGeneration>, cell: u16, before: i32) {
    let level = journal
        .active_groups
        .last()
        .expect("saved mutation has an active group")
        .frame
        .level();
    journal.record_mutation(Mutation::new(
        StateCell::Count(cell),
        StateWord::Integer(before),
        level,
        Some(level),
    ));
}

#[test]
fn reports_journal_component_widths() {
    eprintln!(
        "journal widths: entry={} mutation={} state_word={} state_cell={} group_frame={} meaning={}",
        core::mem::size_of::<JournalEntry<TestGeneration>>(),
        core::mem::size_of::<Mutation<TestGeneration>>(),
        core::mem::size_of::<StateWord<TestGeneration>>(),
        core::mem::size_of::<crate::env::StateCell>(),
        core::mem::size_of::<crate::env::group::GroupFrame>(),
        core::mem::size_of::<crate::meaning::MeaningWord<TestGeneration>>(),
    );
    #[cfg(target_pointer_width = "64")]
    {
        assert!(core::mem::size_of::<Mutation<TestGeneration>>() <= 56);
        assert!(core::mem::size_of::<JournalEntry<TestGeneration>>() <= 64);
    }
}

#[test]
fn dense_state_cell_coordinates_do_not_implement_hash() {
    trait AmbiguousIfHash<Marker> {
        fn marker() {}
    }
    impl<T: ?Sized> AmbiguousIfHash<()> for T {}
    struct Invalid;
    impl<T: ?Sized + core::hash::Hash> AmbiguousIfHash<Invalid> for T {}

    let _ = <StateCell as AmbiguousIfHash<_>>::marker;
}

#[test]
fn packed_cells_round_trip_every_coordinate_family_at_accepted_bounds() {
    let cells = [
        StateCell::Meaning(u32::MAX),
        StateCell::Count(u16::MAX),
        StateCell::Dimension(u16::MAX),
        StateCell::TokenRegister(u16::MAX),
        StateCell::GlueRegister(u16::MAX),
        StateCell::BoxRegister(u16::MAX),
        StateCell::MuGlueRegister(u16::MAX),
        StateCell::IntegerParameter(u16::MAX),
        StateCell::DimensionParameter(u16::MAX),
        StateCell::TokenParameter(u16::MAX),
        StateCell::GlueParameter(u16::MAX),
        StateCell::CurrentFont,
        StateCell::MathFamilyFont(u8::MAX),
        StateCell::Code(CodeTableKind::Catcode, u32::MAX),
        StateCell::Code(CodeTableKind::Lccode, u32::MAX),
        StateCell::Code(CodeTableKind::Uccode, u32::MAX),
        StateCell::Code(CodeTableKind::Sfcode, u32::MAX),
        StateCell::Code(CodeTableKind::Mathcode, u32::MAX),
        StateCell::Code(CodeTableKind::Delcode, u32::MAX),
        StateCell::FontRuntime(FontRuntimeCell::ParameterCount(
            crate::font::MAX_FONT_DIMEN_FONT_ID,
        )),
        StateCell::FontRuntime(FontRuntimeCell::Dimen {
            font: crate::font::MAX_FONT_DIMEN_FONT_ID,
            number: crate::font::MAX_FONT_DIMEN,
        }),
        StateCell::FontRuntime(FontRuntimeCell::HyphenChar(
            crate::font::MAX_FONT_DIMEN_FONT_ID,
        )),
        StateCell::FontRuntime(FontRuntimeCell::SkewChar(
            crate::font::MAX_FONT_DIMEN_FONT_ID,
        )),
        StateCell::FontRuntime(FontRuntimeCell::PdfCode {
            table: 8,
            font: crate::font::MAX_FONT_DIMEN_FONT_ID,
            code: u8::MAX,
        }),
        StateCell::FontRuntime(FontRuntimeCell::LigaturesDisabled(
            crate::font::MAX_FONT_DIMEN_FONT_ID,
        )),
    ];
    for cell in cells {
        assert_eq!(JournalCell::pack(cell).unpack(), cell);
    }
}

#[test]
fn exact_capacity_accounting_covers_group_reuse() {
    let mut journal = SaveJournal::<TestGeneration>::new();
    assert_exact_capacity_accounting(&journal);

    let outer = enter_group(&mut journal, 1);
    for cell in 0..64 {
        record_saved_count(&mut journal, cell, i32::from(cell));
    }
    assert_exact_capacity_accounting(&journal);

    let inner = enter_group(&mut journal, 2);
    for cell in 64..128 {
        record_saved_count(&mut journal, cell, i32::from(cell));
    }
    assert_exact_capacity_accounting(&journal);
    journal.record_group_exit(inner);
    let inner = enter_group(&mut journal, 3);
    record_saved_count(&mut journal, 128, 128);
    journal.record_group_exit(inner);
    assert_exact_capacity_accounting(&journal);

    journal.record_group_exit(outer);
    assert_exact_capacity_accounting(&journal);
    let reused = enter_group(&mut journal, 4);
    assert_exact_capacity_accounting(&journal);
    assert!(!journal.checkpoint_eligible());
    journal.record_group_exit(reused);
    assert!(journal.checkpoint_eligible());
    assert_exact_capacity_accounting(&journal);
}

#[test]
fn retained_byte_projection_has_fixed_work_with_many_group_segments() {
    let mut shallow = SaveJournal::<TestGeneration>::new();
    let _ = enter_group(&mut shallow, 1);
    record_saved_count(&mut shallow, 0, 0);

    let mut deep = SaveJournal::<TestGeneration>::new();
    for lineage in 1..=4_096 {
        let _ = enter_group(&mut deep, lineage);
        record_saved_count(
            &mut deep,
            u16::try_from(lineage).expect("test lineage fits u16"),
            i32::try_from(lineage).expect("test lineage fits i32"),
        );
    }
    assert_exact_capacity_accounting(&shallow);
    assert_exact_capacity_accounting(&deep);

    for _ in 0..4_096 {
        std::hint::black_box(shallow.retained_bytes());
        std::hint::black_box(deep.retained_bytes());
    }
    assert_eq!(shallow.retained_bytes(), shallow.group_capacity_bytes);
    assert_eq!(deep.retained_bytes(), deep.group_capacity_bytes);
}

#[test]
fn null_token_parameter_uses_tex_restore_zero_word() {
    assert_eq!(
        canonical_restore_words(&Mutation::<TestGeneration>::new(
            StateCell::TokenParameter(0),
            StateWord::TokenList(None),
            1,
            Some(2),
        )),
        Some(1)
    );
}
