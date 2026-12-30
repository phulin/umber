use std::fmt;
use std::path::PathBuf;

use tex_state::ContentHash;
use umber_vfs::{FileRequest, VirtualPath};

use crate::{
    AcceptedInputObservationLedger, CompileAttemptResult, CompileError, FixedPointLimits,
    LatexProjectAttempt, LatexProjectError, LatexProjectOutput, LatexProjectSession,
    MemoryOutputFile, MemoryRunOutput, NeedResources, ProjectConvergenceFingerprint,
    RenderedOutputId, RenderedSourceResult, ResourceResponse, RetentionMetrics, RevisionId,
    SessionOptions, SourcePatch, VirtualCompileSession,
};

#[derive(Clone, Debug)]
pub struct EditorSessionOptions {
    pub tex: SessionOptions,
    pub stabilization: FixedPointLimits,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EditorSessionStatus {
    Provisional {
        revision: tex_incr::RevisionId,
        stabilization_required: bool,
    },
    Stabilizing {
        revision: tex_incr::RevisionId,
        completed_passes: u32,
        stabilization_required: bool,
    },
    Stable {
        revision: tex_incr::RevisionId,
        passes: u32,
        stabilization_required: bool,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EditorStabilizationAttempt {
    NeedResources(NeedResources),
    Complete(Box<LatexProjectOutput>),
    Error(LatexProjectError),
}

/// Persistent editor coordinator that keeps one-pass display latency separate
/// from explicit fixed-point stabilization.
pub struct EditorCompileSession {
    hot: Box<VirtualCompileSession>,
    limits: FixedPointLimits,
    display: Option<LatexProjectOutput>,
    stable: Option<LatexProjectOutput>,
    stabilizing: Option<LatexProjectSession>,
}

#[cfg(test)]
impl EditorCompileSession {
    fn new(options: EditorSessionOptions) -> Result<Self, CompileError> {
        Self::new_standalone(options)
    }
}

impl EditorCompileSession {
    #[doc(hidden)]
    pub fn new_standalone(options: EditorSessionOptions) -> Result<Self, CompileError> {
        let store = tex_incr::new_reachability_store();
        Ok(Self {
            hot: Box::new(VirtualCompileSession::new_owned(store, options.tex)?),
            limits: options.stabilization,
            display: None,
            stable: None,
            stabilizing: None,
        })
    }
}

impl EditorCompileSession {
    pub fn new_with_store(
        reachability_store: &tex_incr::ReachabilityStore,
        options: EditorSessionOptions,
    ) -> Result<Self, CompileError> {
        Ok(Self {
            hot: Box::new(VirtualCompileSession::new_with_store(
                reachability_store,
                options.tex,
            )?),
            limits: options.stabilization,
            display: None,
            stable: None,
            stabilizing: None,
        })
    }

    pub fn add_user_file(&mut self, path: &str, bytes: Vec<u8>) -> Result<(), CompileError> {
        self.hot.add_user_file(path, bytes)
    }

    pub fn apply_patch(&mut self, patch: SourcePatch) -> Result<(), CompileError> {
        self.stabilizing = None;
        self.hot.apply_patch(patch)
    }

    /// Cancels a suspended hot-path patch without changing accepted output.
    pub fn cancel_pending_patch(&mut self) -> bool {
        self.hot.cancel_pending_patch()
    }

    /// Cancels off-hot-path work without changing display or stable output.
    pub fn cancel_stabilization(&mut self) -> bool {
        self.stabilizing.take().is_some()
    }

    pub fn provide_resources(
        &mut self,
        responses: Vec<ResourceResponse>,
    ) -> Result<(), EditorResourceError> {
        if let Some(stabilizing) = &mut self.stabilizing {
            stabilizing
                .provide_resources(responses)
                .map_err(EditorResourceError::Stabilization)
        } else {
            self.hot
                .provide_resources(responses)
                .map_err(EditorResourceError::Advance)
        }
    }

    #[must_use]
    pub fn resource_replay_context(&self) -> Option<(String, u64)> {
        self.stabilizing
            .as_ref()
            .and_then(|session| session.resource_replay_context())
            .or_else(|| self.hot.resource_replay_context())
    }

    pub fn authorize_prefetch_files(&mut self, requests: impl IntoIterator<Item = FileRequest>) {
        let requests = requests.into_iter().collect::<Vec<_>>();
        if let Some(stabilizing) = &mut self.stabilizing {
            stabilizing.authorize_prefetch_files(requests.clone());
        } else {
            self.hot.authorize_prefetch_files(requests.clone());
        }
        // Keep a hot-path authorization available when a speculative response
        // arrives while a fixed-point pass is suspended; the stabilizing pass
        // receives its own copy above.
        if self.stabilizing.is_some() {
            self.hot.authorize_prefetch_files(requests);
        }
    }

    pub fn advance(&mut self) -> CompileAttemptResult {
        let result = self.hot.compile_attempt();
        if let CompileAttemptResult::Complete(output) = &result {
            match self.output_from_hot(output.clone()) {
                Ok(accepted) => {
                    if self.hot.stabilization_required() {
                        self.display = Some(accepted);
                    } else {
                        self.stable = Some(accepted.clone());
                        self.display = Some(accepted);
                    }
                }
                Err(error) => return CompileAttemptResult::Error(error),
            }
        }
        result
    }

    pub fn stabilize_attempt(&mut self) -> EditorStabilizationAttempt {
        let Some(display) = self.display.as_ref() else {
            return EditorStabilizationAttempt::Error(LatexProjectError::InvalidPatch(
                "cannot stabilize before an editor pass completes".into(),
            ));
        };
        if !self.hot.stabilization_required() {
            return EditorStabilizationAttempt::Complete(Box::new(display.clone()));
        }
        if self.stabilizing.is_none() {
            match LatexProjectSession::new_tex_only_from_provisional(&self.hot, self.limits) {
                Ok(session) => self.stabilizing = Some(session),
                Err(error) => return EditorStabilizationAttempt::Error(error),
            }
        }
        let stabilizing = self.stabilizing.as_mut().expect("created above");
        match stabilizing.compile_attempt() {
            LatexProjectAttempt::NeedResources(needs) => {
                EditorStabilizationAttempt::NeedResources(needs)
            }
            LatexProjectAttempt::Error(error) => {
                self.stabilizing = None;
                EditorStabilizationAttempt::Error(error)
            }
            LatexProjectAttempt::Complete(output) => {
                let mut completed = *output;
                // The fixed-point adapter counts its first cold pass as one;
                // include the already published provisional pass as well.
                completed.passes = completed.passes.saturating_add(1);
                let accepted_tex = stabilizing
                    .take_accepted_tex()
                    .expect("completed stabilization retains its accepted TeX session");
                self.hot = accepted_tex;
                self.hot.mark_stable();
                self.display = Some(completed.clone());
                self.stable = Some(completed.clone());
                self.stabilizing = None;
                EditorStabilizationAttempt::Complete(Box::new(completed))
            }
        }
    }

    #[must_use]
    pub fn status(&self) -> Option<EditorSessionStatus> {
        let display = self.display.as_ref()?;
        if let Some(stabilizing) = &self.stabilizing {
            return Some(EditorSessionStatus::Stabilizing {
                revision: display.revision,
                completed_passes: stabilizing.completed_passes().saturating_add(1),
                stabilization_required: true,
            });
        }
        if self.hot.stabilization_required() {
            Some(EditorSessionStatus::Provisional {
                revision: display.revision,
                stabilization_required: true,
            })
        } else {
            Some(EditorSessionStatus::Stable {
                revision: display.revision,
                passes: display.passes,
                stabilization_required: false,
            })
        }
    }

    #[must_use]
    pub const fn display_output(&self) -> Option<&LatexProjectOutput> {
        self.display.as_ref()
    }

    #[must_use]
    pub const fn stable_output(&self) -> Option<&LatexProjectOutput> {
        self.stable.as_ref()
    }

    #[must_use]
    pub fn revision(&self) -> Option<tex_incr::RevisionId> {
        self.hot.revision()
    }

    #[must_use]
    pub fn content_hash(&self) -> Option<ContentHash> {
        self.hot.content_hash()
    }

    #[must_use]
    pub fn render_update(&self) -> Option<&crate::RenderUpdate> {
        self.hot.render_update()
    }

    pub fn acknowledge_render_update(
        &mut self,
        revision: u64,
        digest: crate::RenderDigest,
    ) -> Result<(), CompileError> {
        self.hot.acknowledge_render_update(revision, digest)
    }

    #[must_use]
    pub fn render_resync(&self) -> Option<crate::RenderUpdate> {
        self.hot.render_resync()
    }

    /// Resolves one HTML page/event/unit against the current display output.
    pub fn rendered_source_location(
        &self,
        page: u32,
        event: u32,
        unit: Option<u32>,
        output_id: RenderedOutputId,
        revision: RevisionId,
    ) -> Result<Option<RenderedSourceResult>, CompileError> {
        self.hot
            .rendered_source_location(page, event, unit, output_id, revision)
    }

    #[must_use]
    pub const fn reuse_metrics(&self) -> Option<tex_incr::ReuseMetrics> {
        self.hot.reuse_metrics()
    }

    #[must_use]
    pub fn retention_metrics(&self) -> Option<RetentionMetrics> {
        self.hot.retention_metrics()
    }

    #[must_use]
    pub fn accepted_input_observations(&self) -> Option<AcceptedInputObservationLedger> {
        self.hot.accepted_input_observations()
    }

    #[must_use]
    pub fn resolved_file_count(&self) -> usize {
        self.hot.resolved_file_count()
    }

    #[must_use]
    pub fn cached_file_bytes(&self) -> usize {
        self.hot.cached_file_bytes()
    }

    fn output_from_hot(&self, tex: MemoryRunOutput) -> Result<LatexProjectOutput, CompileError> {
        let revision = self.hot.revision().expect("completed pass has a revision");
        let content_hash = self.hot.content_hash().expect("completed pass has a hash");
        let generated_fingerprint = self.hot.accepted_generated_fingerprint()?;
        let generated_files = generated_files(&tex, &generated_fingerprint);
        Ok(LatexProjectOutput {
            revision,
            content_hash,
            passes: 1,
            tex,
            bibliography: None,
            generated_files,
            fingerprint: ProjectConvergenceFingerprint {
                backend: None,
                generated: generated_fingerprint,
            },
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EditorResourceError {
    Advance(CompileError),
    Stabilization(LatexProjectError),
}

impl fmt::Display for EditorResourceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Advance(error) => error.fmt(formatter),
            Self::Stabilization(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for EditorResourceError {}

fn generated_files(
    output: &MemoryRunOutput,
    fingerprint: &[(VirtualPath, ContentHash)],
) -> Vec<MemoryOutputFile> {
    fingerprint
        .iter()
        .filter_map(|(path, _)| {
            output
                .files
                .iter()
                .find(|file| {
                    file.path
                        .to_str()
                        .and_then(|candidate| VirtualPath::user(candidate).ok())
                        .as_ref()
                        == Some(path)
                })
                .map(|file| MemoryOutputFile {
                    path: PathBuf::from(path.as_str()),
                    bytes: file.bytes.clone(),
                })
        })
        .collect()
}

#[cfg(test)]
mod tests;
