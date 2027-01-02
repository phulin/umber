//! Canonical command-input recovery and backup transitions.

use tex_state::meaning::Meaning;
use tex_state::token::{Catcode, OriginId, Token, TracedTokenWord};

use crate::AlignmentDeliveryEvent;
use crate::command::CurrentCommand;
use crate::error::CommandError;
use crate::input::{PackedTokenSpanHandle, ReplayTrace, RetirementBehavior, TokenBehavior};

use super::CommandProcessor;

impl CommandProcessor<'_> {
    /// Captures a complete command-neutral site for an error that is being
    /// queued by the executor while the delivered command is still live.
    /// Scanner callers use the two lower-level steps separately when TeX
    /// backs the command up between capture and report completion.
    pub fn current_diagnostic_site(
        &mut self,
        command: Option<&crate::CurrentCommand>,
    ) -> tex_state::diagnostic::DiagnosticSite {
        self.complete_diagnostic_site(self.capture_diagnostic_site(command))
    }

    /// Captures only command-owned diagnostic facts before a scanner can move
    /// the offending command into a backed-up input level. No live command or
    /// context borrow crosses the report queue.
    pub fn capture_diagnostic_site(
        &self,
        command: Option<&crate::CurrentCommand>,
    ) -> tex_state::diagnostic::DiagnosticSite {
        let (command_name, observed_token, origin) = command.map_or((None, None, None), |command| {
            (
                Some(diagnostic_command_name(command.meaning())),
                Some(diagnostic_command_token_for(
                    self.state,
                    command.spelling(),
                    command.control_sequence(),
                    command.meaning(),
                )),
                (command.origin() != tex_state::token::OriginId::UNKNOWN)
                    .then_some(command.origin()),
            )
        });
        tex_state::diagnostic::DiagnosticSite {
            origin,
            observed_token,
            command: command_name,
            command_operand: None,
            context: None,
            mode: None,
            scanner_status: "normal",
            interaction: Some(self.diagnostic_interaction()),
        }
    }

    /// Captures command-owned diagnostic facts from the compact hot command
    /// before a recovery path materializes or backs it up.
    pub(crate) fn capture_hot_diagnostic_site(
        &self,
        command: &crate::command::HotCommand,
    ) -> tex_state::diagnostic::DiagnosticSite {
        self.capture_spelled_diagnostic_site(
            command.identity(),
            command.spelling(),
            command.control_sequence(),
            command.resolved_meaning(),
        )
    }

    /// Diagnostic identity depends on spelling and meaning, not delivery
    /// geometry or backup authority. Macro activation can retain just these
    /// invocation facts across matching and construct this site only on error.
    pub(crate) fn capture_spelled_diagnostic_site(
        &self,
        _identity: crate::command::CommandIdentity,
        spelling: TracedTokenWord,
        control_sequence: Option<tex_state::interner::Symbol>,
        meaning: tex_state::meaning::ResolvedMeaning,
    ) -> tex_state::diagnostic::DiagnosticSite {
        tex_state::diagnostic::DiagnosticSite {
            origin: (spelling.origin() != OriginId::UNKNOWN).then_some(spelling.origin()),
            observed_token: Some(diagnostic_command_token_for(
                self.state,
                spelling,
                control_sequence,
                meaning,
            )),
            command: Some(diagnostic_command_name(meaning)),
            command_operand: None,
            context: None,
            mode: None,
            scanner_status: "normal",
            interaction: Some(self.diagnostic_interaction()),
        }
    }

    fn diagnostic_interaction(&self) -> tex_state::InteractionMode {
        match self.state.interaction_mode_value() {
            0 => tex_state::InteractionMode::Batch,
            1 => tex_state::InteractionMode::Nonstop,
            2 => tex_state::InteractionMode::Scroll,
            3 => tex_state::InteractionMode::ErrorStop,
            _ => tex_state::InteractionMode::ErrorStop,
        }
    }

    /// Freezes the report-time context, mode, and scanner state onto a
    /// command-neutral site. This is called after any required `back_input`,
    /// so the context describes the same backed-up token that §82 displays.
    pub fn complete_diagnostic_site(
        &mut self,
        mut site: tex_state::diagnostic::DiagnosticSite,
    ) -> tex_state::diagnostic::DiagnosticSite {
        let (input_frame_count, input_frame_tail) = self.command.diagnostic_input_context(8);
        let group_tail = self
            .state
            .group_frames()
            .iter()
            .rev()
            .take(8)
            .map(|frame| tex_state::diagnostic::DiagnosticGroup {
                kind: frame.kind().diagnostic_name(),
                entered_line: frame.entered_line(),
            })
            .collect();
        site.context = Some(tex_state::diagnostic::DiagnosticContext {
            input_frame_count,
            input_frame_tail,
            group_depth: u32::try_from(self.state.group_frames().len()).unwrap_or(u32::MAX),
            group_tail,
        });
        // TeX82 §1370 temporarily sets `mode:=0` while `write_out` expands a
        // deferred write. The enclosing executor mode is not the mode of the
        // diagnostic, and consulting it would count a second host fact in
        // addition to §418's one consuming-primitive query.
        site.mode = if self.command.expanding_deferred_write() {
            Some("no mode")
        } else {
            Some(self.facts.as_mut().diagnostic_mode_name())
        };
        site.scanner_status = self.command.scanner.status().diagnostic_name();
        site
    }

    fn complete_first_recoverable_site(
        &mut self,
        site: Option<tex_state::diagnostic::DiagnosticSite>,
    ) {
        if !self.diagnostic_effects.first_recoverable_site_missing() {
            return;
        }
        let mut site = site.unwrap_or_else(|| self.capture_diagnostic_site(None));
        if site.command.is_none() && site.observed_token.is_none() {
            // Reports which did not retain a command (startup/format and
            // legacy outer seams) still get structural context, but their
            // interaction is already fixed by ErrorReport::error_inner. Do
            // not let the post-dialog mode overwrite that response.
            site.interaction = None;
        }
        let site = self.complete_diagnostic_site(site);
        self.diagnostic_effects.complete_first_recoverable(site);
    }

    /// Reports TeX82 §1096's `hmode+par_end` recovery predicate.
    ///
    /// `align_state` belongs to raw command delivery, so the stomach asks
    /// this command-owned question instead of mirroring the brace counter.
    #[must_use]
    pub fn paragraph_end_needs_alignment_recovery(&self) -> bool {
        self.command.alignment.align_state < 0
    }
    /// Performs TeX82 §1127's `align_error`, the whole of §1126's
    /// `any_mode(car_ret), any_mode(tab_mark)` action.
    ///
    /// `Ok(None)` is §1128's `@<Express consternation over the fact that no
    /// alignment is in progress@>` branch (`abs(align_state)>2`): the
    /// delimiter is reported and dropped, with no backup and no insertion.
    /// `Ok(Some(brace))` is the `abs(align_state)<=2` branch: the delimiter is
    /// backed up and the missing brace is inserted above it by `ins_error`.
    /// Both backup levels and every `align_state` adjustment remain
    /// command-owned.
    ///
    /// The caller passes the delimiter exactly as main control received it;
    /// this is not an alignment-delivery event, because tex.web reaches
    /// `align_error` from `main_control`, not from `get_next`.
    pub fn recover_align_error(
        &mut self,
        command: CurrentCommand,
    ) -> Result<Option<Token>, CommandError> {
        let previous = self.command.alignment.align_state;
        if previous.unsigned_abs() > 2 {
            return Ok(None);
        }
        self.back_input(command)?;
        let recovery = self
            .command
            .alignment
            .correct_unbalanced_delimiter()
            .ok_or_else(|| CommandError::input_invariant())?;
        if !matches!(
            recovery,
            Token::Char {
                cat: Catcode::BeginGroup | Catcode::EndGroup,
                ..
            }
        ) {
            return Err(CommandError::input_invariant());
        }
        let _ = self.command.push_token_level(
            PackedTokenSpanHandle::transient([TracedTokenWord::pack(recovery, OriginId::UNKNOWN)]),
            TokenBehavior::Recovery,
            RetirementBehavior::Pop,
            ReplayTrace::Inserted,
        );
        self.command
            .alignment
            .correct_inserted_brace_backup(recovery);
        Ok(Some(recovery))
    }
    /// Performs TeX82 §1132's `align_group` `handle_right_brace` recovery.
    ///
    /// The executor selects this structural branch only after it has observed
    /// its active entry `align_group`; this command-core operation retains the
    /// delivered brace's raw backup, its alignment correction, and insertion
    /// of the inaccessible frozen `\\cr`. It does not close the group: the
    /// inserted row terminator reaches alignment delivery before brace replay.
    pub fn recover_alignment_closing_brace(
        &mut self,
        event: AlignmentDeliveryEvent,
    ) -> Result<(), CommandError> {
        let AlignmentDeliveryEvent::ClosingBrace(command) = event else {
            return Err(CommandError::input_invariant());
        };
        if !matches!(
            command.meaning(),
            tex_state::ResolvedMeaning::Static(Meaning::CharToken {
                cat: Catcode::EndGroup,
                ..
            })
        ) {
            return Err(CommandError::input_invariant());
        }
        // The brace arrived by replaying the next-cell opener backup. §325's
        // stack-conservation loop retires that exhausted backup before §1132
        // makes its own backup.
        self.back_input(command)?;
        let frozen_cr = self
            .state
            .primitive_token("cr")
            .ok_or_else(|| CommandError::input_invariant())?;
        let _ = self.command.push_token_level(
            PackedTokenSpanHandle::transient([TracedTokenWord::pack(frozen_cr, OriginId::UNKNOWN)]),
            TokenBehavior::Recovery,
            RetirementBehavior::Pop,
            ReplayTrace::Inserted,
        );
        Ok(())
    }
    /// Applies tex.web §§84/87's ErrorStop input mutation at the sole raw
    /// command/input ownership boundary.
    #[doc(hidden)]
    pub fn apply_error_stop_recovery(
        &mut self,
        mut request: tex_state::print::ErrorRecoveryRequest,
    ) -> Result<(), CommandError> {
        loop {
            match request {
                tex_state::print::ErrorRecoveryRequest::Delete(count) => {
                    let mut deleted = None;
                    for _ in 0..count {
                        match self.get_token_into(&mut deleted)? {
                            super::DeliveryStatus::End => break,
                            super::DeliveryStatus::Command => deleted = None,
                            _ => unreachable!("ordinary token delivery returns only commands"),
                        }
                    }
                    let context = self.error_context();
                    self.state.printer().print_rendered(&context);
                    match self.state.continue_error_stop_dialog(&context) {
                        tex_state::print::ErrorOutcome::Continue => return Ok(()),
                        tex_state::print::ErrorOutcome::Recovery(next) => request = next,
                        tex_state::print::ErrorOutcome::JumpOut(jump) => return Err(jump.into()),
                    }
                }
                tex_state::print::ErrorRecoveryRequest::Insert(line) => {
                    self.invalidate_delivery_freshness();
                    self.command
                        .open_error_insert_line(line.into_bytes())
                        .map_err(|_| CommandError::input_invariant())?;
                    return Ok(());
                }
            }
        }
    }
    /// Completes one synchronous error dialogue while this processor owns the
    /// sole mutable command-input route.
    pub(crate) fn finish_error_outcome(
        &mut self,
        outcome: tex_state::print::ErrorOutcome,
    ) -> Result<(), CommandError> {
        self.complete_first_recoverable_site(None);
        match outcome {
            tex_state::print::ErrorOutcome::Continue => Ok(()),
            tex_state::print::ErrorOutcome::Recovery(request) => {
                self.apply_error_stop_recovery(request)
            }
            tex_state::print::ErrorOutcome::JumpOut(jump) => Err(jump.into()),
        }
    }
    /// Performs TeX82 §1095's `head_for_vmode` replay for a stop command.
    ///
    /// In outer horizontal mode, `\\end` is not yet eligible for final
    /// termination.  TeX backs the stop command up, sets `cur_tok` to the
    /// primitive `\\par`, and backs that synthesized token up with inserted
    /// token-list ownership.  The executor subsequently applies only the
    /// typed paragraph transition; all raw input and recovery observations
    /// remain here.
    pub fn recover_stop_for_vertical_mode(
        &mut self,
        command: CurrentCommand,
    ) -> Result<(), CommandError> {
        self.insert_par_before(command)
    }
    /// Performs Web2C `partoken.ch`'s boundary replay for a positive
    /// `\partokencontext`.
    ///
    /// The boundary command is backed up first and the current `\par`
    /// control sequence is installed above it with `inserted` ownership.
    /// This is the same raw-input transition as TeX82 §1095's
    /// `head_for_vmode`; only the caller's boundary predicate differs.
    pub fn insert_partoken_before(&mut self, command: CurrentCommand) -> Result<(), CommandError> {
        self.insert_par_before(command)
    }
    fn insert_par_before(&mut self, command: CurrentCommand) -> Result<(), CommandError> {
        self.back_input(command)?;
        let par = TracedTokenWord::pack(
            Token::Cs(
                self.state
                    .symbol("par")
                    .ok_or_else(|| CommandError::input_invariant())?,
            ),
            OriginId::UNKNOWN,
        );
        let _ = self.command.push_token_level(
            PackedTokenSpanHandle::transient([par]),
            TokenBehavior::Recovery,
            RetirementBehavior::Pop,
            ReplayTrace::Inserted,
        );
        Ok(())
    }
    /// Installs TeX82 §395's `par_token` after an extra right brace in a macro
    /// argument. The offending brace has already been backed up.
    ///
    /// Unlike §336's frozen outer-validity recovery, §395 assigns the token
    /// for the ordinary `\par` control sequence. Its meaning is therefore
    /// resolved when the inserted token is delivered, including a meaning
    /// that the user has reassigned since INITEX installed the primitive.
    pub(crate) fn insert_macro_argument_recovery_par(&mut self) -> Result<(), CommandError> {
        let par = Token::Cs(
            self.state
                .symbol("par")
                .ok_or_else(|| CommandError::input_invariant())?,
        );
        let _ = self.command.push_token_level(
            PackedTokenSpanHandle::transient([TracedTokenWord::pack(par, OriginId::UNKNOWN)]),
            TokenBehavior::Recovery,
            RetirementBehavior::Pop,
            ReplayTrace::Inserted,
        );
        Ok(())
    }
    /// Performs TeX82 §1047's `insert_dollar_sign` replay for a command that
    /// §1046 lists among the "math-only cases in non-math modes, or vice
    /// versa" (for example `mmode+hrule`). TeX backs the offending command
    /// up, sets `cur_tok` to an inserted `$`, and backs that synthesized
    /// token up too, so the next two deliveries close the current math (or
    /// non-math) mode and then replay the original command in the resulting
    /// mode. The executor is responsible for the accompanying "Missing $
    /// inserted" diagnostic text; only the raw input recovery lives here.
    pub fn recover_missing_math_shift(
        &mut self,
        command: CurrentCommand,
    ) -> Result<(), CommandError> {
        self.back_input(command)?;
        let dollar_token = Token::Char {
            ch: '$',
            cat: Catcode::MathShift,
        };
        let dollar = TracedTokenWord::pack(dollar_token, OriginId::UNKNOWN);
        let _ = self.command.push_token_level(
            PackedTokenSpanHandle::transient([dollar]),
            TokenBehavior::Recovery,
            RetirementBehavior::Pop,
            ReplayTrace::Inserted,
        );
        Ok(())
    }
    /// Pushes TeX82 §327's synthesized `ins_error` token above any
    /// ordinary input that the caller has already backed up.
    ///
    /// `ins_error` is not merely a diagnostic annotation: it runs
    /// `back_input`, then changes that new level's `token_type` to `inserted`
    /// before §82 calls `show_context`. Keeping this as a distinct live level
    /// is what gives the recovery token its `<inserted text>` context while an
    /// enclosing §325 backup remains `<to be read again>`.
    pub(crate) fn push_inserted_error_token(&mut self, token: Token) {
        self.invalidate_delivery_freshness();
        let _ = self.command.push_token_level(
            PackedTokenSpanHandle::transient([TracedTokenWord::pack(token, OriginId::UNKNOWN)]),
            TokenBehavior::Recovery,
            RetirementBehavior::Pop,
            ReplayTrace::Inserted,
        );
    }
    /// Performs TeX82 §1064 `off_save` input recovery for a command.
    ///
    /// `closing` holds the one or more tokens §1065 prepares to match the
    /// current group (a single `}`/`$` character, or the two-token
    /// `\right.` a `math_left_group` needs); they replay in order, ahead of
    /// the backed-up command. The executor selects `closing` from its actual
    /// group, but raw backup, inserted-token ownership, and observer order
    /// remain in the command core. This is used by §1131 `do_endv` and by
    /// ordinary main control when an inaccessible closer must first end an
    /// intervening group.
    pub fn recover_off_save(
        &mut self,
        command: CurrentCommand,
        closing: &[Token],
    ) -> Result<(), CommandError> {
        self.back_input(command)?;
        let _ = self.command.push_token_level(
            PackedTokenSpanHandle::transient(
                closing
                    .iter()
                    .map(|&token| TracedTokenWord::pack(token, OriginId::UNKNOWN)),
            ),
            TokenBehavior::Recovery,
            RetirementBehavior::Pop,
            ReplayTrace::Inserted,
        );
        Ok(())
    }
    /// Performs TeX82 §1131's end-v instance of [`Self::recover_off_save`].
    pub fn recover_endv_off_save(
        &mut self,
        command: CurrentCommand,
        closing: Token,
    ) -> Result<(), CommandError> {
        self.recover_off_save(command, &[closing])
    }
    /// Looks up the frozen (redefinition-proof) control-sequence token for a
    /// primitive by its canonical name, e.g. TeX82's `frozen_end_group` /
    /// `frozen_right`, the tokens §1065's `off_save` inserts for a
    /// `semi_simple_group` / `math_left_group` respectively so that a
    /// user redefinition of `\endgroup` or `\right` cannot change what the
    /// recovery closes.
    pub fn frozen_primitive_token(&self, name: &str) -> Result<Token, CommandError> {
        self.state
            .primitive_token(name)
            .ok_or_else(|| CommandError::input_invariant())
    }
    /// Restores a command and composes the report §82 will render.
    ///
    /// TeX82's `back_error` is `back_input` *then* `error`, so the context is
    /// captured with the backed-up level already on the stack -- which is
    /// exactly what makes the display's `<to be read again>` line name the
    /// offending token.
    pub(crate) fn back_error_reporting(
        &mut self,
        command: CurrentCommand,
        diagnostic: u64,
        message: String,
        help: &'static [&'static str],
    ) -> Result<(), CommandError> {
        let site = self.capture_diagnostic_site(Some(&command));
        self.back_input(command)?;
        let context = self.command.output_open_context(self.state);
        let site = Some(self.complete_diagnostic_site(site));
        self.command
            .semantic_diagnostics
            .push(crate::CommandSemanticDiagnostic::Recoverable {
                identity: diagnostic,
                runaway: None,
                message,
                help,
                context,
                integer_error: None,
                site,
            });
        Ok(())
    }
    /// The plain-`error` sibling of [`Self::back_error_reporting`], for a
    /// §82 call that backs nothing up.
    pub(crate) fn report_recoverable(
        &mut self,
        diagnostic: u64,
        message: String,
        help: &'static [&'static str],
    ) {
        let context = self.command.output_open_context(self.state);
        let site = Some(self.current_diagnostic_site(None));
        self.command
            .semantic_diagnostics
            .push(crate::CommandSemanticDiagnostic::Recoverable {
                identity: diagnostic,
                runaway: None,
                message,
                help,
                context,
                integer_error: None,
                site,
            });
    }
}

