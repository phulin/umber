//! Named-boundary incremental editor sessions.
//!
//! Accepted editor revisions own opaque coarse engine generations. Runtime ids
//! remain branded inside generic admission episodes, while public output and
//! boundary observations stay handle-free.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Instant;

use serde::{Deserialize, Serialize};

use tex_command::{
    CommandProfile, RegisteredSourceKind, SourceFramingPolicy, SourceRegistration,
    SourceRegistrationError,
};
use tex_exec::{
    Cancellation, CanonicalStepFailure, CanonicalStepResult, CanonicalStepRunner, CheckpointSink,
    DetachedEngineCompletion, DetachedFormatDump, DetachedPreparedPage, EngineBoundary,
    EngineCheckpoint, EngineCompletionDemand, MainControl, MainControlStep, OutputLedger,
    ResourceFailure, ResourceFulfillment, ResourceHost, ResourceHostProvider, ResourceNeed,
    ResourceOutcome, ResourceWorld, canonical_font_resource_path,
};
use tex_out::dvi::{DviError, DviStreamWriter};
pub use tex_out::html::RenderedOutputId;
use tex_state::env::banks::IntParam;
use tex_state::{
    ArtifactOrigin, AssignmentScope, CodeTableKind, CommittedArtifact, ContentHash,
    DetachedFormatImage, EffectRecord, JobClock, ResolvedSourceLocation, Universe, World,
    WorldError,
};

mod candidate_lease;
mod history;

use candidate_lease::{CandidateLease, CandidateLeaseState};
pub use history::{BoundaryKey, BoundaryRecord};
use history::{HistoryComparison, RevisionEditMap, compare_histories};

/// Stable wire projection of the executor boundary that owns a resource
/// replay.  It deliberately contains no process-local checkpoint handle or
/// suspension counter.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
pub enum ResourceReplayBoundary {
    JobStart,
    OuterParagraphEnd,
}

impl ResourceReplayBoundary {
    #[must_use]
    pub const fn wire_name(self) -> &'static str {
        match self {
            Self::JobStart => "job-start",
            Self::OuterParagraphEnd => "outer-paragraph-end",
        }
    }
}

/// Opaque, serde-safe identity of one retained replay region.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
pub struct ResourceReplayRegionKey {
    position: u64,
    boundary: ResourceReplayBoundary,
    ordinal: u32,
}

impl ResourceReplayRegionKey {
    #[must_use]
    pub const fn new(position: u64, boundary: ResourceReplayBoundary, ordinal: u32) -> Self {
        Self {
            position,
            boundary,
            ordinal,
        }
    }

    #[must_use]
    pub fn wire_key(self) -> String {
        format!(
            "{}:{}:{}",
            self.boundary.wire_name(),
            self.position,
            self.ordinal
        )
    }
}

/// Creates the caller-owned reachability domain for one incremental session.
#[must_use]
pub fn new_reachability_store() -> ReachabilityStore {
    ReachabilityStore::new_for_profile(tex_state::EngineCapacityProfile::Texlive2026)
}

pub use tex_exec::ReachabilityStore;

/// Monotonic identity of an immutable editor buffer.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct RevisionId(u64);

impl RevisionId {
    #[must_use]
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    #[must_use]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// One replacement against the currently accepted revision.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Edit {
    pub base_revision: RevisionId,
    pub expected_hash: ContentHash,
    pub range: std::ops::Range<usize>,
    pub replacement: String,
}

/// Honest split between restart observations and detached accepted output.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RetentionMetrics {
    /// Total checkpoint-related retention, including detached boundary evidence.
    pub checkpoint_root_bytes: usize,
    /// Coarse generation owners charged once regardless of restart-root count.
    pub checkpoint_shared_owner_bytes: usize,
    /// Fixed metadata charged once for every restart-capable checkpoint root.
    pub checkpoint_metadata_bytes: usize,
    /// Boundary evidence retained for comparison but incapable of restart.
    pub detached_boundary_bytes: usize,
    pub diagnostic_bytes: usize,
    pub output_bytes: usize,
    pub protected_overage_bytes: usize,
    /// Immutable bytes owned by the session's frozen pre-job anchor.
    pub job_start_anchor_bytes: usize,
}

fn materialize_job_start_image(image: &[u8]) -> Result<DetachedFormatImage, SessionError> {
    DetachedFormatImage::try_from_bytes(image.to_vec()).map_err(SessionError::Format)
}

/// Work and reuse observed while accepting a revision.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ReuseMetrics {
    pub execution_path: RevisionExecutionPath,
    pub restart_boundary: Option<BoundaryKey>,
    pub convergence_boundary: Option<BoundaryKey>,
    pub pages_retained_prefix: usize,
    pub pages_reused: usize,
    pub pages_retyped: usize,
    pub reexecuted_bytes: usize,
    pub reexecuted_tokens: usize,
    pub reexecuted_commands: usize,
    pub reexecuted_paragraphs: usize,
    pub same_history_attempts: usize,
    pub same_history_hash_mismatches: usize,
    pub trace_nodes_walked: usize,
    pub trace_retained_bytes: usize,
    pub suffixes_adopted: usize,
    pub same_history_stop: SameHistoryStop,
    pub restart_fork_latency: Duration,
    pub reexecution_latency: Duration,
    pub trace_validation_latency: Duration,
    pub splice_latency: Duration,
}

/// High-level execution path used to produce one accepted revision.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RevisionExecutionPath {
    #[default]
    Cold,
    SlowEdit,
    ForcedJobStartFallback,
}

/// Why identical-history comparison did or did not find convergence.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SameHistoryStop {
    Matched,
    ScheduleDiverged,
    HashesDiverged,
    NoComparableBoundary,
    #[default]
    NotAttempted,
}

/// Detached result of one accepted editor revision.
///
/// The completion shares one immutable detached owner with the session so a
/// converged revision can splice output without duplicating page payloads.
#[derive(Debug)]
pub struct AcceptedOutput {
    output_id: RenderedOutputId,
    pub revision: RevisionId,
    pub content_hash: ContentHash,
    completion: Arc<DetachedEngineCompletion>,
    format_dump: Option<DetachedFormatDump>,
    pub reuse: ReuseMetrics,
    pub retention: RetentionMetrics,
}

impl AcceptedOutput {
    #[must_use]
    pub const fn output_id(&self) -> RenderedOutputId {
        self.output_id
    }

    #[must_use]
    pub fn completion(&self) -> &DetachedEngineCompletion {
        self.completion.as_ref()
    }

    #[must_use]
    pub fn pages(&self) -> &[DetachedPreparedPage] {
        self.completion.pages()
    }

    #[must_use]
    pub fn pdf(&self) -> Option<&tex_state::DetachedPdfCompletion> {
        self.completion.pdf()
    }

    #[must_use]
    pub const fn format_dump(&self) -> Option<&DetachedFormatDump> {
        self.format_dump.as_ref()
    }

    pub fn into_terminal(self) -> (DetachedEngineCompletion, Option<DetachedFormatDump>) {
        let Self {
            completion,
            format_dump,
            ..
        } = self;
        (
            Arc::try_unwrap(completion).unwrap_or_else(|shared| (*shared).clone()),
            format_dump,
        )
    }

    pub fn dvi_bytes(&self) -> Result<Vec<u8>, DviError> {
        dvi_bytes(&self.completion)
    }
}

/// Borrowed terminal resource-discovery view.
///
/// Construction is possible only after a candidate reaches terminal
/// completion. Every exposed value is owned by the detached completion; the
/// current runtime generation remains private until acceptance or rejection.
#[derive(Clone, Copy, Debug)]
pub struct CompletionResourceDiscovery<'a> {
    output_id: RenderedOutputId,
    revision: RevisionId,
    content_hash: ContentHash,
    completion: &'a DetachedEngineCompletion,
}

impl<'a> CompletionResourceDiscovery<'a> {
    #[must_use]
    pub const fn output_id(self) -> RenderedOutputId {
        self.output_id
    }

    #[must_use]
    pub const fn revision(self) -> RevisionId {
        self.revision
    }

    #[must_use]
    pub const fn content_hash(self) -> ContentHash {
        self.content_hash
    }

    #[must_use]
    pub const fn completion(self) -> &'a DetachedEngineCompletion {
        self.completion
    }

    #[must_use]
    pub const fn pdf(self) -> Option<&'a tex_state::DetachedPdfCompletion> {
        self.completion.pdf()
    }

    pub fn pdf_fonts(self) -> impl Iterator<Item = &'a tex_state::DetachedPdfFontResource> {
        self.pdf().into_iter().flat_map(|pdf| pdf.fonts())
    }

    pub fn pdf_font_operations(
        self,
    ) -> impl Iterator<Item = &'a tex_state::DetachedPdfFontOperation> {
        self.pdf().into_iter().flat_map(|pdf| pdf.font_operations())
    }

    pub fn pdf_raw_object_file_needs(
        self,
    ) -> impl Iterator<Item = &'a tex_state::DetachedPdfRawObjectFileNeed> {
        self.pdf()
            .into_iter()
            .flat_map(|pdf| pdf.raw_object_file_needs())
    }
}

/// One fully executed revision awaiting an atomic session publication.
pub struct RevisionTransaction {
    session_output_id: RenderedOutputId,
    base_revision: RevisionId,
    base_content_hash: ContentHash,
    revision: RevisionId,
    source: String,
    content_hash: ContentHash,
    restart_boundary: Option<BoundaryKey>,
    edit_map: Option<RevisionEditMap>,
    convergence_source_boundary: Option<BoundaryKey>,
    completion: DetachedEngineCompletion,
    history: Vec<BoundaryRecord>,
    dependencies: Vec<tex_state::InputDependency>,
    reuse: ReuseMetrics,
    format_dump: Option<DetachedFormatDump>,
    generation: tex_exec::RetainedEngineGeneration,
    checkpoint_retained_bytes: usize,
    checkpoint_shared_owner_bytes: usize,
    checkpoint_metadata_bytes: usize,
    detached_boundary_bytes: usize,
    checkpoint_protected_overage_bytes: usize,
    job_start_image: Arc<[u8]>,
    _candidate_lease: CandidateLease,
}

impl RevisionTransaction {
    #[must_use]
    pub const fn revision(&self) -> RevisionId {
        self.revision
    }

    /// Rejects this completed candidate, dropping its current generation and
    /// returning the session's candidate slot for immediate reuse.
    pub fn reject(self) {
        drop(self);
    }

    #[must_use]
    pub const fn completion(&self) -> &DetachedEngineCompletion {
        &self.completion
    }

    #[must_use]
    pub fn pages(&self) -> &[DetachedPreparedPage] {
        self.completion.pages()
    }

    #[must_use]
    pub const fn reuse(&self) -> ReuseMetrics {
        self.reuse
    }

    pub fn dvi_bytes(&self) -> Result<Vec<u8>, DviError> {
        dvi_bytes(&self.completion)
    }
}

struct CandidatePlan {
    base_revision: RevisionId,
    base_content_hash: ContentHash,
    revision: RevisionId,
    source: String,
    execution_path: RevisionExecutionPath,
    restart_limit: Option<usize>,
    edit_map: Option<RevisionEditMap>,
    restart_boundary: Option<BoundaryKey>,
    restart_fork_latency: Duration,
}

struct InheritedBoundary {
    key: tex_exec::RetainedCheckpointKey,
    evidence: tex_exec::RetainedBoundaryEvidence,
    retention: tex_exec::CheckpointRetention,
    publish_record: bool,
}

struct CandidateCompletion {
    completion: DetachedEngineCompletion,
    history: Vec<BoundaryRecord>,
    dependencies: Vec<tex_state::InputDependency>,
    delivered_commands: usize,
    format_dump: Option<DetachedFormatDump>,
    checkpoint_retained_bytes: usize,
    checkpoint_shared_owner_bytes: usize,
    checkpoint_metadata_bytes: usize,
    detached_boundary_bytes: usize,
    checkpoint_protected_overage_bytes: usize,
    job_start_image: Arc<[u8]>,
}

/// Command spellings and fresh-state conventions layered over a canonical
/// engine profile.
///
/// e-TeX and LaTeX share a dialect, but LaTeX exposes an additional primitive
/// namespace. Keeping that choice beside the profile lets a generation-free
/// session reproduce it for both fresh and format-loaded candidates.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CommandCompatibility {
    #[default]
    Profile,
    Latex,
}

/// Outer plan and private retained generation for one revision execution.
///
/// No runtime id or owner is exposed through the candidate API.
pub struct RevisionCandidate {
    session_output_id: RenderedOutputId,
    reachability_store: ReachabilityStore,
    job_name: String,
    source_path: String,
    plan: CandidatePlan,
    registered_inputs: BTreeMap<PathBuf, tex_state::SharedBytes>,
    profile: CommandProfile,
    compatibility: CommandCompatibility,
    required_font_layout_policy: Option<tex_fonts::FontLayoutPolicy>,
    initex: bool,
    dvi_output: bool,
    pdf_output_mode: Option<bool>,
    root_framing_name: Option<String>,
    root_source_is_byte_projection: bool,
    job_clock: JobClock,
    completed: Option<CandidateCompletion>,
    cumulative_fuel_limit: u64,
    execution_budgets: tex_exec::ExecutionBudgets,
    checkpoint_budget: usize,
    provenance_demand: tex_state::ProvenanceDemand,
    provenance_budgets: tex_state::ProvenanceBudgets,
    suspension_serial: u64,
    advance_calls: u64,
    cumulative_fuel: u64,
    resource_restarts: u64,
    replayed_delivered_tokens: u64,
    replayed_dispatches: u64,
    discarded_fuel: u64,
    resource_replay_region: Option<ResourceReplayRegionKey>,
    generation: Option<tex_exec::RetainedEngineGeneration>,
    inherited_boundary: Option<InheritedBoundary>,
    runtime: Option<CandidateRuntime>,
    candidate_lease: Option<CandidateLease>,
    job_start_image: Option<Arc<[u8]>>,
    materialized_job_start: bool,
    comparison_history: Arc<[BoundaryRecord]>,
    comparison_start: Option<usize>,
    accepted_dependencies: Arc<[tex_state::InputDependency]>,
}

