//! Pure-kernel adapter over one already-admitted execution borrow.

use tex_fonts::metrics::ExtensibleRecipe;
use tex_fonts::{CharMetrics, LigKernChar, LigKernCommand, MathMetricsSource};
use tex_state::Universe;
use tex_state::env::banks::{DimenParam, GlueParam, IntParam};
use tex_state::font::{FontExpansion, PdfFontCode};
use tex_state::glue::GlueSpec;
use tex_state::ids::FontId;
use tex_state::math::MathFontSize;
use tex_state::scaled::Scaled;
use tex_typeset::TypesetState;
use tex_typeset::expansion::FontExpansionSpec;
use tex_typeset::math::{MathParamState, MathTypesetState};

/// Immutable pure-typesetting view over the episode's admitted state.
pub(crate) struct TypesetContext<'a> {
    state: &'a Universe,
}

impl<'a> TypesetContext<'a> {
    pub(crate) const fn new(state: &'a Universe) -> Self {
        Self { state }
    }
}

impl TypesetState for TypesetContext<'_> {
    fn font_char_metrics(&self, font: FontId, code: u8) -> Option<CharMetrics> {
        self.state.fonts().get(font).metrics().character(code)
    }

    fn font_character_metrics(&self, font: FontId, character: char) -> Option<CharMetrics> {
        self.state.fonts().get(font).character_metrics(character)
    }

    fn font_uses_tfm_metrics(&self, font: FontId) -> bool {
        self.state.fonts().get(font).uses_tfm_metrics()
    }

    fn font_widths(&self, font: FontId) -> &[Scaled; 256] {
        self.state.fonts().get(font).metrics().widths()
    }

    fn font_characters(&self, font: FontId) -> &[Option<CharMetrics>] {
        self.state.fonts().get(font).metrics().characters()
    }

    fn font_parameter_value(&self, font: FontId, number: u32) -> Scaled {
        self.state.font_parameter(font, number)
    }

    fn pdf_font_code(&self, table: PdfFontCode, font: FontId, code: u8) -> i32 {
        self.state.pdf_font_code(table, font, code)
    }

    fn font_kern(&self, font: FontId, left: u8, right: u8) -> Option<Scaled> {
        match self.state.font_lig_kern_command(
            font,
            LigKernChar::Char(left),
            LigKernChar::Char(right),
        ) {
            Some(LigKernCommand::Kern(amount)) => Some(amount),
            _ => None,
        }
    }

    fn font_expansion_spec(&self, font: FontId) -> Option<FontExpansionSpec> {
        let FontExpansion {
            stretch,
            shrink,
            step,
            auto_expand,
        } = self.state.fonts().expansion(font)?;
        Some(
            FontExpansionSpec::new(
                i32::from(stretch),
                i32::from(shrink),
                i32::from(step),
                auto_expand,
            )
            .expect("live font expansion settings are validated"),
        )
    }
}

impl MathTypesetState for TypesetContext<'_> {
    fn math_family_font(&self, size: MathFontSize, family: u8) -> FontId {
        self.state.math_family_font(size, family)
    }

    fn font_parameter(&self, font: FontId, number: u16) -> Scaled {
        self.state.classic_math_parameter(font, number)
    }

    fn font_next_larger(&self, font: FontId, code: u8) -> Option<u8> {
        self.state.fonts().get(font).metrics().next_larger(code)
    }

    fn font_extensible_recipe(&self, font: FontId, code: u8) -> Option<ExtensibleRecipe> {
        self.state.font_extensible_recipe(font, code)
    }

    fn lig_kern_command(
        &self,
        font: FontId,
        left: LigKernChar,
        right: LigKernChar,
    ) -> Option<LigKernCommand> {
        self.state.font_lig_kern_command(font, left, right)
    }

    fn font_skew_char(&self, font: FontId) -> i32 {
        self.state.font_skew_char(font)
    }

    fn classic_math_char_metrics(&self, font: FontId, code: u8) -> Option<CharMetrics> {
        self.state.fonts().get(font).metrics().character(code)
    }

    fn math_metrics_source(&self, font: FontId) -> MathMetricsSource<'_> {
        self.state.fonts().get(font).math_metrics_source()
    }
}

impl MathParamState for TypesetContext<'_> {
    fn int_param(&self, parameter: IntParam) -> i32 {
        self.state.int_param(parameter)
    }

    fn dimen_param(&self, parameter: DimenParam) -> Scaled {
        self.state.dimen_param(parameter)
    }

    fn glue_param(&self, parameter: GlueParam) -> GlueSpec {
        self.state
            .glue_param(parameter)
            .map(|id| self.state.glue(id))
            .unwrap_or(GlueSpec::ZERO)
    }
}
