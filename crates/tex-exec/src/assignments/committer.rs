//! Authoritative scoped assignment commits.
//!
//! Scanners deliver typed values; this boundary alone decides whether an
//! e-TeX local write is redundant, selects the local/global state barrier, and
//! emits `\tracingassigns`.

use tex_state::diagnostic::DiagnosticEffects;
use tex_state::env::AssignmentScope;
use tex_state::env::banks::{DimenParam, GlueParam, IntParam, TokParam};
use tex_state::glue::GlueSpec;
use tex_state::interner::Symbol;
use tex_state::meaning::{Meaning, ResolvedMeaning};
use tex_state::scaled::Scaled;
use tex_state::token::Token;
use tex_state::{GlueId, TokenListId, Universe};

use super::tracing;

/// Whether e-TeX's identical-local assignment shortcut suppresses this write.
///
/// TeX82 §277 always executes `eq_define`/`eq_word_define`. e-TeX change
/// [19.277] adds the early return only while `eTeX_ex` is true; global writes
/// still use the unconditional `geq_define` path.
pub(crate) fn redundant_local_assignment<T: Eq>(
    etex_extended: bool,
    current: &T,
    replacement: &T,
    global: bool,
) -> bool {
    etex_extended && !global && current == replacement
}

/// Borrow-scoped authority for all state written by TeX assignment families.
pub(crate) struct AssignmentCommitter<'a> {
    stores: &'a mut Universe,
    diagnostic_effects: &'a mut DiagnosticEffects,
}

impl<'a> AssignmentCommitter<'a> {
    pub(crate) fn new(
        stores: &'a mut Universe,
        diagnostic_effects: &'a mut DiagnosticEffects,
    ) -> Self {
        Self {
            stores,
            diagnostic_effects,
        }
    }

    fn redundant_word<T: Eq>(&self, current: &T, replacement: &T) -> bool {
        redundant_local_assignment(
            self.stores.int_param(IntParam::ETEX_EXTENDED_MODE) > 0,
            &current,
            &replacement,
            false,
        )
    }

    fn redundant_zero_glue(&self, current: Option<GlueId>, replacement: &GlueSpec) -> bool {
        self.stores.int_param(IntParam::ETEX_EXTENDED_MODE) > 0
            && current.is_none()
            && replacement.has_zero_components()
    }

    pub(crate) fn scoped_word<T, Write, Trace>(
        &mut self,
        current: T,
        replacement: T,
        global: bool,
        write: Write,
        trace: Trace,
    ) where
        T: Eq + Copy,
        Write: FnOnce(&mut Universe, bool),
        Trace: FnOnce(&mut Universe, &mut DiagnosticEffects, bool),
    {
        let _ = self.direct_scoped_word(current, replacement, global, write, trace);
    }

    pub(crate) fn direct_scoped_word<T, Write, Trace>(
        &mut self,
        current: T,
        replacement: T,
        global: bool,
        write: Write,
        trace: Trace,
    ) -> bool
    where
        T: Eq + Copy,
        Write: FnOnce(&mut Universe, bool),
        Trace: FnOnce(&mut Universe, &mut DiagnosticEffects, bool),
    {
        let redundant = redundant_local_assignment(
            self.stores.int_param(IntParam::ETEX_EXTENDED_MODE) > 0,
            &current,
            &replacement,
            global,
        );
        if global || !redundant {
            write(self.stores, global);
        }
        trace(self.stores, self.diagnostic_effects, !redundant);
        !redundant
    }

    pub(crate) fn unscoped<Write>(&mut self, write: Write)
    where
        Write: FnOnce(&mut Universe),
    {
        write(self.stores);
    }

    pub(crate) fn unscoped_with_effects<Write>(&mut self, write: Write)
    where
        Write: FnOnce(&mut Universe, &mut DiagnosticEffects),
    {
        write(self.stores, self.diagnostic_effects);
    }

    pub(crate) fn try_unscoped<E, Write>(&mut self, write: Write) -> Result<(), E>
    where
        Write: FnOnce(&mut Universe) -> Result<(), E>,
    {
        write(self.stores)
    }