/// Result of driving a revision until it suspends or completes.
#[derive(Clone, Debug)]
pub enum RevisionCandidateResult {
    AwaitingResources(ResourceNeed),
    Complete,
}

impl RevisionCandidate {
    fn new_retained_generation(
        &mut self,
    ) -> Result<tex_exec::RetainedEngineGeneration, SessionError> {
        if let Some(image) = self.job_start_image.as_deref() {
            let image = materialize_job_start_image(image)?;
            self.materialized_job_start = true;
            return tex_exec::RetainedEngineGeneration::from_format_owned_with_page_node_identity_demand(
                self.reachability_store.clone(),
                World::memory_with_clock(self.job_clock),
                image,
                true,
            )
            .map_err(SessionError::Format);
        }
        tex_exec::RetainedEngineGeneration::new_owned(
            self.reachability_store.clone(),
            World::memory_with_clock(self.job_clock),
        )
        .map_err(SessionError::Epoch)
    }

    pub fn drive_with_resource_resolvers(
        &mut self,
        host: &mut dyn ResourceHost,
        cancellation: &Cancellation,
    ) -> Result<RevisionCandidateResult, SessionError> {
        if self.completed.is_some() {
            return Ok(RevisionCandidateResult::Complete);
        }
        let mut failed_attempt_fuel = 0;
        let mut generation = match self.generation.take() {
            Some(generation) => generation,
            None => self.new_retained_generation()?,
        };
        let mut runtime = self.runtime.take();
        let (execution, discarded_fuel) = generation
            .with_admitted(|mut admitted| {
                let mut attached = if runtime.is_some() {
                    match admitted.open_checkpoint_control() {
                        Ok(attached) => attached,
                        Err(error) => return (Err(SessionError::RetainedEngine(error)), 0),
                    }
                } else {
                    let mut attached = if admitted.has_checkpoint_control() {
                        match admitted.open_checkpoint_control() {
                            Ok(attached) => attached,
                            Err(error) => return (Err(SessionError::RetainedEngine(error)), 0),
                        }
                    } else {
                        match admitted.begin_checkpoint_control() {
                            Ok(attached) => attached,
                            Err(error) => return (Err(SessionError::RetainedEngine(error)), 0),
                        }
                    };
                    let initialized = {
                        let (universe, ledger, checkpoints, control) =
                            attached.initialization_parts();
                        initialize_candidate_runtime(universe, ledger, checkpoints, self, control)
                    };
                    match initialized {
                        Ok(initialized) => runtime = Some(initialized),
                        Err(error) => return (Err(error), 0),
                    }
                    attached
                };
                let runtime = runtime
                    .as_mut()
                    .expect("candidate runtime is initialized before execution");
                #[cfg(test)]
                PANIC_AFTER_CANDIDATE_OWNERS_DETACH.with(|armed| {
                    if armed.replace(false) {
                        panic!("candidate owner unwind test hook");
                    }
                });
                let delivered_before = runtime.delivered_commands;
                let fuel_before = {
                    let (_, _, _, control) = attached.parts();
                    control.fuel_burned()
                };
                let execution = {
                    let (universe, ledger, checkpoints, control) = attached.parts();
                    execute_plan(
                        universe,
                        ledger,
                        checkpoints,
                        control,
                        runtime,
                        self,
                        host,
                        cancellation,
                        &mut failed_attempt_fuel,
                    )
                };
                let should_rewind = matches!(&execution, Ok(PlanExecution::Suspended(_)));
                let mut discarded_fuel = 0;
                if should_rewind {
                    let delivered_after = runtime.delivered_commands;
                    self.replayed_delivered_tokens = self
                        .replayed_delivered_tokens
                        .saturating_add(delivered_after.saturating_sub(delivered_before) as u64);
                    let (anchor_slot, attempt_fuel, replay_region) = {
                        let (_, _, _, control) = attached.parts();
                        let anchor_slot = runtime.latest_replay_anchor_slot();
                        let replay_region =
                            anchor_slot.map(|slot| slot.region_key(runtime, self));
                        (
                            anchor_slot,
                            control.fuel_burned().saturating_sub(fuel_before),
                            replay_region,
                        )
                    };
                    let Some(anchor_slot) = anchor_slot else {
                        return (Err(SessionError::ResourceReplayAnchorMissing), attempt_fuel);
                    };
                    self.resource_replay_region = replay_region;
                    let replayed_from_job_start = matches!(anchor_slot, ReplayAnchorSlot::JobStart);
                    let releases = {
                        let (_, _, mut checkpoints, _) = attached.parts();
                        runtime
                            .history
                            .rewind_after_anchor(anchor_slot, &mut checkpoints)
                    };
                    if let Err(error) =
                        attached.rewind_to_checkpoint(runtime.replay_anchor_key(anchor_slot))
                    {
                        return (Err(SessionError::RetainedEngine(error)), attempt_fuel);
                    }
                    for release in releases {
                        let (universe, _, _, control) = attached.parts();
                        release.apply(control, universe);
                    }
                    if !replayed_from_job_start && let Some(boundary) = self.plan.restart_boundary {
                        let root_anchor = boundary.position;
                        let bytes = Arc::from(source_file_bytes(
                            &self.plan.source,
                            self.root_source_is_byte_projection,
                        ));
                        let (_, _, _, control) = attached.parts();
                        if let Err(error) =
                            control.rebind_root_source_for_editor(bytes, root_anchor)
                        {
                            return (Err(error.into()), attempt_fuel);
                        }
                    }
                    if replayed_from_job_start {
                        let bytes: Arc<[u8]> = Arc::from(source_file_bytes(
                            &self.plan.source,
                            self.root_source_is_byte_projection,
                        ));
                        let (universe, _, _, control) = attached.parts();
                        control
                            .capabilities_mut()
                            .set_startup_job_name(&self.job_name);
                        if let Err(error) = start_candidate_job(universe, control, self, bytes) {
                            return (Err(error), attempt_fuel);
                        }
                    }
                    discarded_fuel = attempt_fuel;
                }
                // Terminal command and mode owners remain attached until the
                // aggregate accept/reject barrier explicitly settles them. Drop is
                // reserved for unwinding before an attachment can be published.
                attached.park();
                (execution, discarded_fuel)
            })
            .map_err(SessionError::RetainedEngine)?;
        self.runtime = runtime;
        self.cumulative_fuel = self.cumulative_fuel.saturating_add(discarded_fuel);
        self.discarded_fuel = self.discarded_fuel.saturating_add(discarded_fuel);
        let result = match execution {
            Ok(result) => result,
            Err(error) => {
                self.cumulative_fuel = self.cumulative_fuel.saturating_add(failed_attempt_fuel);
                return Err(error);
            }
        };
        match result {
            PlanExecution::Suspended(need) => {
                // A declined host answer is the only resource path that
                // rewinds this candidate. Ready and unavailable answers
                // are installed during the same canonical operation.
                self.resource_restarts = self.resource_restarts.saturating_add(1);
                self.replayed_dispatches = self.replayed_dispatches.saturating_add(1);
                self.suspension_serial = self.suspension_serial.saturating_add(1);
                self.generation = Some(generation);
                Ok(RevisionCandidateResult::AwaitingResources(need))
            }
            PlanExecution::Complete(completion, fuel) => {
                self.advance_calls = self
                    .advance_calls
                    .saturating_add(completion.delivered_commands as u64);
                // The command ledger is monotonic across host waits and
                // full replay. Discarded attempts have already been
                // charged above, so completion contributes only the
                // ledger high-water mark rather than the same prefix a
                // second time.
                self.cumulative_fuel = self.cumulative_fuel.max(fuel);
                self.completed = Some(*completion);
                self.generation = Some(generation);
                Ok(RevisionCandidateResult::Complete)
            }
        }
    }

    #[must_use]
    pub const fn suspension_serial(&self) -> u64 {
        self.suspension_serial
    }

    /// Returns the last actual retained checkpoint used to rewind for a
    /// resource answer.  The value is stable across host retries and is not a
    /// substitute for the process-local suspension serial.
    #[must_use]
    pub const fn resource_replay_region_key(&self) -> Option<ResourceReplayRegionKey> {
        self.resource_replay_region
    }

    pub fn set_cumulative_fuel_limit(&mut self, limit: u64) {
        self.cumulative_fuel_limit = limit.max(1);
    }

    pub fn set_execution_budgets(&mut self, budgets: tex_exec::ExecutionBudgets) {
        self.execution_budgets = budgets;
    }

    /// Selects the provenance consumers and their independent retention
    /// budgets for this candidate's fresh or loaded engine job.
    pub fn set_provenance_config(
        &mut self,
        demand: tex_state::ProvenanceDemand,
        budgets: tex_state::ProvenanceBudgets,
    ) {
        self.provenance_demand = demand;
        self.provenance_budgets = budgets;
    }

    #[must_use]
    pub const fn execution_telemetry(&self) -> tex_exec::ExecutionTelemetry {
        tex_exec::ExecutionTelemetry {
            cold_starts: 1,
            advance_calls: self.advance_calls,
            suspensions: self.suspension_serial,
            resource_restarts: self.resource_restarts,
            local_step_retries: self.suspension_serial,
            replayed_delivered_tokens: self.replayed_delivered_tokens,
            replayed_dispatches: self.replayed_dispatches,
            cumulative_fuel: self.cumulative_fuel,
            discarded_fuel: self.discarded_fuel,
        }
    }

    #[must_use]
    pub fn retention_metrics(&self) -> RetentionMetrics {
        let diagnostic_bytes = self.plan.source.len();
        let output_bytes = self.completed.as_ref().map_or(0, |completion| {
            detached_output_bytes(&completion.completion)
        });
        RetentionMetrics {
            checkpoint_root_bytes: self
                .completed
                .as_ref()
                .map_or(0, |completion| completion.checkpoint_retained_bytes),
            checkpoint_shared_owner_bytes: self
                .completed
                .as_ref()
                .map_or(0, |completion| completion.checkpoint_shared_owner_bytes),
            checkpoint_metadata_bytes: self
                .completed
                .as_ref()
                .map_or(0, |completion| completion.checkpoint_metadata_bytes),
            detached_boundary_bytes: self
                .completed
                .as_ref()
                .map_or(0, |completion| completion.detached_boundary_bytes),
            diagnostic_bytes,
            output_bytes,
            protected_overage_bytes: self.completed.as_ref().map_or(0, |completion| {
                completion.checkpoint_protected_overage_bytes
            }),
            job_start_anchor_bytes: self.job_start_image.as_ref().map_or(0, |image| image.len()),
        }
    }

    #[must_use]
    pub fn resolve_frozen_diagnostic_primary(
        &self,
        frozen: &tex_exec::FrozenDiagnosticOrigin,
    ) -> Option<ResolvedSourceLocation> {
        resolve_frozen(frozen)
    }

    /// Returns the terminal, handle-free resource projection after completion.
    /// Suspended and not-yet-driven candidates expose no projection.
    #[must_use]
    pub fn completion_resource_discovery(&self) -> Option<CompletionResourceDiscovery<'_>> {
        self.completed
            .as_ref()
            .map(|completed| CompletionResourceDiscovery {
                output_id: self.session_output_id,
                revision: self.plan.revision,
                content_hash: ContentHash::from_bytes(self.plan.source.as_bytes()),
                completion: &completed.completion,
            })
    }

    /// Rejects this candidate, dropping any current generation and returning
    /// the session's candidate slot for immediate reuse.
    pub fn reject(mut self) {
        drop(self.generation.take());
    }
}

enum PlanExecution {
    Suspended(ResourceNeed),
    Complete(Box<CandidateCompletion>, u64),
}

#[cfg(test)]
thread_local! {
    static PANIC_AFTER_CANDIDATE_OWNERS_DETACH: std::cell::Cell<bool> = const {
        std::cell::Cell::new(false)
    };
}

#[cfg(test)]
fn arm_candidate_owner_unwind_for_test() {
    PANIC_AFTER_CANDIDATE_OWNERS_DETACH.with(|armed| armed.set(true));
}

struct CandidateRuntime {
    history: LiveHistoryState,
    delivered_commands: usize,
    job_start_image: Option<Arc<[u8]>>,
}

#[derive(Clone, Copy)]
enum ReplayAnchorSlot {
    JobStart,
    CurrentCandidate,
    History(usize),
}

impl ReplayAnchorSlot {
    fn region_key(
        self,
        runtime: &CandidateRuntime,
        candidate: &RevisionCandidate,
    ) -> ResourceReplayRegionKey {
        let boundary = match self {
            Self::JobStart => {
                return ResourceReplayRegionKey::new(0, ResourceReplayBoundary::JobStart, 0);
            }
            Self::CurrentCandidate => candidate.plan.restart_boundary,
            Self::History(index) => runtime.history.entries.get(index).map(|entry| entry.record.key()),
        };
        boundary.map_or_else(
            || ResourceReplayRegionKey::new(0, ResourceReplayBoundary::JobStart, 0),
            |key| {
                let boundary = match key.boundary {
                    EngineBoundary::JobStart => ResourceReplayBoundary::JobStart,
                    EngineBoundary::OuterParagraphEnd => ResourceReplayBoundary::OuterParagraphEnd,
                };
                ResourceReplayRegionKey::new(key.position as u64, boundary, key.ordinal)
            },
        )
    }
}

impl CandidateRuntime {
    fn latest_replay_anchor_slot(&self) -> Option<ReplayAnchorSlot> {
        if let Some(index) = self
            .history
            .entries
            .iter()
            .rposition(|entry| entry.key.is_some())
        {
            return Some(ReplayAnchorSlot::History(index));
        }
        if self.history.current_candidate_replay_anchor.is_some() {
            return Some(ReplayAnchorSlot::CurrentCandidate);
        }
        self.history
            .job_start_replay_anchor
            .is_some()
            .then_some(ReplayAnchorSlot::JobStart)
    }

    fn replay_anchor_key(&self, slot: ReplayAnchorSlot) -> &tex_exec::RetainedCheckpointKey {
        match slot {
            ReplayAnchorSlot::JobStart => self
                .history
                .job_start_replay_anchor
                .as_ref()
                .expect("JobStart replay anchor remains retained"),
            ReplayAnchorSlot::CurrentCandidate => self
                .history
                .current_candidate_replay_anchor
                .as_ref()
                .expect("candidate replay anchor remains retained"),
            ReplayAnchorSlot::History(index) => self.history.entries[index]
                .key
                .as_ref()
                .expect("history replay anchor remains retained"),
        }
    }
}

