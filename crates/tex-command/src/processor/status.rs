//! Scanner-status ownership and EOF classification.
//!
//! TeX.web's `scanner_status` is live command-machine state, rather than a
//! collection of flags on individual scanners.  This module deliberately
//! chooses the status and the canonical incomplete-input classification, but
//! does not inject recovery input: that is the outer-validity operation.

use tex_state::interner::Symbol;

use crate::{CommandProcessor, CommandState};

/// Persistent scanner status and the warning context owned by that status.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub(crate) struct ScannerState {
    status: ScannerStatus,
    warning: Option<ScannerWarning>,
}

#[allow(dead_code)] // consumed by the ordered scanner and macro-call milestones
impl ScannerState {
    /// Installs one scanner episode, retaining the complete outer episode for
    /// canonical restoration on every return path.
    /// Returns the live status.
    pub(crate) const fn status(&self) -> &ScannerStatus {
        &self.status
    }

    /// Returns the warning identity owned by the live scanner episode.
    pub(crate) const fn warning(&self) -> Option<ScannerWarning> {
        self.warning
    }

    /// Classifies terminal EOF without making a recovery mutation.
    pub(crate) const fn eof_legality(&self) -> EofLegality {
        self.status.eof_legality()
    }

    /// True only when no scanner episode or stale warning remains live.
    pub(crate) const fn is_quiescent(&self) -> bool {
        matches!(self.status, ScannerStatus::Normal) && self.warning.is_none()
    }

    /// Leaves the current scanner episode before its inserted recovery input
    /// is delivered. The scoped caller still restores its complete outer
    /// state when it returns.
    pub(crate) fn clear_for_recovery(&mut self) {
        self.status = ScannerStatus::Normal;
        self.warning = None;
    }
}

#[allow(dead_code)] // invoked by the ordered scanner, macro-call, and conditional milestones
impl CommandState {
    pub(crate) fn begin_scanner_status(&mut self, status: ScannerStatus) -> ScannerState {
        let prior = std::mem::replace(
            &mut self.scanner,
            ScannerState {
                warning: status.warning(),
                status,
            },
        );
        self.delivery_mode
            .set_scanner_active(!matches!(status, ScannerStatus::Normal));
        prior
    }

    pub(crate) fn restore_scanner_status(&mut self, prior: ScannerState) {
        self.scanner = prior;
        self.delivery_mode
            .set_scanner_active(!matches!(self.scanner.status(), ScannerStatus::Normal));
    }

    pub(crate) fn clear_scanner_for_recovery(&mut self) {
        self.scanner.clear_for_recovery();
        self.delivery_mode.set_scanner_active(false);
    }

    /// Runs one scanner operation with typed status and warning ownership.
    ///
    /// The complete former scanner state is restored after the operation's
    /// normal or recoverable return, including after nested scanner episodes.
    pub(crate) fn with_scanner_status<T>(
        &mut self,
        status: ScannerStatus,
        operation: impl FnOnce(&mut Self) -> T,
    ) -> T {
        let prior = self.begin_scanner_status(status);
        let result = operation(self);
        self.restore_scanner_status(prior);
        result
    }
}

impl CommandProcessor<'_> {
    /// Enters one processor-owned scanner episode.
    ///
    /// The returned value retains both the installed semantic status and the
    /// complete prior scanner state.  Callers hand it back to
    /// [`Self::finish_scanner_episode`] on every normal or recoverable exit;
    /// outer-validity recovery may clear the live state in between without
    /// losing the canonical exit transition.
    #[inline(always)]
    pub(crate) fn begin_scanner_episode(
        &mut self,
        status: ScannerStatus,
        _visibility: ScannerStatusVisibility,
    ) -> ScannerEpisode {
        let prior = self.command.begin_scanner_status(status);
        ScannerEpisode {
            installed: status,
            prior,
        }
    }

    /// Reasserts an episode cleared by nested outer-validity recovery.
    ///
    /// TeX82 §400 restores an enclosing collector after §394 aborts a
    /// macro argument.
    pub(crate) fn resume_scanner_episode_after_recovery(&mut self, episode: &ScannerEpisode) {
        if !matches!(self.command.scanner.status(), ScannerStatus::Normal) {
            return;
        }
        let _ = self.command.begin_scanner_status(episode.installed);
    }

    /// Restores an episode's complete prior scanner state.
    pub(crate) fn finish_scanner_episode(&mut self, episode: ScannerEpisode) {
        self.command.restore_scanner_status(episode.prior);
    }
}

/// Legacy visibility marker retained at call sites.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum ScannerStatusVisibility {
    Observed,
    Hidden,
}

/// Processor-owned lifetime of one live scanner-status installation.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct ScannerEpisode {
    installed: ScannerStatus,
    prior: ScannerState,
}