    pub(crate) fn count(&mut self, index: u16, value: i32, global: bool) {
        let old = self
            .stores
            .count(index)
            .expect("count-register index is admitted");
        let redundant = !global && self.redundant_word(&old, &value);
        if global {
            self.stores
                .assign_count(index, value, AssignmentScope::Global)
                .expect("global count assignment targets admitted state");
        } else if !redundant {
            self.stores
                .assign_count(index, value, AssignmentScope::Local)
                .expect("local count assignment targets admitted state");
        }
        tracing::trace_int_register(
            self.stores,
            self.diagnostic_effects,
            index,
            global,
            old,
            value,
        );
    }

    pub(crate) fn dimension(&mut self, index: u16, value: Scaled, global: bool) {
        let old = self
            .stores
            .dimension(index)
            .expect("dimension-register index is admitted");
        let redundant = !global && self.redundant_word(&old, &value);
        if global {
            self.stores
                .assign_dimension(index, value, AssignmentScope::Global)
                .expect("global dimension assignment targets admitted state");
        } else if !redundant {
            self.stores
                .assign_dimension(index, value, AssignmentScope::Local)
                .expect("local dimension assignment targets admitted state");
        }
        tracing::trace_dimen_register(
            self.stores,
            self.diagnostic_effects,
            index,
            global,
            old,
            value,
        );
    }

    pub(crate) fn skip(
        &mut self,
        index: u16,
        value: GlueSpec,
        global: bool,
        mu: bool,
        redundant: bool,
        reassigning: bool,
    ) {
        let value = if value.has_zero_components() {
            GlueSpec::ZERO
        } else {
            value
        };
        let old = if mu {
            self.stores.muskip(index)
        } else {
            self.stores
                .glue_register(index)
                .expect("glue-register index is admitted")
        };
        let old_spec = old.map_or(GlueSpec::ZERO, |id| self.stores.glue(id));
        let redundant = !global && (redundant || self.redundant_zero_glue(old, &value));
        if !redundant {
            let new = if value == GlueSpec::ZERO {
                None
            } else {
                Some(
                    self.stores
                        .allocate_glue(value)
                        .expect("assignment glue fits admitted durable storage"),
                )
            };
            match (mu, global) {
                (true, true) => {
                    self.stores
                        .assign_mu_glue_register(index, new, AssignmentScope::Global)
                }
                (true, false) => {
                    self.stores
                        .assign_mu_glue_register(index, new, AssignmentScope::Local)
                }
                (false, true) => {
                    self.stores
                        .assign_glue_register(index, new, AssignmentScope::Global)
                }
                (false, false) => {
                    self.stores
                        .assign_glue_register(index, new, AssignmentScope::Local)
                }
            }
            .expect("glue-register assignment targets admitted state");
        }
        let changed = !(reassigning || (old.is_none() && value == GlueSpec::ZERO));
        if mu {
            tracing::trace_muglue_register(
                self.stores,
                self.diagnostic_effects,
                index,
                global,
                old_spec,
                value,
                changed,
            );
        } else {
            tracing::trace_glue_register(
                self.stores,
                self.diagnostic_effects,
                index,
                global,
                old_spec,
                value,
                changed,
            );
        }
    }

    pub(crate) fn toks(&mut self, index: u16, value: Option<TokenListId>, global: bool) {
        let old = self
            .stores
            .token_register(index)
            .expect("token-register index is admitted");
        let new = value.clone();
        let redundant = !global && self.redundant_word(&old, &new);
        if global {
            self.stores
                .assign_token_register(index, value, AssignmentScope::Global)
                .expect("global token assignment targets admitted state");
        } else if !redundant {
            self.stores
                .assign_token_register(index, value, AssignmentScope::Local)
                .expect("local token assignment targets admitted state");
        }
        tracing::trace_toks_register(
            self.stores,
            self.diagnostic_effects,
            index,
            global,
            old,
            new,
        );
    }

    pub(crate) fn int_parameter(&mut self, index: u16, value: i32, global: bool) {
        let parameter = IntParam::new(index);
        let old = self.stores.int_param(parameter);
        let tracing_before = self.stores.int_param(IntParam::TRACING_ASSIGNS) > 0;
        let redundant = !global && self.redundant_word(&old, &value);
        if global {
            self.stores
                .assign_int_param(parameter, value, AssignmentScope::Global)
                .expect("global integer-parameter assignment targets admitted state");
        } else if !redundant {
            self.stores
                .assign_int_param(parameter, value, AssignmentScope::Local)
                .expect("local integer-parameter assignment targets admitted state");
        }
        tracing::trace_int_param(
            self.stores,
            self.diagnostic_effects,
            index,
            tracing_before,
            global,
            old,
            value,
        );
    }