struct LiveConvergence {
    accepted: Arc<[BoundaryRecord]>,
    initial_next_old: usize,
    next_old: usize,
    edit: Option<RevisionEditMap>,
    restart: BoundaryKey,
    matched: Option<(BoundaryKey, BoundaryKey)>,
    schedule_diverged: bool,
}

struct LiveHistoryEntry {
    record: BoundaryRecord,
    key: Option<tex_exec::RetainedCheckpointKey>,
    retention: Option<tex_exec::CheckpointRetention>,
}

struct LiveHistoryState {
    revision: RevisionId,
    entries: Vec<LiveHistoryEntry>,
    occurrences: HashMap<(usize, EngineBoundary), u32>,
    paragraphs: usize,
    job_start_replay_anchor: Option<tex_exec::RetainedCheckpointKey>,
    current_candidate_replay_anchor: Option<tex_exec::RetainedCheckpointKey>,
    checkpoint_budget: usize,
    shared_owner_charges: BTreeMap<
        (
            tex_exec::CheckpointOwnerKey,
            tex_exec::CheckpointOwnerFamily,
        ),
        SharedOwnerRetention,
    >,
    checkpoint_metadata_bytes: usize,
    protected_overage_bytes: usize,
    convergence: Option<LiveConvergence>,
}

#[derive(Clone, Copy)]
struct SharedOwnerRetention {
    bytes: usize,
    restart_roots: usize,
}

impl LiveHistoryState {
    fn new(
        revision: RevisionId,
        checkpoint_budget: usize,
        convergence: Option<LiveConvergence>,
    ) -> Self {
        Self {
            revision,
            entries: Vec::new(),
            occurrences: HashMap::new(),
            paragraphs: 0,
            job_start_replay_anchor: None,
            current_candidate_replay_anchor: None,
            checkpoint_budget,
            shared_owner_charges: BTreeMap::new(),
            checkpoint_metadata_bytes: 0,
            protected_overage_bytes: 0,
            convergence,
        }
    }

    fn take_records(&mut self) -> Vec<BoundaryRecord> {
        std::mem::take(&mut self.entries)
            .into_iter()
            .map(|entry| entry.record)
            .collect()
    }

    fn convergence_target(&mut self, record: &BoundaryRecord) -> Option<BoundaryKey> {
        let comparison = self.convergence.as_mut()?;
        if comparison.matched.is_some() || comparison.schedule_diverged {
            return None;
        }
        // A restored rooted candidate carries the selected boundary as its
        // inherited first row. A materialized JobStart publishes the same
        // anchor before consuming input. Neither is newly executed work.
        if self.entries.is_empty() && record.key == comparison.restart {
            return None;
        }
        let Some(old) = comparison.accepted.get(comparison.next_old) else {
            comparison.schedule_diverged = true;
            return None;
        };
        let mapped_position = comparison
            .edit
            .and_then(|edit| edit.map_position(old.key.position))
            .or_else(|| comparison.edit.is_none().then_some(old.key.position));
        let Some(mapped_position) = mapped_position else {
            comparison.schedule_diverged = true;
            return None;
        };
        let mapped = BoundaryKey {
            position: mapped_position,
            boundary: old.key.boundary,
            ordinal: old.key.ordinal,
        };
        if mapped != record.key {
            comparison.schedule_diverged = true;
            return None;
        }
        comparison.next_old = comparison.next_old.saturating_add(1);
        Some(old.key)
    }

    fn record_convergence_match(&mut self, old: BoundaryKey, new: BoundaryKey) {
        if let Some(comparison) = self.convergence.as_mut() {
            comparison.matched = Some((old, new));
        }
    }

    fn convergence_match(&self) -> Option<(BoundaryKey, BoundaryKey)> {
        self.convergence
            .as_ref()
            .and_then(|comparison| comparison.matched)
    }

    fn inherit_boundary(&mut self, inherited: InheritedBoundary) {
        let evidence = inherited.evidence;
        let boundary = evidence.boundary();
        let position = evidence.position();
        let ordinal = evidence.ordinal();
        debug_assert!(self.entries.is_empty());
        if inherited.publish_record {
            self.occurrences
                .insert((position, boundary), ordinal.saturating_add(1));
            self.observe_shared_owners(inherited.retention);
            self.checkpoint_metadata_bytes = self
                .checkpoint_metadata_bytes
                .max(inherited.retention.checkpoint_metadata_bytes());
            self.entries.push(LiveHistoryEntry {
                record: BoundaryRecord {
                    revision: self.revision,
                    key: BoundaryKey {
                        position,
                        boundary,
                        ordinal,
                    },
                    effect_prefix: evidence.effect_prefix(),
                    artifact_prefix: evidence.artifact_prefix(),
                    reachable_state_identity: evidence.reachable_state_identity(),
                    direct_convergence_source: None,
                },
                key: Some(inherited.key),
                retention: Some(inherited.retention),
            });
        } else {
            // The accepted history already owns the detached evidence for
            // this selected root. The fork moved the same owner-relative key
            // into the current generation, so retain it as a candidate-local
            // replay fallback without publishing a duplicate history row.
            self.current_candidate_replay_anchor = Some(inherited.key);
        }
    }

    fn retained_restart_root_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|entry| entry.key.is_some())
            .count()
    }

    fn restart_metadata_bytes(&self) -> usize {
        self.retained_restart_root_count()
            .saturating_mul(self.checkpoint_metadata_bytes)
    }

    fn detached_boundary_bytes(&self) -> usize {
        self.entries
            .len()
            .saturating_mul(size_of::<BoundaryRecord>())
    }

    fn retained_bytes(&self) -> usize {
        self.shared_owner_bytes()
            .saturating_add(self.restart_metadata_bytes())
            .saturating_add(self.detached_boundary_bytes())
    }

    fn shared_owner_bytes(&self) -> usize {
        self.shared_owner_charges
            .values()
            .map(|charge| charge.bytes)
            .fold(0_usize, usize::saturating_add)
    }

    fn observe_shared_owners(&mut self, retention: tex_exec::CheckpointRetention) {
        for charge in retention.shared_owners() {
            self.shared_owner_charges
                .entry((charge.owner(), charge.family()))
                .and_modify(|retained| {
                    retained.bytes = retained.bytes.max(charge.bytes());
                    retained.restart_roots = retained.restart_roots.saturating_add(1);
                })
                .or_insert(SharedOwnerRetention {
                    bytes: charge.bytes(),
                    restart_roots: 1,
                });
        }
    }

    fn release_shared_owners(&mut self, retention: tex_exec::CheckpointRetention) {
        for charge in retention.shared_owners() {
            let key = (charge.owner(), charge.family());
            let remove = {
                let retained = self
                    .shared_owner_charges
                    .get_mut(&key)
                    .expect("released checkpoint owner was observed at publication");
                retained.restart_roots = retained
                    .restart_roots
                    .checked_sub(1)
                    .expect("checkpoint owner reference count underflow");
                retained.restart_roots == 0
            };
            if remove {
                self.shared_owner_charges.remove(&key);
            }
        }
    }

    /// Retains only the boundary prefix that is reachable from a replay
    /// anchor.  A resource miss may occur after a candidate has published one
    /// or more later checkpoints; those rows belong to the discarded suffix,
    /// even though the aggregate engine roots are rewound separately.
    fn rewind_after_anchor(
        &mut self,
        slot: ReplayAnchorSlot,
        retained: &mut tex_exec::RetainedCheckpointStore<'_>,
    ) -> Vec<tex_exec::EngineCheckpointRelease> {
        let (keep, selected_source) = match slot {
            ReplayAnchorSlot::History(index) => (
                index.saturating_add(1).min(self.entries.len()),
                self.entries
                    .get(index)
                    .and_then(|entry| entry.record.direct_convergence_source),
            ),
            ReplayAnchorSlot::JobStart => (
                self.entries
                    .iter()
                    .position(|entry| entry.record.key.boundary == EngineBoundary::JobStart)
                    .map_or(0, |index| index.saturating_add(1)),
                None,
            ),
            ReplayAnchorSlot::CurrentCandidate => (0, None),
        };
        let mut releases = Vec::new();
        while self.entries.len() > keep {
            let entry = self.entries.pop().expect("entry exceeds keep length");
            if let Some(key) = entry.key {
                let release = retained
                    .release(key)
                    .expect("replayed candidate suffix owns a live checkpoint key");
                releases.push(release);
                if let Some(retention) = entry.retention {
                    self.release_shared_owners(retention);
                }
            }
        }
        self.paragraphs = self
            .entries
            .iter()
            .filter(|entry| entry.record.key.boundary == EngineBoundary::OuterParagraphEnd)
            .count();
        self.occurrences.clear();
        for entry in &self.entries {
            self.occurrences
                .entry((entry.record.key.position, entry.record.key.boundary))
                .and_modify(|next| *next = (*next).max(entry.record.key.ordinal.saturating_add(1)))
                .or_insert(entry.record.key.ordinal.saturating_add(1));
        }
        if let Some(convergence) = self.convergence.as_mut() {
            convergence.next_old = selected_source
                .and_then(|source| {
                    convergence
                        .accepted
                        .iter()
                        .position(|record| record.key == source)
                })
                .map_or(convergence.initial_next_old, |index| {
                    index.saturating_add(1)
                });
            convergence.matched = None;
            convergence.schedule_diverged = false;
        }
        self.protected_overage_bytes = self.retained_bytes().saturating_sub(self.checkpoint_budget);
        releases
    }

    fn restart_victim(&self) -> Option<usize> {
        self.entries
            .iter()
            .enumerate()
            .find(|(index, entry)| {
                *index != 0
                    && entry.key.is_some()
                    && entry.record.key.boundary == EngineBoundary::OuterParagraphEnd
            })
            .or_else(|| {
                self.entries
                    .iter()
                    .enumerate()
                    .find(|(index, entry)| *index != 0 && entry.key.is_some())
            })
            .map(|(index, _)| index)
    }

    fn evidence_victim(&self) -> Option<usize> {
        if self.entries.len() <= 2 {
            return None;
        }
        let newest = self.entries.len() - 1;
        self.entries
            .iter()
            .enumerate()
            .find(|(index, entry)| {
                *index != 0
                    && *index != newest
                    && entry.record.key.boundary == EngineBoundary::OuterParagraphEnd
            })
            .or_else(|| {
                self.entries
                    .iter()
                    .enumerate()
                    .find(|(index, _)| *index != 0 && *index != newest)
            })
            .map(|(index, _)| index)
    }

    fn take_budget_release(
        &mut self,
        retained: &mut tex_exec::RetainedCheckpointStore<'_>,
    ) -> Option<tex_exec::EngineCheckpointRelease> {
        while self.retained_bytes() > self.checkpoint_budget {
            if let Some(victim) = self.restart_victim() {
                let entry = &mut self.entries[victim];
                let key = entry
                    .key
                    .take()
                    .expect("restart victim owns a retained key");
                let release = retained
                    .release(key)
                    .expect("publication owns the retained checkpoint key");
                let retention = entry
                    .retention
                    .take()
                    .expect("restart victim owns a retention descriptor");
                self.release_shared_owners(retention);
                self.protected_overage_bytes =
                    self.retained_bytes().saturating_sub(self.checkpoint_budget);
                return Some(release);
            }
            let Some(victim) = self.evidence_victim() else {
                break;
            };
            let removed = self.entries.remove(victim);
            debug_assert!(removed.key.is_none());
            debug_assert!(removed.retention.is_none());
        }
        self.protected_overage_bytes = self.retained_bytes().saturating_sub(self.checkpoint_budget);
        None
    }
}

struct LiveHistorySink<'state, 'generation> {
    state: &'state mut LiveHistoryState,
    retained: tex_exec::RetainedCheckpointStore<'generation>,
    pending_release: Option<tex_exec::EngineCheckpointRelease>,
}

impl CheckpointSink for LiveHistorySink<'_, '_> {
    fn wants_reachable_state_identity(&self, _boundary: EngineBoundary) -> bool {
        true
    }

    fn checkpoint(&mut self, checkpoint: EngineCheckpoint, universe: &tex_state::Universe) {
        let position = checkpoint.root_anchor();
        let boundary = checkpoint.boundary();
        if boundary == EngineBoundary::OuterParagraphEnd {
            self.state.paragraphs = self.state.paragraphs.saturating_add(1);
        }
        let ordinal = *self
            .state
            .occurrences
            .entry((position, boundary))
            .or_default();
        self.state
            .occurrences
            .insert((position, boundary), ordinal.saturating_add(1));
        let mut record = BoundaryRecord {
            revision: self.state.revision,
            key: BoundaryKey {
                position,
                boundary,
                ordinal,
            },
            effect_prefix: checkpoint.effect_prefix_len(),
            artifact_prefix: checkpoint.artifact_prefix_len(),
            reachable_state_identity: checkpoint.reachable_state_identity(),
            direct_convergence_source: None,
        };
        if let Some(old_key) = self.state.convergence_target(&record)
            && let Some(prior) = self.retained.detached_checkpoint_at(
                old_key.position,
                old_key.boundary,
                old_key.ordinal,
            )
            && checkpoint.reachable_state_matches(prior, universe)
        {
            record.direct_convergence_source = Some(old_key);
            self.state.record_convergence_match(old_key, record.key);
        }
        let retention = checkpoint.retention();
        let evidence = tex_exec::RetainedBoundaryEvidence::new(
            self.state.revision.raw(),
            position,
            boundary,
            ordinal,
            checkpoint.effect_prefix_len(),
            checkpoint.artifact_prefix_len(),
            checkpoint.reachable_state_identity(),
        );
        if boundary == EngineBoundary::JobStart {
            // The detached frozen anchor remains the session's cold fallback,
            // while this candidate-local root lets a miss before the first
            // paragraph unwind in place. It is intentionally kept out of the
            // accepted history/budget rows; the protected JobStart lane row is
            // settled with the candidate generation itself.
            self.state.entries.push(LiveHistoryEntry {
                record,
                key: None,
                retention: None,
            });
            self.state.job_start_replay_anchor =
                Some(self.retained.retain_boundary(checkpoint, evidence));
            return;
        }
        self.state.observe_shared_owners(retention);
        self.state.checkpoint_metadata_bytes = self
            .state
            .checkpoint_metadata_bytes
            .max(retention.checkpoint_metadata_bytes());
        let key = self.retained.retain_boundary(checkpoint, evidence);
        self.state.entries.push(LiveHistoryEntry {
            record,
            key: Some(key),
            retention: Some(retention),
        });
    }

