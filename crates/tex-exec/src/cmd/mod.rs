//! Canonical TeX command-processing subsystem (merged into `tex-exec`).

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
    ParameterBankClass, ParameterDefault, PrimitiveParameterView, PrimitiveProfile,
    exceeds_max_non_prefixed_command, install_etex_expandable_primitives,
    install_etex_unexpandable_primitives, install_latex_expandable_primitives,
    install_pdftex_expandable_primitives, install_pdftex_unexpandable_primitives,
    install_tex82_expandable_primitives, install_tex82_unexpandable_primitives, primitive_names,
    primitive_parameter_views, register_etex_expandable_primitives,
    register_etex_unexpandable_primitives, register_latex_expandable_primitives,
    register_pdftex_expandable_primitives, register_pdftex_unexpandable_primitives,
    register_tex82_expandable_primitives, register_tex82_unexpandable_primitives,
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
pub use error::{CommandError, DimensionDiagnostic};
pub use fatal::FatalError;
pub use fuel::{
    CommandFuel, CommandFuelLedger, CommandFuelLimitError, CommandWorkCounters,
    DEFAULT_COMMAND_FUEL_LIMIT, MAX_COMMAND_FUEL_LIMIT,
};
pub use host::{
    CommandHostCapabilities, ConditionalMode, ConditionalState, FileEnquiryIntent,
    FileEnquiryRequest, FileEnquiryResource, FontResource, LastNodeItem, PdfImageResource,
    ResourceFailure, ResourceFulfillment, ResourceInstallOutcome, ResourceNeed, ResourceOutcome,
    ResourceProvider, ResourceReplayEffect, ResourceResolution, canonical_font_resource_path,
    dependencies_for_actual_content,
};
pub use input::{
    CatcodeQueries, DiagnosticLocation, PhysicalLine, RegisteredSourceKind,
    SourceControlSequenceKind, SourceFramingPolicy, SourceNameClass, SourceProvenance, SourceRange,
    SourceRegistration, SourceRegistrationError, SourceRole, SourceStepQueries, SourceToken,
    SourceTokenizationStep,
};
pub use processor::{
    AlignmentCellDelimiter, AlignmentCellTemplates, AlignmentDeliveryEvent, AlignmentIdentity,
    AlignmentPreamble, AlignmentRequest, AlignmentRequestResult, CommandDeliveryCursor,
    CommandProcessor, DeliveryStatus, FinishedAlignmentCell, PreparedAlignmentCellTemplates,
    PrintCommand, command_token_text, print_cmd_chr_text, print_esc_text,
};
pub use profile::{
    CharacterCode, CharacterMode, CommandDialect, CommandEngineSemantics, CommandProfile,
};
pub use scanners::{
    AlignmentCellOpening, EquationNumberSide, ExpandedWriteText, FileNameComponents,
    FontLoadRequest, FontSizeRecovery, GeneratedFontKind, HyphenationDataKind, ImmediateExtension,
    InputStreamRequest, InternalValue, MathDelimiterBoundary, MathDelimiterBoundaryKind,
    MathFamilySize, MathFieldBody, MathFieldEpisode, MathLimitKind, MathRequest, MathScriptKind,
    MathStyleKind, MathTextFieldKind, PdfActionDestination, PdfActionIdentifier, PdfActionSpec,
    PdfActionTarget, PdfAnnotationRequest, PdfColorStackActionRequest, PdfDestinationRequest,
    PdfFormRequest, PdfGraphicsRequest, PdfImagePageBox, PdfImagePageSelection, PdfImageRequest,
    PdfNavigationRequest, PdfObjectRequest, PdfOutlineRequest, PdfStartLinkRequest,
    PdfThreadRequest, RestrictedIntegerClass, ScannedAccent, ScannedAccentBase,
    ScannedBoxConstruction, ScannedBoxKind, ScannedBoxShift, ScannedBoxShiftPayload,
    ScannedDiscretionaryOpening, ScannedFileName, ScannedInsertConstruction, ScannedLeaderPayload,
    ScannedMathCharacter, ScannedMathDelimiter, ScannedMathFraction, ScannedMathMuMaterial,
    ScannedMathScript, ScannedPackingSpec, ScannedScalar, ScannedSetBoxPath, StructuredProvenance,
    WriteStreamSelector,
};
pub use snapshot::{
    CommandRestoreError, CommandSummary, CommandSummaryError, PreparedCommandRestore,
};
pub use state::{
    CommandGroupError, CommandReplayEpisode, CommandSemanticDiagnostic, CommandState,
    DiagnosticContextCoordinate,
};
#[cfg(test)]
pub use state::{CommandStackUsage, StaleDiagnosticContext};