    pub(crate) fn dimension_parameter(&mut self, index: u16, value: Scaled, global: bool) {
        let parameter = DimenParam::new(index);
        let old = self.stores.dimen_param(parameter);
        let redundant = !global && self.redundant_word(&old, &value);
        if global {
            self.stores
                .assign_dimen_param(parameter, value, AssignmentScope::Global)
                .expect("global dimension-parameter assignment targets admitted state");
        } else if !redundant {
            self.stores
                .assign_dimen_param(parameter, value, AssignmentScope::Local)
                .expect("local dimension-parameter assignment targets admitted state");
        }
        tracing::trace_dimen_param(
            self.stores,
            self.diagnostic_effects,
            index,
            global,
            old,
            value,
        );
    }

    pub(crate) fn token_parameter(
        &mut self,
        index: u16,
        value: Option<TokenListId>,
        global: bool,
    ) {
        let parameter = TokParam::new(index);
        let old = self
            .stores
            .token_parameter(parameter)
            .expect("token-parameter index is admitted");
        let redundant = !global && self.redundant_word(&old, &value);
        if global {
            self.stores
                .assign_token_parameter(parameter, value.clone(), AssignmentScope::Global)
                .expect("global token-parameter assignment targets admitted state");
        } else if !redundant {
            self.stores
                .assign_token_parameter(parameter, value.clone(), AssignmentScope::Local)
                .expect("local token-parameter assignment targets admitted state");
        }
        tracing::trace_tok_param(
            self.stores,
            self.diagnostic_effects,
            index,
            global,
            old,
            value,
        );
    }

    pub(crate) fn glue_parameter(&mut self, index: u16, value: GlueSpec, global: bool) {
        let value = if value.has_zero_components() {
            GlueSpec::ZERO
        } else {
            value
        };
        let parameter = GlueParam::new(index);
        let old = self.stores.glue_param(parameter);
        let old_spec = old.map_or(GlueSpec::ZERO, |id| self.stores.glue(id));
        let redundant = !global && self.redundant_zero_glue(old, &value);
        if !redundant {
            let new = if value == GlueSpec::ZERO {
                None
            } else {
                Some(
                    self.stores
                        .allocate_glue(value)
                        .expect("parameter glue fits admitted durable storage"),
                )
            };
            if global {
                self.stores
                    .assign_glue_parameter(parameter, new, AssignmentScope::Global)
                    .expect("global glue-parameter assignment targets admitted state");
            } else {
                self.stores
                    .assign_glue_parameter(parameter, new, AssignmentScope::Local)
                    .expect("local glue-parameter assignment targets admitted state");
            }
        }
        tracing::trace_glue_param(
            self.stores,
            self.diagnostic_effects,
            index,
            global,
            old_spec,
            value,
            !redundant,
        );
    }

    pub(crate) fn meaning<F>(
        &mut self,
        target: Symbol,
        token: Token,
        meaning: Meaning,
        global: bool,
        write: F,
    ) where
        F: FnOnce(&mut Universe),
    {
        let _ = self.direct_meaning(target, token, meaning, global, write);
    }

    /// Commits a meaning directly, preserving e-TeX's redundant-local and
    /// `\tracingassigns` rules.
    pub(crate) fn direct_meaning<F>(
        &mut self,
        target: Symbol,
        token: Token,
        meaning: Meaning,
        global: bool,
        write: F,
    ) -> bool
    where
        F: FnOnce(&mut Universe),
    {
        let redundant = !global
            && self.redundant_word(
                &self.stores.meaning(target),
                &ResolvedMeaning::Static(meaning),
            );
        tracing::trace_meaning_write(
            self.stores,
            self.diagnostic_effects,
            token,
            !redundant,
            global,
            |stores| {
                if global || !redundant {
                    write(stores);
                }
            },
        );
        !redundant
    }

    pub(crate) fn box_register<F>(
        &mut self,
        index: u16,
        boxed: Option<&tex_state::page_node_arena::PageListId>,
        global: bool,
        write: F,
    ) where
        F: FnOnce(&mut Universe),
    {
        tracing::trace_box_write(
            self.stores,
            self.diagnostic_effects,
            index,
            global,
            boxed,
            write,
        );
    }
}