    fn take_checkpoint_release(&mut self) -> Option<tex_exec::EngineCheckpointRelease> {
        self.pending_release
            .take()
            .or_else(|| self.state.take_budget_release(&mut self.retained))
    }

    fn stop_requested(&self) -> bool {
        self.state.convergence_match().is_some()
    }
}

impl LiveHistorySink<'_, '_> {
    fn release_job_start_replay_anchor(
        &mut self,
        control: &mut MainControl,
        universe: &mut Universe,
    ) {
        let Some(key) = self.state.job_start_replay_anchor.take() else {
            return;
        };
        let release = self
            .retained
            .release_job_start(key)
            .expect("candidate-local JobStart root remains live until completion");
        release.apply(control, universe);
    }
}

fn initialize_candidate_runtime(
    universe: &mut Universe,
    ledger: &mut OutputLedger,
    mut checkpoints: tex_exec::RetainedCheckpointStore<'_>,
    candidate: &mut RevisionCandidate,
    control: &mut Option<MainControl>,
) -> Result<CandidateRuntime, SessionError> {
    let rooted_restart = control.is_some()
        && candidate
            .plan
            .restart_boundary
            .is_some_and(|key| key.boundary != EngineBoundary::JobStart);
    let rooted = control.is_some();
    let materialized_job_start = candidate.materialized_job_start;
    universe.set_provenance_config(candidate.provenance_demand, candidate.provenance_budgets);
    if !rooted_restart && let Err(error) = universe.begin_retained_session() {
        return Err(error.into());
    }
    // Identity owners must see every job mutation, including fresh profile,
    // registered input, and JobStart setup. Batch execution never selects
    // this demand path and therefore performs none of the added hash work.
    universe.enable_reachable_state_identity();
    universe.set_interaction_mode(tex_state::InteractionMode::Nonstop);
    if !rooted
        && !materialized_job_start
        && let Err(error) = install_plain_catcodes(universe)
    {
        return Err(error);
    }
    if materialized_job_start {
        register_materialized_primitives(universe, candidate.profile, candidate.compatibility)?;
        validate_materialized_font_policy(universe, candidate.required_font_layout_policy)?;
    }
    for (path, bytes) in &candidate.registered_inputs {
        if let Err(error) = universe
            .world_mut()
            .set_shared_memory_file(path, bytes.clone())
        {
            return Err(error.into());
        }
    }
    let bytes: Arc<[u8]> = Arc::from(source_file_bytes(
        &candidate.plan.source,
        candidate.root_source_is_byte_projection,
    ));
    prepare_candidate_control(universe, candidate, control, materialized_job_start)?;
    if !rooted_restart
        && candidate.profile.dialect() == tex_command::CommandDialect::Pdftex14029
        && let Some(enabled) = candidate.pdf_output_mode
    {
        // pdftex.web §1515 applies the process `--output-format` choice only
        // after a format image has been loaded. Keep that one-shot host
        // override in the JobStart transition so later checkpoint restarts
        // retain TeX's own live `\pdfoutput` value.
        universe
            .command_context()
            .expect("JobStart output-mode override has live state")
            .assign_int_param(
                IntParam::PDF_OUTPUT,
                i32::from(enabled),
                AssignmentScope::Global,
            )
            .expect("pdfTeX output parameter is admitted");
    }
    let control = control
        .as_mut()
        .expect("candidate control is installed before runtime initialization");
    if rooted_restart {
        let anchor = candidate
            .plan
            .restart_boundary
            .expect("a rooted restart has an exact selected boundary")
            .position;
        control.rebind_root_source_for_editor(Arc::clone(&bytes), anchor)?;
    }
    control
        .set_fuel_limit(candidate.cumulative_fuel_limit)
        .expect("candidate fuel limit is positive");
    control.enable_reachable_state_identity(universe);
    let convergence = candidate
        .comparison_start
        .zip(candidate.plan.restart_boundary)
        .map(|(next_old, restart)| LiveConvergence {
            accepted: Arc::clone(&candidate.comparison_history),
            initial_next_old: next_old,
            next_old,
            edit: candidate.plan.edit_map,
            restart,
            matched: None,
            schedule_diverged: false,
        });
    let mut history = LiveHistoryState::new(
        candidate.plan.revision,
        candidate.checkpoint_budget,
        convergence,
    );
    if let Some(inherited) = candidate.inherited_boundary.take() {
        debug_assert!(rooted);
        history.inherit_boundary(inherited);
        while let Some(release) = history.take_budget_release(&mut checkpoints) {
            release.apply(control, universe);
        }
    }
    if !rooted_restart {
        if !rooted {
            if let Err(error) = ledger.commit_job_start(
                control,
                universe,
                &mut LiveHistorySink {
                    state: &mut history,
                    retained: checkpoints,
                    pending_release: None,
                },
            ) {
                return Err(error.into());
            }
            if candidate.job_start_image.is_none() {
                let image = universe
                    .capture_format_image()
                    .map_err(SessionError::Format)?;
                candidate.job_start_image = Some(image.into_bytes().into());
            }
        }
        start_candidate_job(universe, control, candidate, bytes)?;
    }
    Ok(CandidateRuntime {
        history,
        delivered_commands: 0,
        job_start_image: candidate.job_start_image.clone(),
    })
}

#[allow(clippy::too_many_arguments)] // Candidate execution keeps each mutable subsystem owner explicit.
fn execute_plan(
    universe: &mut Universe,
    ledger: &mut OutputLedger,
    checkpoints: tex_exec::RetainedCheckpointStore<'_>,
    control: &mut MainControl,
    runtime: &mut CandidateRuntime,
    candidate: &RevisionCandidate,
    host: &mut dyn ResourceHost,
    cancellation: &Cancellation,
    failed_attempt_fuel: &mut u64,
) -> Result<PlanExecution, SessionError> {
    let fuel_before = control.fuel_burned();
    let result = execute_plan_inner(
        universe,
        ledger,
        checkpoints,
        control,
        runtime,
        candidate,
        host,
        cancellation,
    );
    if result.is_err() {
        *failed_attempt_fuel = control.fuel_burned().saturating_sub(fuel_before);
    }
    result
}

#[allow(clippy::too_many_arguments)] // Candidate execution keeps each mutable subsystem owner explicit.
fn execute_plan_inner(
    universe: &mut Universe,
    ledger: &mut OutputLedger,
    checkpoints: tex_exec::RetainedCheckpointStore<'_>,
    control: &mut MainControl,
    runtime: &mut CandidateRuntime,
    candidate: &RevisionCandidate,
    host: &mut dyn ResourceHost,
    cancellation: &Cancellation,
) -> Result<PlanExecution, SessionError> {
    let CandidateRuntime {
        history,
        delivered_commands,
        job_start_image,
    } = runtime;
    let mut sink = LiveHistorySink {
        state: history,
        retained: checkpoints,
        pending_release: None,
    };
    loop {
        if cancellation.is_cancelled() {
            return Err(SessionError::Execute(
                tex_exec::ExecError::ExecutionCancelled,
            ));
        }
        let budget_usage = [
            (
                "steps",
                candidate.execution_budgets.steps,
                u64::try_from(*delivered_commands).unwrap_or(u64::MAX),
            ),
            (
                "live input frames",
                candidate.execution_budgets.input_frames,
                u64::try_from(control.input_level_count()).unwrap_or(u64::MAX),
            ),
            (
                "environment journal bytes",
                candidate.execution_budgets.journal_bytes,
                u64::try_from(
                    universe
                        .state_journal_bytes()
                        .map_err(SessionError::Universe)?,
                )
                .unwrap_or(u64::MAX),
            ),
            (
                "pending effects",
                candidate.execution_budgets.effects,
                u64::try_from(universe.world().effect_records().len()).unwrap_or(u64::MAX),
            ),
        ];
        for (resource, limit, attempted) in budget_usage {
            if attempted > limit {
                return Err(SessionError::Execute(
                    tex_exec::ExecError::ResourceBudgetExceeded {
                        resource,
                        limit,
                        attempted,
                    },
                ));
            }
        }
        // TeX82 §93's `succumb` reaches §81's `jump_out`, but a revision
        // candidate is still transactional: a fatal candidate must not be
        // accepted as a normal detached output. `step` retains the captured
        // source evidence and returns the fatal to the outer host, which may
        // publish its diagnostic effects without publishing the revision.
        let step = {
            let mut resource_provider = ResourceHostProvider::new(host);
            CanonicalStepRunner::new(control, universe, ledger).step_with_resource_provider(
                &mut sink,
                cancellation,
                &mut resource_provider,
            )
        };
        match step {
            CanonicalStepResult::Progress(step)
            | CanonicalStepResult::Committed(step)
            | CanonicalStepResult::Completed(step) => {
                *delivered_commands = delivered_commands.saturating_add(1);
                if u64::try_from(*delivered_commands).unwrap_or(u64::MAX)
                    > candidate.execution_budgets.steps
                {
                    return Err(SessionError::Execute(
                        tex_exec::ExecError::ResourceBudgetExceeded {
                            resource: "steps",
                            limit: candidate.execution_budgets.steps,
                            attempted: u64::try_from(*delivered_commands).unwrap_or(u64::MAX),
                        },
                    ));
                }
                if sink.stop_requested()
                    && !matches!(step, MainControlStep::End | MainControlStep::EndOfInput)
                {
                    let dependencies = candidate
                        .accepted_dependencies
                        .iter()
                        .cloned()
                        .chain(universe.world().input_dependencies())
                        .collect::<std::collections::BTreeSet<_>>()
                        .into_iter()
                        .collect();
                    sink.release_job_start_replay_anchor(control, universe);
                    let completion = ledger.detach_checkpoint_prefix(control, universe)?;
                    let checkpoint_retained_bytes = sink.state.retained_bytes();
                    let checkpoint_shared_owner_bytes = sink.state.shared_owner_bytes();
                    let checkpoint_metadata_bytes = sink.state.restart_metadata_bytes();
                    let detached_boundary_bytes = sink.state.detached_boundary_bytes();
                    let checkpoint_protected_overage_bytes = sink.state.protected_overage_bytes;
                    return Ok(PlanExecution::Complete(
                        Box::new(CandidateCompletion {
                            completion,
                            history: sink.state.take_records(),
                            dependencies,
                            delivered_commands: *delivered_commands,
                            format_dump: None,
                            checkpoint_retained_bytes,
                            checkpoint_shared_owner_bytes,
                            checkpoint_metadata_bytes,
                            detached_boundary_bytes,
                            checkpoint_protected_overage_bytes,
                            job_start_image: job_start_image
                                .take()
                                .expect("every executing candidate owns a frozen JobStart anchor"),
                        }),
                        control.fuel_burned(),
                    ));
                }
                if matches!(step, MainControlStep::End | MainControlStep::EndOfInput) {
                    let dependencies = universe.world().input_dependencies().collect();
                    // Format dumping replaces the command timeline with the
                    // post-dump empty owner. Release the candidate-local
                    // JobStart root while its captured command summary still
                    // addresses the live timeline.
                    sink.release_job_start_replay_anchor(control, universe);
                    let format_dump = control
                        .take_format_dump(universe)
                        .map_err(SessionError::FormatDump)?;
                    let terminal =
                        ledger
                            .terminal_receipt(control, universe, step)
                            .map_err(|error| {
                                map_terminal_completion_error(
                                    error,
                                    control.fuel_burned(),
                                    control.fuel_limit(),
                                )
                            })?;
                    let completion = ledger.close_revision(
                        control,
                        universe,
                        &terminal,
                        EngineCompletionDemand::new(
                            candidate.profile.dialect() == tex_command::CommandDialect::Pdftex14029,
                        ),
                        0,
                    )?;
                    let checkpoint_retained_bytes = sink.state.retained_bytes();
                    let checkpoint_shared_owner_bytes = sink.state.shared_owner_bytes();
                    let checkpoint_metadata_bytes = sink.state.restart_metadata_bytes();
                    let detached_boundary_bytes = sink.state.detached_boundary_bytes();
                    let checkpoint_protected_overage_bytes = sink.state.protected_overage_bytes;
                    return Ok(PlanExecution::Complete(
                        Box::new(CandidateCompletion {
                            completion,
                            history: sink.state.take_records(),
                            dependencies,
                            delivered_commands: *delivered_commands,
                            format_dump,
                            checkpoint_retained_bytes,
                            checkpoint_shared_owner_bytes,
                            checkpoint_metadata_bytes,
                            detached_boundary_bytes,
                            checkpoint_protected_overage_bytes,
                            job_start_image: job_start_image
                                .take()
                                .expect("every executing candidate owns a frozen JobStart anchor"),
                        }),
                        control.fuel_burned(),
                    ));
                }
            }
            CanonicalStepResult::ResourceSuspended(need) => {
                return Ok(PlanExecution::Suspended(need));
            }
            CanonicalStepResult::ResourceNeed(need) => {
                // Every candidate operation installs a provider. This legacy
                // result is retained only as a typed guard for a missed
                // provider-aware call site; it must never drive replay.
                return Err(SessionError::ResourceNoProgress {
                    need: Box::new(need),
                });
            }
            CanonicalStepResult::Failed(error) => return Err(map_step_failure(error)),
        }
    }
}

fn map_terminal_completion_error(
    error: tex_exec::EngineCompletionError,
    burned: u64,
    limit: u64,
) -> SessionError {
    if matches!(
        error,
        tex_exec::EngineCompletionError::TerminalRevisionUnavailable
    ) && burned >= limit
    {
        SessionError::Execute(tex_exec::ExecError::CumulativeFuelExceeded {
            limit,
            attempted: burned.saturating_add(1),
        })
    } else {
        SessionError::EngineCompletion(error)
    }
}

