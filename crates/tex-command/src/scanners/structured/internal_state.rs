use super::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum AlignmentPreamblePhase {
    UTemplate,
    VTemplate,
}

/// Live in-process state while scanning one alignment preamble.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct AlignmentPreambleState<G> {
    pub(super) alignment: AlignmentIdentity,
    pub(super) builder: TokenBuilderId,
    pub(super) scanner_episode: ScannerEpisode,
    pub(super) columns: Vec<AlignmentCellTemplates>,
    pub(super) tabskips: Vec<tex_state::node::GlueValue>,
    pub(super) current_tabskip: tex_state::node::GlueValue,
    pub(super) repeat_start: Option<usize>,
    pub(super) u_template: AttemptTokenBufferId,
    pub(super) v_template: AttemptTokenBufferId,
    pub(super) phase: AlignmentPreamblePhase,
    pub(super) _generation: PhantomData<fn(&G) -> &G>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum MathFieldRestrictedKind {
    Character,
    MathCharacter,
    Delimiter,
}

/// Stable pending-diagnostic identities for TeX82 §760 template recovery.
pub(super) const MISSING_PARAMETER_DIAGNOSTIC: u64 = 0x616c_6967_0000_0001;
pub(super) const EXTRA_PARAMETER_DIAGNOSTIC: u64 = 0x616c_6967_0000_0002;
pub(super) const MISSING_DELIMITER_DIAGNOSTIC: u64 = 0x6d61_7468_0000_0001;

pub(super) const MISSING_DELIMITER_HELP: &[&str] = &[
    "I was expecting to see something like `(' or `\\{' or",
    "`\\}' here. If you typed, e.g., `{' instead of `\\{', you",
    "should probably delete the `{' by typing `1' now, so that",
    "braces don't get unbalanced. Otherwise just proceed.",
    "Acceptable delimiters are characters whose \\delcode is",
    "nonnegative, or you can use `\\delimiter <delimiter code>'.",
];

pub(super) fn static_meaning<G>(meaning: ResolvedMeaning<G>) -> Option<Meaning> {
    match meaning {
        ResolvedMeaning::Static(meaning) => Some(meaning),
        ResolvedMeaning::Macro { .. } => None,
    }
}
