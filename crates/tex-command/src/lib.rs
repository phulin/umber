//! Canonical TeX command-processing boundary.
//!
//! Semantic state machines are crate-private. The public facade grows only as
//! executor integration requires stable, end-state operations.

mod command;
mod conditionals;
pub use conditionals::{ActiveCondition, IncompleteCondition};
mod error;
mod execution_scratch;
mod fatal;
mod fuel;
mod host;
mod input;
mod macro_call;
mod primitives;
pub use primitives::{
    CatalogueValidationError, DocumentationFamily, EnumPrimitiveView, ExpansionClass,
    GlueParameterDefault, InstallationPolicy, JobClockField, ParameterBankClass, ParameterCell,
    ParameterDefault, PrefixAdmissibility, PrimitiveCatalogue, PrimitiveDescriptor,
    PrimitiveDocumentationRow, PrimitiveOperand, PrimitiveOperandDomain, PrimitiveParameterView,
    PrimitiveProfile, PrimitiveProfiles, PrimitiveRegistration, PrimitiveSpelling,
    SpecialPrimitiveView, SpellingKind, WebIdentity, enum_primitive_views,
    exceeds_max_non_prefixed_command, install_etex_expandable_primitives,
    install_etex_unexpandable_primitives, install_latex_expandable_primitives,
    install_pdftex_expandable_primitives, install_pdftex_unexpandable_primitives,
    install_tex82_expandable_primitives, install_tex82_unexpandable_primitives,
    meaning_for_operand, primitive_documentation_rows, primitive_names, primitive_parameter_views,
    primitive_registrations, register_etex_expandable_primitives, register_etex_unexpandable_primitives,
    register_latex_expandable_primitives, register_pdftex_expandable_primitives,
    register_pdftex_unexpandable_primitives, register_tex82_expandable_primitives,
    register_tex82_unexpandable_primitives, render_primitive_documentation_table,
    special_primitive_views,
};
mod processor;
mod profile;
mod scan_toks;
mod scanner_kernel;
mod scanners;
mod snapshot;
mod state;
mod token_collector;
mod tracing_nesting;

#[cfg(test)]
mod test_harness;

pub use command::{CurrentCommand, DeliveryStamp};
pub use error::{CommandError, DimensionDiagnostic, InsertedUnit};
pub use fatal::{FATAL_SEVERITY, FatalError};
pub use fuel::{
    CommandFuel, CommandFuelLedger, CommandFuelLimitError, CommandWorkCounters,
    DEFAULT_COMMAND_FUEL_LIMIT, MAX_COMMAND_FUEL_LIMIT,
};
pub use host::{
    CommandHostCapabilities, CommandHostFacts, ConditionalMode, ConditionalState,
    FileEnquiryIntent, FileEnquiryRequest, FileEnquiryResource, FontResource, LastNodeItem,
    PdfImageResource, ResourceFailure, ResourceFulfillment, ResourceInstallOutcome, ResourceNeed,
    ResourceOutcome, ResourceProvider, ResourceReplayEffect, ResourceResolution,
    RetainedFontResource, canonical_font_resource_path, dependencies_for_actual_content,
};
pub use input::{
    CONTROL_SEQUENCE_NAME_INLINE_CAPACITY, CatcodeQueries, ControlSequenceName, DiagnosticLocation,
    InvalidSourceCharacter, LexerState, LineTerminator, MalformedUnicodeRange, PhysicalLine,
    RegisteredSourceKind, SourceCharacter, SourceControlSequenceKind, SourceFramingPolicy,
    SourceLocation, SourceNameClass, SourceProvenance, SourceRange, SourceRegistration,
    SourceRegistrationError, SourceRole, SourceScalarRange, SourceStepQueries, SourceToken,
    SourceTokenizationStep,
};
pub use processor::{
    AlignmentCellDelimiter, AlignmentCellTemplates, AlignmentDeliveryEvent, AlignmentIdentity,
    AlignmentLifecycleError, AlignmentLookahead, AlignmentPreamble, AlignmentRequest,
    AlignmentRequestResult, CommandDeliveryCursor, CommandProcessor, DeliveryStatus,
    FinishedAlignmentCell, PreparedAlignmentCellTemplates, PrintCommand,
    append_character_command_text, append_command_token_text, append_print_cmd_chr_text,
    append_print_esc_text, character_command_text, command_token_text, print_cmd_chr_text,
    print_esc_text,
};
pub use profile::{
    CharacterCode, CharacterCodeError, CharacterMode, CommandCapabilities, CommandDialect,
    CommandEngineSemantics, CommandProfile, CommandProfileBoundary, CommandProfileEncodingError,
    CommandProfileFingerprint, CommandProfileMismatch,
};
pub use scanners::{
    AlignmentCellOpening, EquationNumberSide, ExpandedWriteText, FileNameComponents,
    FontLoadRequest, FontSizeRecovery, GeneratedFontKind, HyphenationDataKind, ImmediateExtension,
    InputStreamRequest, InternalValue, MathDelimiterBoundary, MathDelimiterBoundaryKind,
    MathFamilySize, MathFieldBody, MathFieldEpisode, MathFractionKind, MathLimitKind, MathRequest,
    MathScriptKind, MathStyleKind, MathTextFieldKind, PdfActionDestination, PdfActionIdentifier,
    PdfActionSpec, PdfActionTarget, PdfAnnotationRequest, PdfColorStackActionRequest,
    PdfDestinationRequest, PdfDocumentFragmentRequest, PdfFormRequest, PdfGraphicsRequest,
    PdfImagePageBox, PdfImagePageSelection, PdfImageRequest, PdfNavigationRequest,
    PdfObjectRequest, PdfOutlineRequest, PdfReferenceObjectRequest, PdfStartLinkRequest,
    PdfThreadRequest, RegisteredInput, RestrictedInteger, RestrictedIntegerClass, ScalarProvenance,
    ScalarRecovery, ScannedAccent, ScannedAccentBase, ScannedBalancedText, ScannedBoxConstruction,
    ScannedBoxKind, ScannedBoxRegister, ScannedBoxShift, ScannedBoxShiftPayload,
    ScannedCharacterDefinition, ScannedDiscretionaryOpening, ScannedDisplayDiagnostic,
    ScannedEquationNumber, ScannedFileName, ScannedGeneratedFontDefinition,
    ScannedGlueParameterAssignment, ScannedHyphenationData, ScannedInsertConstruction,
    ScannedLeaderPayload, ScannedMacroDefinition, ScannedMathCharacter, ScannedMathDelimiter,
    ScannedMathFamily, ScannedMathFraction, ScannedMathMuMaterial, ScannedMathScript,
    ScannedPackingSpec, ScannedRegisterDefinition, ScannedRuleSpec, ScannedScalar,
    ScannedSetBoxAssignment, ScannedSetBoxPath, ScannedTokenParameterAssignment,
    ScannedTokenRegisterAssignment, ScannedVSplit, StructuredProvenance, WriteStreamSelector,
};
pub use snapshot::{
    CommandCheckpointReleaseReceipt, CommandGenerationOwner, CommandRestoreError,
    CommandStateSnapshot, CommandSummary, CommandSummaryError, PreparedCommandRestore,
    TransientCommandSnapshot,
};
pub use state::{
    CommandGroupError, CommandGroupExit, CommandReplayEpisode, CommandSemanticDiagnostic,
    CommandStackUsage, CommandState, DiagnosticContextCoordinate, RunawayPrelude,
    StaleDiagnosticContext, UnknownRegisteredSource,
};
pub use tex_state::SourceId;
pub use tex_state::token::Catcode;