fn register_materialized_primitives(
    universe: &mut Universe,
    profile: CommandProfile,
    compatibility: CommandCompatibility,
) -> Result<(), SessionError> {
    tex_exec::register_unexpandable_primitives(universe).map_err(SessionError::Format)?;
    tex_command::register_tex82_expandable_primitives(universe);
    if profile.capabilities().supports_etex() {
        tex_command::register_etex_expandable_primitives(universe);
        tex_exec::register_etex_unexpandable_primitives(universe);
    }
    if profile.capabilities().supports_pdftex() {
        tex_command::register_pdftex_expandable_primitives(universe);
        tex_command::register_pdftex_unexpandable_primitives(universe);
    }
    if compatibility == CommandCompatibility::Latex {
        tex_command::register_latex_expandable_primitives(universe);
    }
    Ok(())
}

fn validate_materialized_font_policy(
    universe: &mut Universe,
    required: Option<tex_fonts::FontLayoutPolicy>,
) -> Result<(), SessionError> {
    if required == Some(tex_fonts::FontLayoutPolicy::OpenTypePreferred)
        && let Some(font) = universe
            .command_context()
            .map_err(SessionError::Universe)?
            .font_artifact_recipes()
            .into_iter()
            .skip(1)
            .find(|font| font.layout_policy != tex_fonts::FontLayoutPolicy::OpenTypePreferred)
    {
        return Err(SessionError::FormatFontPolicy { name: font.name });
    }
    Ok(())
}

fn install_latex_compatibility(universe: &mut Universe) -> Result<(), SessionError> {
    tex_command::install_latex_expandable_primitives(universe);
    for character in ['{', '}', '$', '&', '#', '^', '_'] {
        universe
            .assign_code(
                CodeTableKind::Catcode,
                character,
                i64::from(tex_state::token::Catcode::Other as u8),
                AssignmentScope::Global,
            )
            .map_err(SessionError::Universe)?;
    }
    Ok(())
}

fn install_plain_catcodes(universe: &mut Universe) -> Result<(), SessionError> {
    use tex_state::token::Catcode;

    // `tex-state`'s INITEX defaults already assign Escape (`\`), Space (` `),
    // Comment (`%`), and Letter (`A-Z`, `a-z`).
    for (character, catcode) in [
        ('{', Catcode::BeginGroup),
        ('}', Catcode::EndGroup),
        ('$', Catcode::MathShift),
        ('&', Catcode::AlignmentTab),
        ('#', Catcode::Parameter),
        ('^', Catcode::Superscript),
        ('_', Catcode::Subscript),
        ('~', Catcode::Active),
    ] {
        universe
            .assign_code(
                CodeTableKind::Catcode,
                character,
                i64::from(catcode as u8),
                AssignmentScope::Global,
            )
            .map_err(SessionError::Universe)?;
    }
    Ok(())
}

fn prepare_candidate_control(
    universe: &mut Universe,
    candidate: &RevisionCandidate,
    control: &mut Option<MainControl>,
    materialized_job_start: bool,
) -> Result<(), SessionError> {
    if materialized_job_start
        && candidate.initex
        && !universe.reopen_empty_hyphenation_patterns_for_initex_job_start()
    {
        return Err(SessionError::Format(tex_state::FormatError::InvalidState(
            "fresh INITEX JobStart anchor contains initialized hyphenation data".to_owned(),
        )));
    }
    if control.is_none() && candidate.initex && !materialized_job_start {
        tex_command::install_tex82_expandable_primitives(universe);
        tex_exec::install_unexpandable_primitives(universe);
        if matches!(
            candidate.profile.dialect(),
            tex_command::CommandDialect::Etex26 | tex_command::CommandDialect::Pdftex14029
        ) {
            tex_command::install_etex_expandable_primitives(universe);
            tex_exec::install_etex_unexpandable_primitives(universe);
        }
        if candidate.profile.dialect() == tex_command::CommandDialect::Pdftex14029 {
            universe.enable_pdf_output();
            tex_command::install_pdftex_expandable_primitives(universe);
            tex_command::install_pdftex_unexpandable_primitives(universe);
        }
        if candidate.compatibility == CommandCompatibility::Latex {
            install_latex_compatibility(universe)?;
        }
    }
    control.get_or_insert_with(|| {
        if candidate.initex {
            MainControl::prepared_initex(candidate.profile)
        } else {
            MainControl::with_profile(candidate.profile)
        }
    });
    let control = control
        .as_mut()
        .expect("candidate control was inserted in the owner slot");
    debug_assert_eq!(control.command_profile(), candidate.profile);
    control.set_initex_mode(candidate.initex);
    if candidate.profile.dialect() == tex_command::CommandDialect::Pdftex14029 {
        control.set_engine_binary(tex_exec::EngineBinaryIdentity::Pdftex14029);
    }
    // The frozen JobStart anchor is captured before startup framing invokes
    // `begin_job_*`, so install the executable's immutable capacity contract
    // here as part of the pre-job aggregate. Startup repeats this selection
    // idempotently after materialization.
    control.prepare_job_start_stores(universe);
    control.set_dvi_output(candidate.dvi_output);
    control
        .capabilities_mut()
        .set_startup_job_name(&candidate.job_name);
    Ok(())
}

fn start_candidate_job(
    universe: &mut Universe,
    control: &mut MainControl,
    candidate: &RevisionCandidate,
    bytes: Arc<[u8]>,
) -> Result<(), SessionError> {
    // tex.web §241 refreshes the four volatile clock cells at the same
    // lifecycle boundary that opens §536's transcript and frames §534's
    // startup line. This must precede root registration so §537's opening
    // parenthesis cannot overtake the banner/log prefix.
    control.begin_job_for_input(
        universe,
        candidate
            .root_framing_name
            .as_deref()
            .unwrap_or(&candidate.source_path),
        &candidate.job_name,
    );
    let mut registration = SourceRegistration::new(RegisteredSourceKind::Generated, bytes)
        .with_name(candidate.source_path.as_str())
        .with_framing(SourceFramingPolicy::Canonical);
    if let Some(name) = candidate.root_framing_name.as_deref() {
        registration = registration.with_framing_name(name);
    }
    control.register_root_source(registration)?;
    control.open_registered_root_framing(universe);
    Ok(())
}

/// Typed result of resolving an accepted rendered event against a DOM revision.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RenderedSourceResult {
    Current(ResolvedSourceLocation),
    Deleted { minted_revision: u64 },
    StaleRevision { accepted: RevisionId },
    OutputMismatch { accepted: RenderedOutputId },
}

struct RetainedRevisionGeneration {
    revision: RevisionId,
    generation: tex_exec::RetainedEngineGeneration,
    checkpoint_count: usize,
}

/// Long-lived incremental session backed by one reachability store and
/// retaining only an opaque coarse generation lease.
pub struct Session {
    job_name: String,
    source_path: String,
    reachability_store: ReachabilityStore,
    revision: RevisionId,
    output_id: RenderedOutputId,
    source: String,
    content_hash: ContentHash,
    history: Vec<BoundaryRecord>,
    dependencies: Vec<tex_state::InputDependency>,
    checkpoint_budget: usize,
    registered_inputs: BTreeMap<PathBuf, tex_state::SharedBytes>,
    accepted_retention: Option<RetentionMetrics>,
    required_font_layout_policy: Option<tex_fonts::FontLayoutPolicy>,
    job_clock: JobClock,
    utf8_input_as_bytes: bool,
    dvi_output: bool,
    /// pdftex.web §1515's process-selected output override. This is applied
    /// to the authoritative `\pdfoutput` cell after format materialization
    /// and before JobStart; it is not a downstream DVI receipt request.
    pdf_output_mode: Option<bool>,
    root_framing_name: Option<String>,
    root_source_is_byte_projection: bool,
    command_profile: CommandProfile,
    command_compatibility: CommandCompatibility,
    initex: bool,
    /// The sole accepted runtime generation. A candidate owns the only other
    /// generation while it is being driven; detached history never enters
    /// this slot.
    prior_generation: Option<RetainedRevisionGeneration>,
    accepted_completion: Option<Arc<DetachedEngineCompletion>>,
    retired_generations: usize,
    converged_candidate_generations: usize,
    candidate_lease: Arc<CandidateLeaseState>,
    /// Complete immutable pre-job base. It is checkpoint-owned data, not a
    /// retained runtime generation or a mutable journal lineage.
    job_start_image: Option<Arc<[u8]>>,
}

impl Session {
    /// Starts an editor session with no admitted generation.
    ///
    /// The caller supplies the reachability store and source directly; no
    /// mutable runtime template is retained or cloned.
    pub fn start(
        reachability_store: &ReachabilityStore,
        job_name: impl Into<String>,
        revision: RevisionId,
        source: impl Into<String>,
        checkpoint_budget: usize,
    ) -> Result<Self, SessionError> {
        Self::start_with_source_path(
            reachability_store,
            job_name,
            "<editor>",
            revision,
            source,
            checkpoint_budget,
        )
    }

    pub fn start_with_source_path(
        reachability_store: &ReachabilityStore,
        job_name: impl Into<String>,
        source_path: impl Into<String>,
        revision: RevisionId,
        source: impl Into<String>,
        checkpoint_budget: usize,
    ) -> Result<Self, SessionError> {
        Self::start_with_prepared_source(
            reachability_store.clone(),
            job_name,
            source_path,
            revision,
            source.into(),
            false,
            checkpoint_budget,
        )
    }

    pub fn start_with_source_bytes(
        reachability_store: &ReachabilityStore,
        job_name: impl Into<String>,
        source_path: impl Into<String>,
        revision: RevisionId,
        bytes: Vec<u8>,
        checkpoint_budget: usize,
    ) -> Result<Self, SessionError> {
        Self::start_with_source_bytes_owned(
            reachability_store.clone(),
            job_name,
            source_path,
            revision,
            bytes,
            checkpoint_budget,
        )
    }

    #[doc(hidden)]
    pub fn start_with_source_bytes_owned(
        reachability_store: ReachabilityStore,
        job_name: impl Into<String>,
        source_path: impl Into<String>,
        revision: RevisionId,
        bytes: Vec<u8>,
        checkpoint_budget: usize,
    ) -> Result<Self, SessionError> {
        let (source, byte_projection) = match String::from_utf8(bytes) {
            Ok(source) => (source, false),
            Err(error) => (
                error.into_bytes().into_iter().map(char::from).collect(),
                true,
            ),
        };
        Self::start_with_prepared_source(
            reachability_store,
            job_name,
            source_path,
            revision,
            source,
            byte_projection,
            checkpoint_budget,
        )
    }

    fn start_with_prepared_source(
        reachability_store: ReachabilityStore,
        job_name: impl Into<String>,
        source_path: impl Into<String>,
        revision: RevisionId,
        source: String,
        root_source_is_byte_projection: bool,
        checkpoint_budget: usize,
    ) -> Result<Self, SessionError> {
        let mut output_id = [0; 16];
        getrandom::fill(&mut output_id).map_err(SessionError::OutputIdentity)?;
        Ok(Self {
            job_name: job_name.into(),
            source_path: source_path.into(),
            reachability_store,
            revision,
            output_id: RenderedOutputId::from_bytes(output_id),
            content_hash: ContentHash::from_bytes(source.as_bytes()),
            source,
            history: Vec::new(),
            dependencies: Vec::new(),
            checkpoint_budget,
            registered_inputs: BTreeMap::new(),
            accepted_retention: None,
            required_font_layout_policy: None,
            job_clock: JobClock::default(),
            utf8_input_as_bytes: false,
            dvi_output: true,
            pdf_output_mode: None,
            root_framing_name: None,
            root_source_is_byte_projection,
            command_profile: CommandProfile::TEX82,
            command_compatibility: CommandCompatibility::Profile,
            initex: true,
            prior_generation: None,
            accepted_completion: None,
            retired_generations: 0,
            converged_candidate_generations: 0,
            candidate_lease: CandidateLeaseState::new(),
            job_start_image: None,
        })
    }

    #[must_use]
    pub const fn revision(&self) -> RevisionId {
        self.revision
    }

    #[must_use]
    pub const fn output_id(&self) -> RenderedOutputId {
        self.output_id
    }

    #[must_use]
    pub const fn content_hash(&self) -> ContentHash {
        self.content_hash
    }

    #[must_use]
    pub fn source(&self) -> &str {
        &self.source
    }

    #[must_use]
    pub fn history(&self) -> &[BoundaryRecord] {
        &self.history
    }

    pub fn accepted_input_dependencies(&self) -> impl Iterator<Item = &tex_state::InputDependency> {
        self.dependencies.iter()
    }

    pub fn set_utf8_input_as_bytes(&mut self, enabled: bool) {
        assert!(
            self.history.is_empty(),
            "input mode is fixed after execution"
        );
        self.utf8_input_as_bytes = enabled;
    }

    pub fn set_command_profile(&mut self, profile: CommandProfile, initex: bool) {
        assert!(self.history.is_empty(), "profile is fixed after execution");
        self.command_profile = profile;
        self.initex = initex;
    }

    pub fn set_command_compatibility(&mut self, compatibility: CommandCompatibility) {
        assert!(
            self.history.is_empty(),
            "command compatibility is fixed after execution"
        );
        self.command_compatibility = compatibility;
    }

    /// Installs one validated transport image as the immutable pre-job base.
    /// Runtime materialization is deferred until a candidate actually starts;
    /// the anchor itself consumes neither retained-generation slot.
    pub fn set_format_image(&mut self, image: DetachedFormatImage) -> Result<(), SessionError> {
        assert!(self.history.is_empty(), "format is fixed after execution");
        assert!(
            self.prior_generation.is_none(),
            "one session admits at most one initial format checkpoint"
        );
        assert!(
            !self.candidate_lease.is_claimed(),
            "format admission precedes candidate construction"
        );
        self.job_start_image = Some(image.into_bytes().into());
        self.initex = false;
        Ok(())
    }

