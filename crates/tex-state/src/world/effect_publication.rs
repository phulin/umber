//! effect publication operations on the existing World owner.

use super::*;

impl World {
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

    /// Live indices not yet embedded in a committed page, bounded by the
    /// caller's pre-shipout live-effect end.
    #[doc(hidden)]
    #[must_use]
    pub fn pending_page_effect_range(&self, pending_live_end: usize) -> std::ops::Range<usize> {
        let end = pending_live_end.min(self.effects.len());
        self.page_effect_artifact_cursor.min(end)..end
    }

    /// Closes the page-visible effect interval after an artifact commit.
    #[doc(hidden)]
    pub fn finish_page_effect_interval(&mut self) {
        self.page_effect_artifact_cursor = self.effects.len();
    }

    pub(super) fn drain_page_effect_interval_prefix(&mut self, count: usize) {
        self.page_effect_artifact_cursor = self.page_effect_artifact_cursor.saturating_sub(count);
    }
}
