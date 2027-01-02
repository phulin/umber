//! TeX expansion, command scanning, stomach, and main-control execution.

#![forbid(unsafe_code)]

mod align;
mod assignments;
mod box_runtime;
mod canonical_step;
mod checkpoint;
mod cmd;
mod diagnostics;
mod dispatch;
mod effective_tail;
mod engine_completion;
mod episode;
mod error;
mod error_report;
mod font_support;
mod job;
mod job_output;
mod main_control;
mod math;
mod mode;
mod node_dump;
mod output_provenance;
mod pack_report;
mod packing_params;
mod page_builder;
mod page_output;
mod paragraph_end;
mod retained_resource;
mod session_api;
mod shipout;
mod splitting;
pub(crate) mod typeset_context;
mod vertical;

#[cfg(test)]
mod test_harness;

pub use assignments::{
    install_etex_unexpandable_primitives, install_unexpandable_primitives,
    register_etex_unexpandable_primitives, register_unexpandable_primitives,
};
pub use canonical_step::{
    CanonicalStepFailure, CanonicalStepResult, CanonicalStepRunner, OutputLedger,
    TerminalRevisionReceipt,
};
pub use checkpoint::{
    CheckpointOwnerCharge, CheckpointOwnerFamily, CheckpointOwnerKey, CheckpointRestoreError,
    CheckpointRetention, CheckpointSink, ENGINE_CHECKPOINT_SCHEMA_VERSION, EngineBoundary,
    EngineCheckpoint, EngineCheckpointRelease, REACHABLE_STATE_IDENTITY_SCHEMA_VERSION,
    ReachableStateIdentity,
};
pub use cmd::{
    CatcodeQueries, CharacterCode, CommandDialect, CommandError, CommandFuel, CommandFuelLedger,
    CommandFuelLimitError, CommandProfile, CommandState, CommandSummaryError,
    DEFAULT_COMMAND_FUEL_LIMIT, FatalError, FileEnquiryIntent, FileEnquiryRequest,
    FileEnquiryResource, FontLoadRequest, FontResource, MAX_COMMAND_FUEL_LIMIT, ParameterBankClass,
    ParameterDefault, PdfImagePageBox, PdfImagePageSelection, PdfImageRequest, PdfImageResource,
    PrimitiveParameterView, PrimitiveProfile, RegisteredSourceKind, ResourceFailure,
    ResourceFulfillment, ResourceNeed, ResourceOutcome, ResourceProvider, ResourceReplayEffect,
    ResourceResolution, SourceControlSequenceKind, SourceFramingPolicy, SourceProvenance,
    SourceRegistration, SourceRegistrationError, SourceRole, SourceToken, SourceTokenizationStep,
    canonical_font_resource_path, install_etex_expandable_primitives,
    install_latex_expandable_primitives, install_pdftex_expandable_primitives,
    install_pdftex_unexpandable_primitives, install_tex82_expandable_primitives, primitive_names,
    primitive_parameter_views, register_etex_expandable_primitives,
    register_latex_expandable_primitives, register_pdftex_expandable_primitives,
    register_pdftex_unexpandable_primitives, register_tex82_expandable_primitives,
};
pub use dispatch::{DispatchAction, ExecutionStats, PreparedDviPage};
pub use engine_completion::{
    CommittedEnginePublication, CompletionEffectOrdinal, CompletionPublication,
    CompletionPublicationFailure, DetachedEngineCompletion, DetachedPreparedPage,
    EngineCompletionDemand, EngineCompletionError, EnginePublicationError,
    PreparedEnginePublication, PublishedEnginePage,
};
pub use episode::{EpisodeCommit, EpisodeCommitBoundary, EpisodeTelemetry, SemanticEpisodeBarrier};
pub use error::{
    ExecError, FirstRecoverableDiagnostic, FrozenDiagnosticContext, FrozenDiagnosticEvidence,
    FrozenDiagnosticGroup, FrozenDiagnosticOrigin,
};
pub use job::{
    BANNER, DetachedFormatDump, DviJobOutput, ETEX26_BANNER, EngineBinaryIdentity, FormatDumpError,
    FormatDumpReceipt, PdfJobFinalizationReport, PreloadedFormat, TEX82_BANNER,
    confirm_format_dump_publication,
};
pub use main_control::{
    AdvanceOutcome, AdvanceReadiness, AdvanceTelemetry, DiagnosticStep, DiagnosticStepResult,
    MainControl, MainControlStep, RootCompletionPolicy, StepResult,
};
pub use mode::{
    AlignColumn, AlignState, AlignmentKind, AlignmentPackSpec, Mode, ModeLevelSummary, ModeList,
    ModeNest, ModeNestSummary,
};
pub use paragraph_end::cached_pretolerance_plan;
pub use retained_resource::{ResourceHost, ResourceHostProvider, ResourceWorld};
pub use session_api::{
    Cancellation, ExecutionBudgetCounters, ExecutionBudgets, ExecutionTelemetry, PendingInterrupt,
};
pub use shipout::retry_unavailable_stream_open;