    pub fn set_required_font_layout_policy(&mut self, policy: tex_fonts::FontLayoutPolicy) {
        assert!(
            self.history.is_empty(),
            "font policy is fixed after execution"
        );
        self.required_font_layout_policy = Some(policy);
    }

    pub fn set_job_clock(&mut self, clock: JobClock) {
        assert!(
            self.history.is_empty(),
            "job clock is fixed after execution"
        );
        self.job_clock = clock;
    }

    pub fn set_root_source_framing_name(&mut self, name: impl Into<String>) {
        assert!(self.history.is_empty(), "framing is fixed after execution");
        self.root_framing_name = Some(name.into());
    }

    pub fn set_dvi_output(&mut self, enabled: bool) {
        assert!(
            self.history.is_empty(),
            "DVI policy is fixed after execution"
        );
        self.dvi_output = enabled;
    }

    /// Selects pdfTeX's semantic output mode at the §1515 post-format-load
    /// boundary, independently from downstream artifact capabilities.
    pub fn set_pdf_output_mode(&mut self, enabled: bool) {
        assert!(
            self.history.is_empty(),
            "PDF output mode is fixed after execution"
        );
        self.pdf_output_mode = Some(enabled);
    }

    #[must_use]
    pub fn source_file_bytes(&self, source: &str) -> Vec<u8> {
        source_file_bytes(source, self.root_source_is_byte_projection)
    }

    #[must_use]
    pub fn retention_metrics(&self) -> Option<RetentionMetrics> {
        self.accepted_retention
    }

    /// Number of previously accepted coarse generations retired as complete
    /// bundles by this session.
    #[must_use]
    pub const fn retired_generation_count(&self) -> usize {
        self.retired_generations
    }

    /// Number of current generations rejected after authoritative boundary
    /// convergence while the accepted generation remained resident.
    #[must_use]
    pub const fn converged_candidate_generation_count(&self) -> usize {
        self.converged_candidate_generations
    }

    #[must_use]
    pub fn retained_generation_count(&self) -> usize {
        usize::from(self.prior_generation.is_some())
    }

    /// Number of reserved current-candidate generation slots.
    ///
    /// A newly issued candidate reserves its slot before lazily constructing
    /// the generation, so this is an upper bound on current generations.
    #[must_use]
    pub fn current_candidate_generation_count(&self) -> usize {
        usize::from(self.candidate_lease.is_claimed())
    }

    /// Upper bound on live prior-plus-current revision generations.
    #[must_use]
    pub fn occupied_generation_slot_count(&self) -> usize {
        self.retained_generation_count()
            .saturating_add(self.current_candidate_generation_count())
    }