fn diagnostic_command_name(meaning: tex_state::meaning::ResolvedMeaning) -> String {
    match meaning {
        tex_state::meaning::ResolvedMeaning::Macro { .. } => "macro".into(),
        tex_state::meaning::ResolvedMeaning::Static(Meaning::CharToken { cat, .. }) => match cat {
            Catcode::BeginGroup => "left_brace".into(),
            Catcode::EndGroup => "right_brace".into(),
            Catcode::MathShift => "math_shift".into(),
            Catcode::AlignmentTab => "tab_mark".into(),
            Catcode::Parameter => "mac_param".into(),
            Catcode::Superscript => "sup_mark".into(),
            Catcode::Subscript => "sub_mark".into(),
            Catcode::Space => "spacer".into(),
            Catcode::Letter => "letter".into(),
            Catcode::Other => "other_char".into(),
            _ => "character".into(),
        },
        tex_state::meaning::ResolvedMeaning::Static(Meaning::Undefined) => "undefined_cs".into(),
        tex_state::meaning::ResolvedMeaning::Static(Meaning::Relax) => "relax".into(),
        tex_state::meaning::ResolvedMeaning::Static(other) => format!("{other:?}"),
    }
}

fn diagnostic_command_token_for(
    state: &tex_state::Universe,
    spelling: TracedTokenWord,
    control_sequence: Option<tex_state::interner::Symbol>,
    meaning: tex_state::meaning::ResolvedMeaning,
) -> tex_state::diagnostic::DiagnosticToken {
    use tex_state::diagnostic::DiagnosticToken;
    if let Some(symbol) = control_sequence {
        return DiagnosticToken::ControlSequence(state.resolve(symbol).to_owned());
    }
    let token = spelling.semantic_token();
    if token.is_frozen_end_template() || token.is_frozen_endv() {
        return DiagnosticToken::ControlSequence("endtemplate".into());
    }
    if token.is_undefined_control_sequence() {
        return DiagnosticToken::ControlSequence("^^@".into());
    }
    if matches!(token, Token::Frozen(_)) {
        if matches!(meaning, tex_state::meaning::ResolvedMeaning::Static(Meaning::Relax)) {
            return DiagnosticToken::ControlSequence("relax".into());
        }
        if let tex_state::meaning::ResolvedMeaning::Static(m) = meaning
            && let Some(name) = state.primitive_name(m)
        {
            return DiagnosticToken::ControlSequence(name.into());
        }
        return state
            .frozen_primitive_name(token)
            .map_or(DiagnosticToken::FrozenOther, |name| {
                DiagnosticToken::FrozenPrimitive(name.to_owned())
            });
    }
    match token {
        Token::Char {
            ch,
            cat: Catcode::Active,
        } => DiagnosticToken::ControlSequence(ch.to_string()),
        Token::Char { ch, cat } => DiagnosticToken::Character {
            character: ch,
            catcode: cat,
        },
        Token::Cs(symbol) => DiagnosticToken::ControlSequence(state.resolve(symbol).to_owned()),
        Token::Param(slot) => DiagnosticToken::Parameter(slot),
        Token::Frozen(_) => DiagnosticToken::FrozenOther,
    }
}