/// Typed shell for TeX's live `scanner_status`.
#[allow(dead_code)] // status variants are installed by later scanner callers
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub(crate) enum ScannerStatus {
    #[default]
    Normal,
    Skipping(SkippingContext),
    Defining(DefinitionContext),
    Matching(MatchingContext),
    Aligning(AlignmentScanContext),
    Absorbing(AbsorbingContext),
}

#[allow(dead_code)] // invoked by ScannerState installation
impl ScannerStatus {
    const fn warning(&self) -> Option<ScannerWarning> {
        match self {
            Self::Normal => None,
            Self::Skipping(context) => Some(context.warning),
            Self::Defining(context) => Some(context.warning),
            Self::Matching(context) => Some(context.warning),
            Self::Aligning(context) => Some(context.warning),
            Self::Absorbing(context) => Some(context.warning),
        }
    }

    /// The canonical runaway family selected at terminal input exhaustion.
    pub(crate) const fn eof_legality(&self) -> EofLegality {
        match self {
            Self::Normal => EofLegality::Legal,
            Self::Skipping(_) => EofLegality::Runaway(RunawayKind::Conditional),
            Self::Defining(_) => EofLegality::Runaway(RunawayKind::Definition),
            Self::Matching(_) => EofLegality::Runaway(RunawayKind::MacroArgument),
            Self::Aligning(_) => EofLegality::Runaway(RunawayKind::AlignmentPreamble),
            Self::Absorbing(_) => EofLegality::Runaway(RunawayKind::AbsorbedTokens),
        }
    }

    pub(crate) const fn diagnostic_name(&self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Skipping(_) => "skipping",
            Self::Defining(_) => "defining",
            Self::Matching(_) => "matching",
            Self::Aligning(_) => "aligning",
            Self::Absorbing(_) => "absorbing",
        }
    }
}

/// A warning source retained for canonical runaway diagnostics.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct ScannerWarning(pub(crate) u64);

/// Stable identity of the condition whose text is being skipped.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct ConditionId(pub(crate) u64);

/// Identity of a live token builder in transient command state.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct TokenBuilderId(pub(crate) u64);

/// Identity of a live macro-argument builder in transient command state.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct ArgumentBuilderId(pub(crate) u64);

/// Identity of an active alignment scan.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct AlignmentId(pub(crate) u64);

/// Context for skipped conditional text.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct SkippingContext {
    pub(crate) condition: ConditionId,
    pub(crate) warning: ScannerWarning,
    /// TeX82 §494's `skip_line:=line`, which §336 prints as "all text was
    /// ignored after line N". It is the line skipping *began* on, not the
    /// line the `\if` opened on, so it cannot be read back off the frame.
    pub(crate) skip_line: u32,
    /// TeX82 §336's `cur_if`: the conditional whose text was being skipped.
    pub(crate) conditional: crate::conditionals::ConditionalKind,
}

/// Context for a macro definition's parameter/replacement scan.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct DefinitionContext {
    pub(crate) target: Option<Symbol>,
    pub(crate) builder: TokenBuilderId,
    pub(crate) warning: ScannerWarning,
}

/// Context for macro argument matching.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct MatchingContext {
    pub(crate) macro_name: Symbol,
    pub(crate) builder: ArgumentBuilderId,
    pub(crate) warning: ScannerWarning,
}

/// Context for an alignment preamble scan.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct AlignmentScanContext {
    pub(crate) alignment: AlignmentId,
    pub(crate) builder: TokenBuilderId,
    /// TeX82 §774's saved `cs_ptr`, installed as §776's
    /// `warning_index` for the duration of the preamble scan.
    pub(crate) owner: Option<Symbol>,
    pub(crate) warning: ScannerWarning,
}

/// Context for a balanced token-list scan other than a definition/preamble.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct AbsorbingContext {
    pub(crate) owner: Option<Symbol>,
    pub(crate) builder: TokenBuilderId,
    pub(crate) warning: ScannerWarning,
}

/// Whether terminal EOF is permitted by the current scanner episode.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum EofLegality {
    Legal,
    Runaway(RunawayKind),
}

/// Canonical incomplete-input family, independent from diagnostic wording.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum RunawayKind {
    Conditional,
    Definition,
    MacroArgument,
    AlignmentPreamble,
    AbsorbedTokens,
}

/// The context captured before canonical outer-validity recovery clears the
/// active scanner episode.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) struct RecoveryContext {
    pub(crate) status: ScannerStatus,
    pub(crate) warning: Option<ScannerWarning>,
}

impl ScannerState {
    pub(crate) fn recovery_context(&self) -> RecoveryContext {
        RecoveryContext {
            status: self.status,
            warning: self.warning,
        }
    }
}