    pub fn retained_revision_ids(&self) -> impl Iterator<Item = RevisionId> + '_ {
        self.prior_generation
            .iter()
            .map(|generation| generation.revision)
    }

    #[must_use]
    pub fn current_retained_checkpoint_count(&self) -> usize {
        self.prior_generation
            .as_ref()
            .map_or(0, |generation| generation.checkpoint_count)
    }

    pub fn register_input_file(
        &mut self,
        path: &Path,
        bytes: impl Into<tex_state::SharedBytes>,
    ) -> Result<(), SessionError> {
        self.registered_inputs.insert(path.to_owned(), bytes.into());
        Ok(())
    }

    /// Registers a group of admitted inputs as one operation.
    /// Keep preparation fallible before publishing this map when validation is
    /// added to input registration.
    pub fn register_input_files(
        &mut self,
        files: impl IntoIterator<Item = (PathBuf, tex_state::SharedBytes)>,
    ) -> Result<(), SessionError> {
        let files = files.into_iter().collect::<Vec<_>>();
        // Any future fallible checks belong here, before the first insertion.
        self.registered_inputs.extend(files);
        Ok(())
    }

    pub fn cold(&mut self) -> Result<AcceptedOutput, SessionError> {
        self.cold_with_resolvers(&mut DirectResourceHost)
    }

    pub fn cold_with_resolvers(
        &mut self,
        host: &mut dyn ResourceHost,
    ) -> Result<AcceptedOutput, SessionError> {
        let mut candidate = self.start_cold_candidate()?;
        drive_synchronous_candidate(&mut candidate, host)?;
        self.accept_cold_candidate(candidate)
    }

    pub fn start_cold_candidate(&mut self) -> Result<RevisionCandidate, SessionError> {
        self.candidate(CandidatePlan {
            base_revision: self.revision,
            base_content_hash: self.content_hash,
            revision: self.revision,
            source: self.source.clone(),
            execution_path: RevisionExecutionPath::Cold,
            restart_limit: None,
            edit_map: None,
            restart_boundary: None,
            restart_fork_latency: Duration::ZERO,
        })
    }

    pub fn accept_cold_candidate(
        &mut self,
        candidate: RevisionCandidate,
    ) -> Result<AcceptedOutput, SessionError> {
        let transaction = self.prepare_revision_candidate(candidate)?;
        self.accept_revision(transaction)
    }

    pub fn start_advance_candidate(
        &mut self,
        next_revision: RevisionId,
        edit: Edit,
    ) -> Result<RevisionCandidate, SessionError> {
        self.start_advance_candidate_with_path(next_revision, edit, RevisionExecutionPath::SlowEdit)
    }

    pub fn start_advance_candidate_from_job_start(
        &mut self,
        next_revision: RevisionId,
        edit: Edit,
    ) -> Result<RevisionCandidate, SessionError> {
        self.start_advance_candidate_with_path(
            next_revision,
            edit,
            RevisionExecutionPath::ForcedJobStartFallback,
        )
    }

    fn start_advance_candidate_with_path(
        &mut self,
        next_revision: RevisionId,
        edit: Edit,
        execution_path: RevisionExecutionPath,
    ) -> Result<RevisionCandidate, SessionError> {
        self.validate_edit(next_revision, &edit)?;
        let mut next = self.source.clone();
        next.replace_range(edit.range.clone(), &edit.replacement);
        self.candidate(CandidatePlan {
            base_revision: self.revision,
            base_content_hash: self.content_hash,
            revision: next_revision,
            source: next,
            execution_path,
            restart_limit: (execution_path == RevisionExecutionPath::SlowEdit)
                .then_some(edit.range.start),
            edit_map: Some(RevisionEditMap {
                old_start: edit.range.start,
                old_end: edit.range.end,
                new_end: edit.range.start.saturating_add(edit.replacement.len()),
            }),
            restart_boundary: None,
            restart_fork_latency: Duration::ZERO,
        })
    }

    fn candidate(&mut self, mut plan: CandidatePlan) -> Result<RevisionCandidate, SessionError> {
        let candidate_lease = self.candidate_lease.claim()?;
        let fork_started = Timer::start();
        let mut materialized_job_start = false;
        let rooted = if let (Some(prior), Some(limit)) =
            (self.prior_generation.as_mut(), plan.restart_limit)
        {
            prior
                .generation
                .fork_latest_boundary_at_or_before(limit)
                .map_err(SessionError::RetainedEngineFork)?
        } else {
            None
        };
        let (generation, inherited_boundary) = if let Some(tex_exec::RetainedBoundaryFork {
            generation,
            budget_counters: _,
            selected,
            selected_key,
            retention,
        }) = rooted
        {
            let selected_boundary = BoundaryKey {
                position: selected.position(),
                boundary: selected.boundary(),
                ordinal: selected.ordinal(),
            };
            let publish_record = !self
                .history
                .iter()
                .any(|record| record.key == selected_boundary);
            let inherited_boundary = Some(InheritedBoundary {
                key: selected_key,
                evidence: selected,
                retention,
                publish_record,
            });
            plan.restart_boundary = Some(selected_boundary);
            (Some(generation), inherited_boundary)
        } else if self.prior_generation.is_some() {
            let image = self
                .job_start_image
                .as_deref()
                .ok_or(SessionError::MissingJobStartAnchor)?;
            let image = materialize_job_start_image(image)?;
            let generation =
                tex_exec::RetainedEngineGeneration::from_format_owned_with_page_node_identity_demand(
                    self.reachability_store.clone(),
                    World::memory_with_clock(self.job_clock),
                    image,
                    true,
                )
                .map_err(SessionError::Format)?;
            plan.restart_boundary = self
                .history
                .iter()
                .find(|record| record.key.boundary == EngineBoundary::JobStart)
                .map(|record| record.key);
            materialized_job_start = true;
            (Some(generation), None)
        } else {
            (None, None)
        };
        let comparison_history: Arc<[BoundaryRecord]> = Arc::from(self.history.clone());
        let comparison_start = inherited_boundary.as_ref().and_then(|_| {
            plan.restart_boundary.and_then(|selected| {
                comparison_history
                    .iter()
                    .position(|record| record.key == selected)
                    .map(|index| index.saturating_add(1))
            })
        });
        plan.restart_fork_latency = fork_started.elapsed();
        Ok(RevisionCandidate {
            session_output_id: self.output_id,
            reachability_store: self.reachability_store.clone(),
            job_name: self.job_name.clone(),
            source_path: self.source_path.clone(),
            plan,
            registered_inputs: self.registered_inputs.clone(),
            profile: self.effective_command_profile(),
            compatibility: self.command_compatibility,
            required_font_layout_policy: self.required_font_layout_policy,
            initex: self.initex,
            dvi_output: self.dvi_output,
            pdf_output_mode: self.pdf_output_mode,
            root_framing_name: self.root_framing_name.clone(),
            root_source_is_byte_projection: self.root_source_is_byte_projection,
            job_clock: self.job_clock,
            completed: None,
            cumulative_fuel_limit: MainControl::DEFAULT_FUEL_LIMIT,
            execution_budgets: tex_exec::ExecutionBudgets::default(),
            checkpoint_budget: self.checkpoint_budget,
            provenance_demand: tex_state::ProvenanceDemand::default(),
            provenance_budgets: tex_state::ProvenanceBudgets::default(),
            suspension_serial: 0,
            advance_calls: 0,
            cumulative_fuel: 0,
            resource_restarts: 0,
            replayed_delivered_tokens: 0,
            replayed_dispatches: 0,
            discarded_fuel: 0,
            resource_replay_region: None,
            generation,
            inherited_boundary,
            runtime: None,
            candidate_lease: Some(candidate_lease),
            job_start_image: self.job_start_image.clone(),
            materialized_job_start,
            comparison_history,
            comparison_start,
            accepted_dependencies: Arc::from(self.dependencies.clone()),
        })
    }

    fn effective_command_profile(&self) -> CommandProfile {
        if self.utf8_input_as_bytes || self.root_source_is_byte_projection {
            self.command_profile
        } else {
            CommandProfile::unicode_extended(self.command_profile.dialect())
        }
    }

    pub fn prepare_revision_candidate(
        &mut self,
        mut candidate: RevisionCandidate,
    ) -> Result<RevisionTransaction, SessionError> {
        let mut completion = candidate
            .completed
            .take()
            .ok_or(SessionError::CandidateNotComplete)?;
        let old_history_start = candidate.comparison_start.unwrap_or(self.history.len());
        let new_history_start = candidate
            .plan
            .restart_boundary
            .filter(|selected| {
                completion
                    .history
                    .first()
                    .is_some_and(|record| record.key == *selected)
            })
            .map_or(0, |_| 1);
        let mut reuse = compare_histories(HistoryComparison {
            execution_path: candidate.plan.execution_path,
            old: &self.history[old_history_start..],
            new: &completion.history[new_history_start..],
            edit: candidate.plan.edit_map,
            source_len: candidate.plan.source.len(),
            delivered_commands: completion.delivered_commands,
            restart_fork_latency: candidate.plan.restart_fork_latency,
            pages_retyped: completion.completion.pages().len(),
        });
        if reuse.same_history_attempts == 0
            && candidate.plan.execution_path != RevisionExecutionPath::Cold
            && candidate.plan.base_content_hash
                == ContentHash::from_bytes(candidate.plan.source.as_bytes())
            && let Some(selected) = candidate.plan.restart_boundary
            && self
                .history
                .iter()
                .any(|record| record.key == selected && record.reachable_state_identity.is_some())
        {
            // The exact selected root was identity-validated before the fork.
            // With unchanged authored content it is itself the earliest
            // convergence point even when execution publishes no later
            // eligible boundary (for example a shipout-only job).
            reuse.same_history_attempts = 1;
            reuse.trace_nodes_walked = 1;
            reuse.convergence_boundary = Some(selected);
            reuse.same_history_stop = SameHistoryStop::Matched;
        }
        let mut convergence_source_boundary = None;
        if let Some(convergence) = reuse.convergence_boundary
            && let Some(new_index) = completion
                .history
                .iter()
                .position(|record| record.key == convergence)
            && let Some(old_index) = self.history.iter().position(|record| {
                let mapped = candidate
                    .plan
                    .edit_map
                    .and_then(|edit| edit.map_position(record.key.position))
                    .or_else(|| {
                        candidate
                            .plan
                            .edit_map
                            .is_none()
                            .then_some(record.key.position)
                    });
                mapped == Some(convergence.position)
                    && record.key.boundary == convergence.boundary
                    && record.key.ordinal == convergence.ordinal
                    && (candidate.plan.restart_boundary == Some(convergence)
                        || record.reachable_state_identity
                            == completion.history[new_index].reachable_state_identity)
            })
        {
            let new_record = &completion.history[new_index];
            let old_record = &self.history[old_index];
            convergence_source_boundary = Some(old_record.key);
            reuse.suffixes_adopted = self.history.len().saturating_sub(old_index);
            reuse.pages_retained_prefix = new_record.artifact_prefix;
            reuse.pages_reused = self.accepted_completion.as_ref().map_or(0, |accepted| {
                accepted
                    .pages()
                    .len()
                    .saturating_sub(old_record.artifact_prefix)
            });
            reuse.pages_retyped = new_record.artifact_prefix;
            if let Some(accepted) = self.accepted_completion.as_deref() {
                completion.completion.splice_retained_suffix(
                    accepted,
                    new_record.effect_prefix,
                    old_record.effect_prefix,
                    new_record.artifact_prefix,
                    old_record.artifact_prefix,
                )?;
            }
        }
        reuse.restart_boundary = candidate.plan.restart_boundary;
        let generation = candidate
            .generation
            .take()
            .ok_or(SessionError::CandidateNotComplete)?;
        let candidate_lease = candidate
            .candidate_lease
            .take()
            .expect("a live candidate owns its session lease");
        Ok(RevisionTransaction {
            session_output_id: candidate.session_output_id,
            base_revision: candidate.plan.base_revision,
            base_content_hash: candidate.plan.base_content_hash,
            revision: candidate.plan.revision,
            content_hash: ContentHash::from_bytes(candidate.plan.source.as_bytes()),
            restart_boundary: candidate.plan.restart_boundary,
            edit_map: candidate.plan.edit_map,
            convergence_source_boundary,
            source: candidate.plan.source,
            completion: completion.completion,
            history: completion.history,
            dependencies: completion.dependencies,
            reuse,
            format_dump: completion.format_dump,
            generation,
            checkpoint_retained_bytes: completion.checkpoint_retained_bytes,
            checkpoint_shared_owner_bytes: completion.checkpoint_shared_owner_bytes,
            checkpoint_metadata_bytes: completion.checkpoint_metadata_bytes,
            detached_boundary_bytes: completion.detached_boundary_bytes,
            checkpoint_protected_overage_bytes: completion.checkpoint_protected_overage_bytes,
            job_start_image: completion.job_start_image,
            _candidate_lease: candidate_lease,
        })
    }

    pub fn accept_revision(
        &mut self,
        transaction: RevisionTransaction,
    ) -> Result<AcceptedOutput, SessionError> {
        if transaction.session_output_id != self.output_id {
            return Err(SessionError::CandidateKindMismatch);
        }
        if transaction.base_revision != self.revision {
            return Err(SessionError::StaleRevision {
                expected: self.revision,
                actual: transaction.base_revision,
            });
        }
        if transaction.base_content_hash != self.content_hash {
            return Err(SessionError::ContentHashMismatch);
        }
        let prior_retention = self.accepted_retention;
        let prior_checkpoint_count = self
            .prior_generation
            .as_ref()
            .map_or(0, |generation| generation.checkpoint_count);
        let mut generation = transaction.generation;
        generation
            .park_control()
            .map_err(SessionError::RetainedEngine)?;
        generation
            .preflight_boundary_lane()
            .map_err(SessionError::RetainedEngine)?;
        let checkpoint_count = generation
            .boundary_lane_checkpoint_count()
            .map_err(SessionError::RetainedEngine)?;
        let converged =
            transaction.reuse.convergence_boundary.is_some() && self.prior_generation.is_some();
        let incoming = if converged {
            let edit_map = transaction
                .edit_map
                .expect("an editor convergence owns its revision map");
            let restart = transaction
                .restart_boundary
                .expect("an editor convergence owns its restart boundary");
            let old_convergence = transaction
                .convergence_source_boundary
                .expect("convergence names the accepted suffix boundary");
            let new_convergence = transaction
                .reuse
                .convergence_boundary
                .and_then(|key| transaction.history.iter().find(|record| record.key == key))
                .expect("convergence names the current boundary record");
            drop(generation);
            let previous = self
                .prior_generation
                .as_mut()
                .expect("convergence retains the accepted generation");
            let accepted_root =
                source_file_bytes(&self.source, self.root_source_is_byte_projection);
            let current_root = Arc::from(source_file_bytes(
                &transaction.source,
                self.root_source_is_byte_projection,
            ));
            previous.checkpoint_count = previous
                .generation
                .rehome_editor_revision(tex_exec::RetainedEditorRevisionRehome {
                    accepted: &accepted_root,
                    bytes: current_root,
                    plan: tex_exec::RetainedEditorRevisionRehomePlan {
                        revision: transaction.revision.raw(),
                        old_start: edit_map.old_start,
                        old_end: edit_map.old_end,
                        new_end: edit_map.new_end,
                        restart: (restart.position, restart.boundary, restart.ordinal),
                        convergence: (
                            old_convergence.position,
                            old_convergence.boundary,
                            old_convergence.ordinal,
                        ),
                        new_effect_prefix: new_convergence.effect_prefix,
                        new_artifact_prefix: new_convergence.artifact_prefix,
                    },
                })
                .map_err(SessionError::RetainedEngine)?;
            previous.revision = transaction.revision;
            self.converged_candidate_generations =
                self.converged_candidate_generations.saturating_add(1);
            None
        } else {
            if let Some(previous) = self.prior_generation.take() {
                previous
                    .generation
                    .retire()
                    .map_err(SessionError::Universe)?;
                self.retired_generations = self.retired_generations.saturating_add(1);
            }
            Some(RetainedRevisionGeneration {
                revision: transaction.revision,
                generation,
                checkpoint_count,
            })
        };
        self.revision = transaction.revision;
        self.source = transaction.source;
        self.content_hash = transaction.content_hash;
        if converged {
            let edit_map = transaction
                .edit_map
                .expect("an editor convergence owns its revision map");
            let restart = transaction
                .restart_boundary
                .expect("an editor convergence owns its restart boundary");
            let old_convergence = transaction
                .convergence_source_boundary
                .expect("convergence names the accepted suffix boundary");
            let new_convergence = transaction
                .reuse
                .convergence_boundary
                .and_then(|key| transaction.history.iter().find(|record| record.key == key))
                .expect("convergence names the current boundary record");
            let restart_index = self
                .history
                .iter()
                .position(|record| record.key == restart)
                .expect("restart boundary belongs to accepted history");
            let convergence_index = self
                .history
                .iter()
                .position(|record| record.key == old_convergence)
                .expect("convergence boundary belongs to accepted history");
            let old_effect_prefix = self.history[convergence_index].effect_prefix;
            let old_artifact_prefix = self.history[convergence_index].artifact_prefix;
            let mut rehomed = self.history[..=restart_index].to_vec();
            let suffix_start = convergence_index.max(restart_index.saturating_add(1));
            rehomed.extend(
                self.history[suffix_start..]
                    .iter()
                    .cloned()
                    .map(|mut record| {
                        record.key.position = edit_map
                            .map_position(record.key.position)
                            .expect("adopted suffix anchors map outside the edit");
                        record.effect_prefix = new_convergence
                            .effect_prefix
                            .saturating_add(record.effect_prefix.saturating_sub(old_effect_prefix));
                        record.artifact_prefix = new_convergence.artifact_prefix.saturating_add(
                            record.artifact_prefix.saturating_sub(old_artifact_prefix),
                        );
                        record.revision = transaction.revision;
                        record
                    }),
            );
            for record in &mut rehomed[..=restart_index] {
                record.revision = transaction.revision;
            }
            self.history = rehomed;
        } else if let Some(selected) = transaction.restart_boundary
            && selected.boundary != EngineBoundary::JobStart
        {
            let prefix = self
                .history
                .iter()
                .position(|record| record.key == selected)
                .map_or(0, |index| index.saturating_add(1));
            self.history.truncate(prefix);
            self.history.extend(transaction.history);
        } else {
            let mut history = transaction.history;
            if let Some(selected) = transaction
                .restart_boundary
                .filter(|key| key.boundary == EngineBoundary::JobStart)
                && let Some(anchor_revision) = self
                    .history
                    .iter()
                    .find(|record| record.key == selected)
                    .map(|record| record.revision)
                && let Some(anchor) = history.iter_mut().find(|record| record.key == selected)
            {
                // The independently materialized boundary publishes fresh
                // identity/effect coordinates, but it still describes the
                // session's original frozen anchor.
                anchor.revision = anchor_revision;
            }
            self.history = history;
        }
        if let Some(incoming) = incoming {
            self.prior_generation = Some(incoming);
        }
        self.job_start_image = Some(transaction.job_start_image);
        self.dependencies = transaction.dependencies;
        let output_bytes = detached_output_bytes(&transaction.completion);
        let retained_checkpoint = converged.then_some(prior_retention).flatten();
        let converged_checkpoint_count = self
            .prior_generation
            .as_ref()
            .map_or(0, |generation| generation.checkpoint_count);
        let converged_checkpoint_metadata = retained_checkpoint.map_or(0, |retention| {
            retention
                .checkpoint_metadata_bytes
                .checked_div(prior_checkpoint_count)
                .unwrap_or(0)
                .saturating_mul(converged_checkpoint_count)
        });
        let converged_detached_boundary_bytes = self
            .history
            .len()
            .saturating_mul(size_of::<BoundaryRecord>());
        let converged_checkpoint_root_bytes = retained_checkpoint.map_or(0, |retention| {
            retention
                .checkpoint_shared_owner_bytes
                .saturating_add(converged_checkpoint_metadata)
                .saturating_add(converged_detached_boundary_bytes)
        });
        let retention = RetentionMetrics {
            checkpoint_root_bytes: retained_checkpoint
                .map_or(transaction.checkpoint_retained_bytes, |_| {
                    converged_checkpoint_root_bytes
                }),
            checkpoint_shared_owner_bytes: retained_checkpoint
                .map_or(transaction.checkpoint_shared_owner_bytes, |retention| {
                    retention.checkpoint_shared_owner_bytes
                }),
            checkpoint_metadata_bytes: retained_checkpoint
                .map_or(transaction.checkpoint_metadata_bytes, |_| {
                    converged_checkpoint_metadata
                }),
            detached_boundary_bytes: retained_checkpoint
                .map_or(transaction.detached_boundary_bytes, |_| {
                    converged_detached_boundary_bytes
                }),
            diagnostic_bytes: self.source.len(),
            output_bytes,
            protected_overage_bytes: retained_checkpoint
                .map_or(transaction.checkpoint_protected_overage_bytes, |_| {
                    converged_checkpoint_root_bytes.saturating_sub(self.checkpoint_budget)
                }),
            job_start_anchor_bytes: self.job_start_image.as_ref().map_or(0, |image| image.len()),
        };
        self.accepted_retention = Some(retention);
        let reuse = transaction.reuse;
        let completion = Arc::new(transaction.completion);
        self.accepted_completion = Some(Arc::clone(&completion));
        Ok(AcceptedOutput {
            output_id: self.output_id,
            revision: self.revision,
            content_hash: self.content_hash,
            completion,
            format_dump: transaction.format_dump,
            reuse,
            retention,
        })
    }

    pub fn advance(
        &mut self,
        next_revision: RevisionId,
        edit: Edit,
    ) -> Result<AcceptedOutput, SessionError> {
        self.advance_with_resolvers(next_revision, edit, &mut DirectResourceHost)
    }

    pub fn advance_with_resolvers(
        &mut self,
        next_revision: RevisionId,
        edit: Edit,
        host: &mut dyn ResourceHost,
    ) -> Result<AcceptedOutput, SessionError> {
        let transaction = self.prepare_revision_with_resolvers(next_revision, edit, host)?;
        self.accept_revision(transaction)
    }

    pub fn prepare_revision_with_resolvers(
        &mut self,
        next_revision: RevisionId,
        edit: Edit,
        host: &mut dyn ResourceHost,
    ) -> Result<RevisionTransaction, SessionError> {
        let mut candidate = self.start_advance_candidate(next_revision, edit)?;
        drive_synchronous_candidate(&mut candidate, host)?;
        self.prepare_revision_candidate(candidate)
    }

    pub fn validate_edit(
        &self,
        next_revision: RevisionId,
        edit: &Edit,
    ) -> Result<(), SessionError> {
        if edit.base_revision != self.revision {
            return Err(SessionError::StaleRevision {
                expected: self.revision,
                actual: edit.base_revision,
            });
        }
        if edit.expected_hash != self.content_hash {
            return Err(SessionError::ContentHashMismatch);
        }
        if next_revision <= self.revision {
            return Err(SessionError::NonMonotonicRevision);
        }
        if edit.range.start > edit.range.end
            || edit.range.end > self.source.len()
            || !self.source.is_char_boundary(edit.range.start)
            || !self.source.is_char_boundary(edit.range.end)
        {
            return Err(SessionError::InvalidEditRange);
        }
        Ok(())
    }

    pub fn rendered_source_location(
        &self,
        output: &AcceptedOutput,
        page: u32,
        event: u32,
        unit: Option<u32>,
        output_id: RenderedOutputId,
        revision: RevisionId,
    ) -> Result<Option<RenderedSourceResult>, SessionError> {
        if output_id != self.output_id {
            return Ok(Some(RenderedSourceResult::OutputMismatch {
                accepted: self.output_id,
            }));
        }
        if revision != self.revision {
            return Ok(Some(RenderedSourceResult::StaleRevision {
                accepted: self.revision,
            }));
        }
        if output.output_id != self.output_id || output.revision != self.revision {
            return Ok(Some(RenderedSourceResult::StaleRevision {
                accepted: self.revision,
            }));
        }
        let Some(origin) = self.rendered_artifact_origin(output, page, event, unit)? else {
            return Ok(None);
        };
        let ArtifactOrigin::Detached(recipe) = origin else {
            return Ok(None);
        };
        let start = usize::try_from(recipe.start).ok();
        let end = usize::try_from(recipe.end).ok();
        let Some((start, end)) = start.zip(end) else {
            return Ok(None);
        };
        if recipe.logical_path != self.source_path || start > end || end > self.source.len() {
            return Ok(None);
        }
        let (line, column) = line_column(&self.source, start);
        Ok(Some(RenderedSourceResult::Current(
            ResolvedSourceLocation {
                path: recipe.logical_path,
                start: start as u64,
                end: end as u64,
                line,
                column,
                excerpt: self.source[start..end].to_owned(),
            },
        )))
    }

    fn rendered_artifact_origin(
        &self,
        output: &AcceptedOutput,
        page: u32,
        event: u32,
        unit: Option<u32>,
    ) -> Result<Option<ArtifactOrigin>, SessionError> {
        let Some(page_index) = page.checked_sub(1).map(|page| page as usize) else {
            return Ok(None);
        };
        let Some(artifact) = output
            .completion
            .pages()
            .get(page_index)
            .map(DetachedPreparedPage::artifact)
        else {
            return Ok(None);
        };
        lookup_page_render_origin(artifact, page, event, unit)
    }
}

