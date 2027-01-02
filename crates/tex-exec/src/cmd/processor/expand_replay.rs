//! Expansion-result construction and replay installation.

use tex_state::env::banks::IntParam;
use tex_state::token::{OriginId, Token, TracedTokenWord};

use crate::cmd::input::{PackedTokenSpanHandle, ReplayTrace, RetirementBehavior, TokenBehavior};

use super::CommandProcessor;

impl CommandProcessor<'_> {
    pub(super) fn token_words_string_text(&mut self, words: &[TracedTokenWord]) -> String {
        let mut text = String::new();
        let _ = self.state.int_param(IntParam::ESCAPE_CHAR);
        for word in words {
            self.state
                .append_token_string_text(word.semantic_token(), &mut text);
        }
        text
    }

    pub(super) fn token_words_bytes(&mut self, words: &[TracedTokenWord]) -> Vec<u8> {
        self.token_words_string_text(words)
            .chars()
            .map(|ch| {
                u8::try_from(u32::from(ch))
                    .expect("pdfTeX profile expanded strings contain only byte characters")
            })
            .collect()
    }

    pub(super) fn token_word_slice_bytes(
        &mut self,
        words: &[tex_state::token::TokenWord],
    ) -> Vec<u8> {
        let mut text = String::new();
        let _ = self.state.int_param(IntParam::ESCAPE_CHAR);
        for word in words {
            self.state
                .append_token_string_text(word.semantic_token(), &mut text);
        }
        text.chars()
            .map(|ch| {
                u8::try_from(u32::from(ch))
                    .expect("pdfTeX profile expanded strings contain only byte characters")
            })
            .collect()
    }

    /// Installs TeX82 §470 `conv_toks` output as an inserted recovery level.
    ///
    /// Conversion output is not an ordinary token-list replay: §470 ends with
    /// `ins_list(link(temp_head))`, so it carries §307's `inserted` token type.
    /// Keeping that identity on the live input frame makes both retirement and
    /// detached observation follow the actual input transition, rather than
    /// asking a trace adapter to recognize rendered text later.
    pub(super) fn push_rendered_text(&mut self, text: &str, parent: OriginId) {
        self.push_rendered_tokens(
            text.chars().map(|ch| Token::Char {
                ch,
                cat: if ch == ' ' {
                    tex_state::token::Catcode::Space
                } else {
                    tex_state::token::Catcode::Other
                },
            }),
            parent,
        );
    }

    pub(super) fn push_rendered_tokens(
        &mut self,
        tokens: impl IntoIterator<Item = Token>,
        parent: OriginId,
    ) {
        let mut tokens = tokens.into_iter();
        let first = tokens.next();
        let payload = PackedTokenSpanHandle::transient(
            first
                .into_iter()
                .chain(tokens)
                .map(|token| TracedTokenWord::pack(token, parent)),
        );
        self.insert_expansion_list(payload, first);
    }

    /// Performs TeX82 §323's `ins_list` for one expansion result.
    ///
    /// Every expansion that hands tokens back to the scanner -- §467's
    /// `ins_the_toks` and §470's `conv_toks` -- reaches the input stack through
    /// this one macro, so they share one installation here rather than each
    /// choosing its own token type. `first` is the inserted list's leading
    /// token: §323's trace seam reports the current token of the level it just
    /// pushed, and an empty inserted list has none to report.
    pub(crate) fn insert_expansion_list<P: crate::cmd::input::PackedTokenSpanSource>(
        &mut self,
        payload: P,
        _first: Option<Token>,
    ) {
        self.invalidate_delivery_freshness();
        let _ = self.command.push_token_level(
            payload,
            TokenBehavior::Recovery,
            RetirementBehavior::Pop,
            ReplayTrace::Inserted,
        );
    }
}
