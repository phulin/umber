//! effect publication operations on the existing World owner.

use super::*;

impl World {
    #[must_use]
    pub fn shell_escape_records(&self) -> &[ShellEscapeRecord] {
        &self.shell_escapes
    }

    #[must_use]
    pub fn effect_pos(&self) -> EffectPos {
        EffectPos(self.effect_base.raw() + self.effects.len() as u64)
    }

    #[must_use]
    pub fn effect_records(&self) -> &[EffectRecord] {
        self.effects.as_slice()
    }

    /// Detaches canonical effect values and their optional rendered
    /// stream-open contexts in one ordinal-aligned projection.
    ///
    /// Terminal publication phases are placed after ordinary records in phase
    /// order while preserving emission order within each phase.
    #[doc(hidden)]
    #[must_use]
    pub fn detached_effect_records(&self) -> (Vec<EffectRecord>, Vec<Option<String>>) {
        let mut ordinary = Vec::with_capacity(self.effects.len());
        let mut terminal = Vec::new();
        for (index, &phase) in self.effect_terminal_phases.iter().enumerate() {
            match phase {
                None => ordinary.push(index),
                Some(phase) => terminal.push((index, phase)),
            }
        }
        terminal.sort_by_key(|&(_, phase)| phase);
        let mut records = Vec::with_capacity(self.effects.len());
        let mut contexts = Vec::with_capacity(self.effects.len());
        for index in ordinary
            .into_iter()
            .chain(terminal.into_iter().map(|(index, _)| index))
        {
            let record = self.effects[index].clone();
            let context = if matches!(record, EffectRecord::StreamOpen { .. }) {
                self.stream_open_contexts[index].clone()
            } else {
                None
            };
            records.push(record);
            contexts.push(context);
        }
        (records, contexts)
    }

    #[doc(hidden)]
    #[must_use]
    pub fn effect_root_identity(&self) -> EffectRootIdentity {
        effect_root_identity_for(&self.effects)
    }

    /// Number of effects accepted before this revision's private suffix.
    #[doc(hidden)]
    #[must_use]
    pub const fn page_effect_prefix_len(&self) -> usize {
        0
    }

    #[doc(hidden)]
    pub fn visit_pending_page_effects(
        &self,
        pending_live_end: usize,
        visit: impl FnMut(usize, &EffectRecord),
    ) {
        let pending = self.pending_page_effect_range(pending_live_end);
        self.visit_page_effect_range(pending, visit);
    }

    pub(super) fn visit_page_effect_range(
        &self,
        range: std::ops::Range<usize>,
        mut visit: impl FnMut(usize, &EffectRecord),
    ) -> usize {
        let live_start = range.start.min(self.effects.len());
        let live_end = range.end.min(self.effects.len()).max(live_start);
        for (offset, record) in self.effects[live_start..live_end].iter().enumerate() {
            visit(live_start + offset, record);
        }
        live_end - live_start
    }

    /// Prefix-or-live indices not yet embedded in a committed page, bounded
    /// by the caller's pre-shipout live-effect end.
    #[doc(hidden)]
    #[must_use]
    pub fn pending_page_effect_range(&self, pending_live_end: usize) -> std::ops::Range<usize> {
        let end = self
            .page_effect_prefix_len()
            .saturating_add(pending_live_end.min(self.effects.len()));
        self.page_effect_artifact_cursor.min(end)..end
    }

    /// Closes the page-visible effect interval after an artifact commit.
    #[doc(hidden)]
    pub fn finish_page_effect_interval(&mut self) {
        self.page_effect_artifact_cursor = self
            .page_effect_prefix_len()
            .saturating_add(self.effects.len());
    }

    pub(super) fn drain_page_effect_interval_prefix(&mut self, count: usize) {
        let prefix = self.page_effect_prefix_len();
        if self.page_effect_artifact_cursor > prefix {
            self.page_effect_artifact_cursor = prefix
                + self
                    .page_effect_artifact_cursor
                    .saturating_sub(prefix)
                    .saturating_sub(count);
        }
    }

    /// Absolute position of a page-visible prefix-or-live effect.
    #[doc(hidden)]
    #[must_use]
    pub fn page_effect_position(&self, index: usize) -> Option<EffectPos> {
        let len = self
            .page_effect_prefix_len()
            .checked_add(self.effects.len())?;
        (index < len).then(|| {
            EffectPos::from_raw(u64::try_from(index).unwrap_or(u64::MAX).saturating_add(1))
        })
    }

    /// Absolute append-only identity of one currently retained effect.
    #[must_use]
    pub fn effect_position(&self, index: usize) -> Option<EffectPos> {
        (index < self.effects.len()).then(|| {
            EffectPos(self.effect_base.raw() + u64::try_from(index).unwrap_or(u64::MAX) + 1)
        })
    }

    /// Retargets the first pending stream-open after an authoritative,
    /// retry-safe failure.
    ///
    /// Earlier effects have already been drained by [`Self::commit_effects`];
    /// the failed open and its following suffix remain ordered and untouched.
    /// TeX82 §1374 changes only the failed open's filename before retrying.
    pub fn retarget_pending_stream_open(
        &mut self,
        failed: &StreamOpenFailure,
        replacement: impl Into<PathBuf>,
    ) -> Result<(), WorldError> {
        let replacement = replacement.into();
        let (path_id, path) = self.retain_stream_path(replacement.clone());
        let next_effect_position = self.effect_base.0 + 1;
        let slot = {
            let Some(EffectRecord::StreamOpen { slot, target }) = self.effects_mut().first_mut()
            else {
                return Err(WorldError::new(
                    "retarget stream open",
                    Some(failed.path.clone()),
                    "the pending effect prefix does not begin with a stream open",
                ));
            };
            if next_effect_position != failed.position.0
                || *slot != failed.slot
                || target.path.as_ref() != failed.path
            {
                return Err(WorldError::new(
                    "retarget stream open",
                    Some(failed.path.clone()),
                    "the pending stream open identity, slot, or target is stale",
                ));
            }
            target.path = Arc::clone(&path);
            target.path_id = path_id;
            *slot
        };
        if let Some(live) = self.stream_bufs_mut().write_streams[slot.index()].as_mut() {
            live.path = path;
            live.path_id = path_id;
        }
        Ok(())
    }
}