fn source_file_bytes(source: &str, byte_projection: bool) -> Vec<u8> {
    if !byte_projection {
        return source.as_bytes().to_vec();
    }
    let mut bytes = Vec::with_capacity(source.len());
    for ch in source.chars() {
        if let Ok(byte) = u8::try_from(u32::from(ch)) {
            bytes.push(byte);
        } else {
            let mut encoded = [0; 4];
            bytes.extend_from_slice(ch.encode_utf8(&mut encoded).as_bytes());
        }
    }
    bytes
}

fn drive_synchronous_candidate(
    candidate: &mut RevisionCandidate,
    host: &mut dyn ResourceHost,
) -> Result<(), SessionError> {
    let result = candidate.drive_with_resource_resolvers(host, &Cancellation::new())?;
    match result {
        RevisionCandidateResult::Complete => Ok(()),
        RevisionCandidateResult::AwaitingResources(need) => Err(SessionError::ResourceNoProgress {
            need: Box::new(need),
        }),
    }
}

fn map_step_failure(error: CanonicalStepFailure) -> SessionError {
    match error {
        CanonicalStepFailure::Execution(error) => match error {
            tex_exec::ExecError::ResourceFailure { need, failure } => {
                SessionError::ResourceFailure {
                    need,
                    failure: *failure,
                }
            }
            tex_exec::ExecError::Captured {
                error,
                site,
                frozen,
            } => match *error {
                tex_exec::ExecError::ResourceFailure { need, failure } => {
                    SessionError::ResourceFailure {
                        need,
                        failure: *failure,
                    }
                }
                error => SessionError::Execute(tex_exec::ExecError::Captured {
                    error: Box::new(error),
                    site,
                    frozen,
                }),
            },
            error => SessionError::Execute(error),
        },
        CanonicalStepFailure::Checkpoint(error) => SessionError::CommandSummary(error),
    }
}

fn dvi_bytes(completion: &DetachedEngineCompletion) -> Result<Vec<u8>, DviError> {
    let mut writer = DviStreamWriter::new(Vec::new());
    for page in completion.pages() {
        if let Some(plan) = page.dvi() {
            writer.write_page_plan(plan)?;
        }
    }
    writer.finish()
}

fn lookup_page_render_origin(
    artifact: &CommittedArtifact,
    page: u32,
    event: u32,
    unit: Option<u32>,
) -> Result<Option<ArtifactOrigin>, SessionError> {
    let page_artifact = tex_out::PageArtifact::from_bytes(artifact.bytes()).map_err(|error| {
        SessionError::RenderSource(format!("page {page} artifact decode failed: {error}"))
    })?;
    let positioned = tex_out::positioned::lower_page(&page_artifact, page)
        .map_err(|error| SessionError::RenderSource(error.to_string()))?;
    let Some(tex_out::positioned::PositionedEvent::TextRun(run)) =
        usize::try_from(event).ok().and_then(|i| positioned.events.get(i))
    else {
        return Ok(None);
    };
    let resolve = |source: Option<tex_out::positioned::PositionedSourceRef>| {
        source
            .map(|source| {
                artifact.render_origin(source.node_ordinal as usize, source.source_index as usize)
            })
            .unwrap_or(ArtifactOrigin::Unknown)
    };
    let origin = match unit {
        Some(unit) => {
            let Some(&source) = usize::try_from(unit).ok().and_then(|i| run.sources.get(i)) else {
                return Ok(None);
            };
            resolve(source)
        }
        None => run
            .sources
            .iter()
            .copied()
            .map(resolve)
            .find(|origin| *origin != ArtifactOrigin::Unknown)
            .unwrap_or(ArtifactOrigin::Unknown),
    };
    Ok((origin != ArtifactOrigin::Unknown).then_some(origin))
}

fn line_column(source: &str, offset: usize) -> (u32, u32) {
    let prefix = &source.as_bytes()[..offset.min(source.len())];
    let line_start = prefix
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |position| position + 1);
    let line = u32::try_from(prefix.iter().filter(|byte| **byte == b'\n').count())
        .unwrap_or(u32::MAX)
        .saturating_add(1);
    let column = u32::try_from(prefix.len().saturating_sub(line_start))
        .unwrap_or(u32::MAX)
        .saturating_add(1);
    (line, column)
}

fn detached_output_bytes(completion: &DetachedEngineCompletion) -> usize {
    completion
        .effects()
        .iter()
        .map(EffectRecord::retained_bytes)
        .sum::<usize>()
        .saturating_add(
            completion
                .pages()
                .iter()
                .map(|page| {
                    let artifact = page.artifact();
                    artifact
                        .bytes()
                        .len()
                        .saturating_add(artifact.render_provenance_bytes())
                })
                .sum::<usize>(),
        )
}

fn resolve_frozen(frozen: &tex_exec::FrozenDiagnosticOrigin) -> Option<ResolvedSourceLocation> {
    match frozen {
        tex_exec::FrozenDiagnosticOrigin::Resolved(location) => Some(location.clone()),
        tex_exec::FrozenDiagnosticOrigin::Generated { fallback, .. } => Some(fallback.clone()),
    }
}

struct DirectResourceHost;

impl ResourceHost for DirectResourceHost {
    fn fulfill(&mut self, world: &mut ResourceWorld<'_>, need: &ResourceNeed) -> ResourceOutcome {
        match need {
            ResourceNeed::Input { name, .. } => match world.read_file(Path::new(name)) {
                Ok(content) => {
                    let role = if Path::new(name)
                        .extension()
                        .and_then(std::ffi::OsStr::to_str)
                        .is_some_and(|extension| matches!(extension, "sty" | "cls"))
                    {
                        tex_command::SourceRole::ProjectPackageClass
                    } else {
                        tex_command::SourceRole::UserDocumentInclude
                    };
                    ResourceOutcome::Fulfilled(ResourceFulfillment::world_input_with_role(
                        name, content, role,
                    ))
                }
                Err(error) => direct_resource_error_outcome(error),
            },
            ResourceNeed::InputProbe { request } => {
                match world.read_file(Path::new(&request.name)) {
                    Ok(content) => ResourceOutcome::Fulfilled(
                        ResourceFulfillment::world_input_probe(request.clone(), content),
                    ),
                    Err(error) => direct_resource_error_outcome(error),
                }
            }
            ResourceNeed::Font { request } => {
                match world.read_file(canonical_font_resource_path(&request.name)) {
                    Ok(metrics) => ResourceOutcome::Fulfilled(ResourceFulfillment::Font {
                        request: request.clone(),
                        resource: Box::new(tex_command::FontResource::Tfm {
                            metrics,
                            opentype: None,
                        }),
                    }),
                    Err(error) => direct_resource_error_outcome(error),
                }
            }
            ResourceNeed::PdfImage { .. } => ResourceOutcome::Unavailable,
        }
    }
}

fn direct_resource_error_outcome(error: tex_state::WorldError) -> ResourceOutcome {
    if error.io_error_kind() == Some(std::io::ErrorKind::NotFound) {
        ResourceOutcome::Unavailable
    } else {
        ResourceOutcome::Failed(ResourceFailure::from(error))
    }
}

struct Timer {
    #[cfg(not(target_arch = "wasm32"))]
    started: Instant,
}

impl Timer {
    #[allow(clippy::disallowed_methods)]
    fn start() -> Self {
        Self {
            #[cfg(not(target_arch = "wasm32"))]
            started: Instant::now(),
        }
    }

    fn elapsed(&self) -> Duration {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.started.elapsed()
        }
        #[cfg(target_arch = "wasm32")]
        {
            Duration::ZERO
        }
    }
}

/// Errors at the generation-free editor/session boundary.
#[derive(Debug)]
pub enum SessionError {
    EngineCompletion(tex_exec::EngineCompletionError),
    OutputIdentity(getrandom::Error),
    StaleRevision {
        expected: RevisionId,
        actual: RevisionId,
    },
    ContentHashMismatch,
    NonMonotonicRevision,
    InvalidEditRange,
    CandidateKindMismatch,
    CandidateAlreadyLive,
    CandidateNotComplete,
    MissingJobStartAnchor,
    ResourceReplayAnchorMissing,
    ResourceNoProgress {
        need: Box<ResourceNeed>,
    },
    ResourceFailure {
        need: Box<ResourceNeed>,
        failure: ResourceFailure,
    },
    SourceRegistration(SourceRegistrationError),
    CommandSummary(tex_command::CommandSummaryError),
    Execute(tex_exec::ExecError),
    Format(tex_state::FormatError),
    FormatDump(tex_exec::FormatDumpError),
    FormatFontPolicy {
        name: String,
    },
    World(WorldError),
    Epoch(tex_state::SessionEpochError),
    RetainedEngine(tex_exec::RetainedEngineAccessError),
    RetainedEngineFork(tex_exec::RetainedEngineForkError),
    Universe(tex_state::UniverseError),
    RenderSource(String),
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EngineCompletion(error) => {
                write!(f, "incremental terminal completion failed: {error}")
            }
            Self::OutputIdentity(error) => write!(f, "could not create output identity: {error}"),
            Self::StaleRevision { expected, actual } => write!(
                f,
                "edit targets stale revision {} (accepted revision is {})",
                actual.raw(),
                expected.raw()
            ),
            Self::ContentHashMismatch => f.write_str("edit base content hash does not match"),
            Self::NonMonotonicRevision => f.write_str("new revision id must increase"),
            Self::InvalidEditRange => f.write_str("edit range is outside UTF-8 boundaries"),
            Self::CandidateKindMismatch => f.write_str("candidate belongs to another session"),
            Self::CandidateAlreadyLive => {
                f.write_str("session already has a live revision candidate")
            }
            Self::CandidateNotComplete => f.write_str("revision candidate is not complete"),
            Self::MissingJobStartAnchor => {
                f.write_str("accepted session has no frozen JobStart anchor")
            }
            Self::ResourceReplayAnchorMissing => {
                f.write_str("resource miss has no retained full checkpoint replay anchor")
            }
            Self::ResourceNoProgress { need, .. } => {
                write!(f, "resource replay made no progress for {need:?}")
            }
            Self::ResourceFailure { need, failure } => {
                write!(f, "resource {need:?} failed: {failure}")
            }
            Self::SourceRegistration(error) => write!(f, "source registration failed: {error}"),
            Self::CommandSummary(error) => write!(f, "checkpoint failed: {error}"),
            Self::Execute(error) => write!(f, "incremental execution failed: {error}"),
            Self::Format(error) => write!(f, "incremental format materialization failed: {error}"),
            Self::FormatDump(error) => write!(f, "incremental format capture failed: {error}"),
            Self::FormatFontPolicy { name } => write!(
                f,
                "format preloads classic TFM font {name}; OpenTypePreferred requires fonts to be selected through typed resources before layout"
            ),
            Self::World(error) => write!(f, "incremental world failed: {error}"),
            Self::Epoch(error) => write!(f, "incremental session epoch failed: {error:?}"),
            Self::RetainedEngine(error) => {
                write!(f, "incremental retained generation failed: {error:?}")
            }
            Self::RetainedEngineFork(error) => {
                write!(f, "incremental checkpoint fork failed: {error}")
            }
            Self::Universe(error) => write!(f, "incremental runtime setup failed: {error:?}"),
            Self::RenderSource(error) => write!(f, "rendered source query failed: {error}"),
        }
    }
}

impl std::error::Error for SessionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::ResourceFailure { failure, .. } => Some(failure),
            _ => None,
        }
    }
}

impl SessionError {
    #[must_use]
    pub fn frozen_diagnostic_origin(&self) -> Option<&tex_exec::FrozenDiagnosticOrigin> {
        match self {
            Self::Execute(error) => error.frozen_diagnostic_origin(),
            _ => None,
        }
    }

    #[must_use]
    pub fn frozen_diagnostic_context(&self) -> Option<&tex_exec::FrozenDiagnosticContext> {
        match self {
            Self::Execute(error) => error.frozen_diagnostic_context(),
            _ => None,
        }
    }

    #[must_use]
    pub fn first_recoverable_diagnostic(&self) -> Option<&tex_exec::FirstRecoverableDiagnostic> {
        match self {
            Self::Execute(error) => error.first_recoverable_diagnostic(),
            _ => None,
        }
    }
}

impl From<tex_exec::ExecError> for SessionError {
    fn from(value: tex_exec::ExecError) -> Self {
        Self::Execute(value)
    }
}

impl From<tex_exec::EngineCompletionError> for SessionError {
    fn from(value: tex_exec::EngineCompletionError) -> Self {
        Self::EngineCompletion(value)
    }
}

impl From<tex_command::CommandSummaryError> for SessionError {
    fn from(value: tex_command::CommandSummaryError) -> Self {
        Self::CommandSummary(value)
    }
}

impl From<SourceRegistrationError> for SessionError {
    fn from(value: SourceRegistrationError) -> Self {
        Self::SourceRegistration(value)
    }
}

impl From<WorldError> for SessionError {
    fn from(value: WorldError) -> Self {
        Self::World(value)
    }
}

#[cfg(test)]
mod retained_generation_tests {
    use super::*;

    #[test]
    fn rejected_transaction_leaves_detached_session_unchanged() {
        let session_store = new_reachability_store();
        let foreign_store = new_reachability_store();
        let mut session =
            Session::start(&session_store, "reject", RevisionId::new(1), "\\end", 1024)
                .expect("session");
        let before = session.content_hash();
        let mut foreign =
            Session::start(&foreign_store, "foreign", RevisionId::new(1), "\\end", 1024)
                .expect("foreign session");
        let mut candidate = foreign.start_cold_candidate().expect("candidate");
        drive_synchronous_candidate(&mut candidate, &mut DirectResourceHost).expect("drive");
        let transaction = session
            .prepare_revision_candidate(candidate)
            .expect("transaction");
        assert!(matches!(
            session.accept_revision(transaction),
            Err(SessionError::CandidateKindMismatch)
        ));
        assert_eq!(session.content_hash(), before);
    }

    #[test]
    fn accepted_history_contains_no_runtime_checkpoint() {
        let store = new_reachability_store();
        let mut session =
            Session::start(&store, "history", RevisionId::new(1), "\\end", 1024).expect("session");
        session.cold().expect("cold run");
        assert!(!session.history().is_empty());
        assert!(
            session
                .history()
                .iter()
                .all(|record| record.revision() == RevisionId::new(1))
        );
    }
}

#[cfg(test)]
mod tests;
