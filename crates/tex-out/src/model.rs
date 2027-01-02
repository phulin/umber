use crate::ContentHash;
pub use tex_arith::GlueSetRatio;
use tex_arith::Scaled;

/// Detached page data that has not yet crossed the validation boundary.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct UnvalidatedPageArtifact {
    pub job: JobInfo,
    pub fonts: Vec<FontResource>,
    pub counts: [i32; 10],
    pub root: PageNode,
    pub effects: Vec<PageEffect>,
    /// Fixed engine-positioned OpenType math painted over the legacy page tree.
    pub math_events: Vec<MathOutputEvent>,
}

/// A detached page artifact whose references and traversal budgets were validated.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PageArtifact(UnvalidatedPageArtifact);

impl PageArtifact {
    pub fn to_bytes(&self) -> Result<Vec<u8>, crate::SerializeError> {
        self.to_bytes_with_limits(crate::ArtifactCodecLimits::default())
    }

    pub fn to_bytes_with_limits(
        &self,
        limits: crate::ArtifactCodecLimits,
    ) -> Result<Vec<u8>, crate::SerializeError> {
        crate::binary::to_bytes(self, limits)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, crate::ParseError> {
        Self::from_bytes_with_limits(bytes, crate::ArtifactCodecLimits::default())
    }

    pub fn from_bytes_with_limits(
        bytes: &[u8],
        limits: crate::ArtifactCodecLimits,
    ) -> Result<Self, crate::ParseError> {
        crate::binary::from_bytes(bytes, limits)?
            .validate()
            .map_err(Into::into)
    }

    pub fn content_hash(&self) -> Result<ContentHash, crate::SerializeError> {
        Ok(ContentHash::for_domain(
            crate::ContentDomain::Artifact,
            &self.to_bytes()?,
        ))
    }

    /// Retargets one exact ordered page-effect occurrence.
    pub fn retarget_open_out_at(
        &mut self,
        index: usize,
        stream: u8,
        failed: &str,
        replacement: &str,
    ) -> bool {
        let Some(PageEffect::OpenOut {
            stream: candidate,
            path,
        }) = self.0.effects.get_mut(index)
        else {
            return false;
        };
        if *candidate != stream || path != failed {
            return false;
        }
        replacement.clone_into(path);
        true
    }

    /// Retargets one exact ordered PDF image-reference occurrence.
    pub fn retarget_pdf_image_at(&mut self, index: usize, failed: u32, replacement: u32) -> bool {
        let Some(PageEffect::PdfRefXImage { object, .. }) = self.0.effects.get_mut(index) else {
            return false;
        };
        if *object != failed {
            return false;
        }
        *object = replacement;
        true
    }

    #[cfg(test)]
    pub(crate) fn testing_mut(&mut self) -> &mut UnvalidatedPageArtifact {
        &mut self.0
    }
}

impl std::ops::Deref for PageArtifact {
    type Target = UnvalidatedPageArtifact;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

#[cfg(test)]
impl std::ops::DerefMut for PageArtifact {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl UnvalidatedPageArtifact {
    pub fn validate(self) -> Result<PageArtifact, ArtifactValidationError> {
        self.validate_with_limits(ArtifactValidationLimits::default())
    }

    pub fn validate_with_limits(
        self,
        limits: ArtifactValidationLimits,
    ) -> Result<PageArtifact, ArtifactValidationError> {
        validate_artifact(&self, limits)?;
        Ok(PageArtifact(self))
    }
}

/// Builder that cannot publish its fields without validation.
pub struct PageArtifactBuilder(UnvalidatedPageArtifact);

impl PageArtifactBuilder {
    #[must_use]
    pub fn new(artifact: UnvalidatedPageArtifact) -> Self {
        Self(artifact)
    }

    pub fn build(self) -> Result<PageArtifact, ArtifactValidationError> {
        self.0.validate()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ArtifactValidationLimits {
    pub max_nodes: usize,
    pub max_depth: usize,
    pub max_fonts: usize,
    pub max_effects: usize,
    pub max_math_events: usize,
}

impl Default for ArtifactValidationLimits {
    fn default() -> Self {
        Self {
            max_nodes: 1_000_000,
            max_depth: 4096,
            max_fonts: 65_536,
            max_effects: 1_000_000,
            max_math_events: 1_000_000,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ArtifactValidationError {
    RootNotBox,
    TooManyFonts { count: usize, limit: usize },
    TooManyEffects { count: usize, limit: usize },
    TooManyMathEvents { count: usize, limit: usize },
    TooManyNodes { count: usize, limit: usize },
    NestingTooDeep { depth: usize, limit: usize },
    DuplicateFont { font_id: u32 },
    EmptyFontName { font_id: u32 },
    InvalidFontSize { font_id: u32 },
    InvalidFontLayoutIdentity { font_id: u32 },
    MissingFont { font_id: u32 },
    MissingFontSource { font_id: u32, source_font_id: u32 },
    RealizedFontIdentityMismatch { font_id: u32, source_font_id: u32 },
    MissingEffect { effect_index: u32 },
    CharacterOutOfRange { ch: u32 },
    InvalidLigatureSourceLength { count: usize },
    InvalidTokenScalar { ch: u32 },
    InvalidStream { stream: u8 },
    InvalidMathEventSequence,
    DuplicateMathId { id: u32 },
    MissingMathFontInstance,
    InvalidMathCmapScalar { scalar: u32 },
    InvalidMathSsty { level: u8 },
    InvalidMathDimensions,
}

impl std::fmt::Display for ArtifactValidationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "invalid page artifact: {self:?}")
    }
}

impl std::error::Error for ArtifactValidationError {}

/// Job-level data captured at shipout for downstream output drivers.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct JobInfo {
    pub mag: i32,
    pub banner: String,
    pub h_offset: Scaled,
    pub v_offset: Scaled,
    /// Physical-page x origin applied by page-oriented drivers.
    pub page_origin_x: Scaled,
    /// Physical-page y origin applied by page-oriented drivers.
    pub page_origin_y: Scaled,
    /// Configured physical page width, or zero when the driver should derive it.
    pub page_width: Scaled,
    /// Configured physical page height, or zero when the driver should derive it.
    pub page_height: Scaled,
}

impl Default for JobInfo {
    fn default() -> Self {
        Self {
            mag: 1000,
            banner: DEFAULT_BANNER.to_owned(),
            h_offset: Scaled::from_raw(0),
            v_offset: Scaled::from_raw(0),
            page_origin_x: Scaled::from_raw(0),
            page_origin_y: Scaled::from_raw(0),
            page_width: Scaled::from_raw(0),
            page_height: Scaled::from_raw(0),
        }
    }
}

pub const DEFAULT_BANNER: &str = "  Umber DVI 1970.01.01:0000";

/// A font resource referenced by the page tree.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct FontResource {
    pub font_id: u32,
    pub name: String,
    pub tfm_content_hash: tex_fonts::FontContentHash,
    pub tfm_checksum: u32,
    pub design_size: Scaled,
    pub at_size: Scaled,
    pub layout_policy: tex_fonts::FontLayoutPolicy,
    pub mapping_fallback: Option<tex_fonts::FontMappingFallbackPolicy>,
    pub opentype: Option<OpenTypeFontResource>,
    pub semantic_identity: tex_fonts::RealizedFontIdentity,
    pub construction: FontResourceConstruction,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, serde::Serialize, serde::Deserialize)]
pub enum FontResourceConstruction {
    Loaded,
    Copied {
        source_font_id: u32,
        source_identity: tex_fonts::RealizedFontIdentity,
    },
    Letterspaced {
        source_font_id: u32,
        source_identity: tex_fonts::RealizedFontIdentity,
        amount: i16,
        no_ligatures: bool,
    },
    Expanded {
        source_font_id: u32,
        source_identity: tex_fonts::RealizedFontIdentity,
        ratio: i16,
    },
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct OpenTypeFontResource {
    pub program_identity: tex_fonts::FontProgramIdentity,
    pub object_identity: tex_fonts::FontObjectIdentity,
    pub instance_identity: tex_fonts::FontInstanceIdentity,
    pub container: tex_fonts::FontContainer,
    pub face_index: u32,
    pub variation: tex_fonts::VariationSelection,
    pub features: tex_fonts::FontFeaturePolicy,
    pub direction: tex_fonts::WritingDirection,
    pub script: Option<tex_fonts::OpenTypeTag>,
    pub language: Option<tex_fonts::FontLanguage>,
    pub encoding_map_version: Option<u8>,
    pub encoding_map_identity: Option<[u8; 8]>,
    pub fontdimen_synthesis_version: Option<u8>,
}

/// Ordered, fixed-position output emitted by the OpenType MATH layout path.
///
/// Coordinates are page-relative TeX scaled points. The stream is deliberately
/// detached from the legacy node tree so DVI replay remains unchanged.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum MathOutputEvent {
    Start(MathStart),
    Glyph(MathGlyph),
    Rule(MathRule),
    End,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MathStart {
    pub id: u32,
    pub x: Scaled,
    pub baseline: Scaled,
    pub width: Scaled,
    pub height: Scaled,
    pub depth: Scaled,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MathGlyph {
    pub font_instance: tex_fonts::FontInstanceIdentity,
    pub glyph_id: u16,
    pub selection: MathGlyphSelection,
    /// OpenType `ssty` feature value: zero for text style, one or two for scripts.
    pub ssty: u8,
    pub x: Scaled,
    pub baseline: Scaled,
    pub width: Scaled,
    pub height: Scaled,
    pub depth: Scaled,
}

/// How a selected glyph can be reproduced by the HTML renderer.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum MathGlyphSelection {
    /// The selected glyph is reproducible by shaping this Unicode scalar with
    /// the recorded `ssty` value in the retained font instance.
    Cmap { scalar: u32 },
    /// The selected glyph has no reproducible cmap route and requires its
    /// validated glyph-id outline from the retained font resource.
    OutlineFallback,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MathRule {
    pub x: Scaled,
    pub y: Scaled,
    pub width: Scaled,
    pub height: Scaled,
}

/// A driver-facing shipped node.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum PageNode {
    Char {
        font_id: u32,
        ch: u32,
        width: Scaled,
    },
    Lig {
        font_id: u32,
        ch: u32,
        /// Complete source-code provenance consumed to form this glyph.
        source: Vec<u32>,
        width: Scaled,
    },
    Kern {
        amount: Scaled,
        kind: KernKind,
    },
    /// pdfTeX character protrusion with detached contributing-glyph identity.
    MarginKern {
        amount: Scaled,
        side: MarginKernSide,
        font_id: u32,
        ch: u8,
    },
    Glue {
        spec: GlueSpec,
        kind: GlueKind,
        leader: Option<LeaderPayload>,
    },
    Penalty(i32),
    Rule {
        width: Option<Scaled>,
        height: Option<Scaled>,
        depth: Option<Scaled>,
    },
    HList(BoxNode),
    VList(BoxNode),
    Disc {
        kind: DiscKind,
        pre: Vec<PageNode>,
        post: Vec<PageNode>,
        replace: Vec<PageNode>,
    },
    Mark {
        class: u16,
        tokens: Vec<PageToken>,
    },
    Insert {
        class: u16,
        content: Vec<PageNode>,
    },
    WhatsitAnchor {
        effect_index: u32,
    },
    MathOn(Scaled),
    MathOff(Scaled),
    Adjust(Vec<PageNode>),
}

impl Drop for PageNode {
    fn drop(&mut self) {
        let mut pending = Vec::new();
        let drain = |node: &mut PageNode, pending: &mut Vec<PageNode>| match node {
            PageNode::HList(b) | PageNode::VList(b) => pending.append(&mut b.children),
            PageNode::Glue {
                leader: Some(LeaderPayload::HList(b) | LeaderPayload::VList(b)),
                ..
            } => pending.append(&mut b.children),
            PageNode::Disc {
                pre, post, replace, ..
            } => {
                pending.append(pre);
                pending.append(post);
                pending.append(replace);
            }
            PageNode::Insert { content, .. } | PageNode::Adjust(content) => {
                pending.append(content);
            }
            _ => {}
        };
        drain(self, &mut pending);
        while let Some(mut node) = pending.pop() {
            drain(&mut node, &mut pending);
        }
    }
}

/// A shipped hlist/vlist payload.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct BoxNode {
    pub width: Scaled,
    pub height: Scaled,
    pub depth: Scaled,
    /// TeX.web `shift_amount`: positive moves down in an hlist and right in a vlist.
    pub shift: Scaled,
    pub glue_set: GlueSetRatio,
    pub glue_sign: GlueSign,
    pub glue_order: GlueOrder,
    pub children: Vec<PageNode>,
}

/// A concrete glue specification, lowered out of the live glue store.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct GlueSpec {
    pub width: Scaled,
    pub stretch: Scaled,
    pub stretch_order: GlueOrder,
    pub shrink: Scaled,
    pub shrink_order: GlueOrder,
}

/// Repeated material attached to a leader glue node.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum LeaderPayload {
    HList(BoxNode),
    VList(BoxNode),
    Rule {
        width: Option<Scaled>,
        height: Option<Scaled>,
        depth: Option<Scaled>,
    },
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum GlueOrder {
    Normal,
    Fil,
    Fill,
    Filll,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum GlueSign {
    Normal,
    Stretching,
    Shrinking,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum KernKind {
    Explicit,
    Font,
    Auto,
    Accent,
    LeftMargin,
    RightMargin,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum MarginKernSide {
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum GlueKind {
    Normal,
    BaselineSkip,
    LineSkip,
    LeftSkip,
    RightSkip,
    ParFillSkip,
    Leaders,
    Cleaders,
    Xleaders,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum DiscKind {
    Discretionary,
    ExplicitHyphen,
    AutomaticHyphen,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum PageToken {
    Char { ch: u32, cat: TokenCatcode },
    ControlSequence(String),
    ActiveControlSequence(u32),
    Param(u8),
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum TokenCatcode {
    Escape,
    BeginGroup,
    EndGroup,
    MathShift,
    AlignmentTab,
    EndLine,
    Parameter,
    Superscript,
    Subscript,
    Ignored,
    Space,
    Letter,
    Other,
    Active,
    Comment,
    Invalid,
}

/// One committed side-effect payload associated with the page.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum PageEffect {
    OpenOut {
        stream: u8,
        path: String,
    },
    CloseOut {
        stream: u8,
    },
    Write {
        sink: EffectSink,
        text: String,
    },
    Special {
        class: String,
        payload: Vec<u8>,
    },
    PdfAccessibility(PdfAccessibilityEffect),
    PdfAnnotation(PdfAnnotationEffect),
    PdfLiteral {
        mode: PdfLiteralMode,
        payload: Vec<u8>,
    },
    PdfSetMatrix {
        payload: Vec<u8>,
    },
    PdfSave,
    PdfRestore,
    PdfColorStack {
        mode: PdfLiteralMode,
        payload: Vec<u8>,
        page_start: bool,
    },
    PdfSavePosition,
    PdfSnapState {
        x: Scaled,
        y: Scaled,
    },
    PdfSnapRefPoint,
    PdfSnapY {
        spec: GlueSpec,
    },
    PdfSnapYComp {
        ratio: u16,
    },
    PdfRefXForm {
        object: u32,
        width: Scaled,
        height: Scaled,
        depth: Scaled,
    },
    PdfRefXImage {
        object: u32,
        width: Scaled,
        height: Scaled,
        depth: Scaled,
    },
    PdfDestination(PdfDestinationEffect),
    PdfThread(PdfThreadEffect),
    PdfStartThread(PdfThreadEffect),
    PdfEndThread,
}

/// Ordered PDF-only accessibility control retained at its shipped position.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum PdfAccessibilityEffect {
    InterwordSpaceOn,
    InterwordSpaceOff,
    FakeSpace,
}

/// Ordered typed annotation/link marker retained at its shipped position.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum PdfAnnotationEffect {
    Annotation { object: u32 },
    LinkStart { object: u32 },
    LinkEnd { object: u32 },
    RunningLink(bool),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum PdfLiteralMode {
    Origin,
    Page,
    Direct,
}

/// A destination marker whose final page coordinates are resolved by traversal.
#[derive(Clone, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PdfDestinationEffect {
    pub object: u32,
    pub identifier: PdfDestinationIdentifier,
    pub structure: Option<u32>,
    pub kind: PdfDestinationKind,
    pub margin: Scaled,
}

/// A one-shot bead or the first bead of a running article thread.
#[derive(Clone, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PdfThreadEffect {
    pub thread_object: u32,
    pub bead_object: u32,
    pub rectangle_object: u32,
    pub identifier: PdfDestinationIdentifier,
    pub width: Option<Scaled>,
    pub height: Option<Scaled>,
    pub depth: Option<Scaled>,
    pub attributes: Vec<u8>,
    pub margin: Scaled,
}

#[derive(
    Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, serde::Serialize, serde::Deserialize,
)]
pub enum PdfDestinationIdentifier {
    Name(Vec<u8>),
    Number(u32),
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum PdfDestinationKind {
    Xyz {
        zoom: Option<i32>,
    },
    FitBoundingBoxHorizontal,
    FitBoundingBoxVertical,
    FitBoundingBox,
    FitHorizontal,
    FitVertical,
    FitRectangle {
        width: Option<Scaled>,
        height: Option<Scaled>,
        depth: Option<Scaled>,
    },
    Fit,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum EffectSink {
    Terminal,
    Log,
    TerminalAndLog,
    Stream(u8),
}

fn validate_artifact(
    artifact: &UnvalidatedPageArtifact,
    limits: ArtifactValidationLimits,
) -> Result<(), ArtifactValidationError> {
    if !matches!(artifact.root, PageNode::HList(_) | PageNode::VList(_)) {
        return Err(ArtifactValidationError::RootNotBox);
    }
    if artifact.fonts.len() > limits.max_fonts {
        return Err(ArtifactValidationError::TooManyFonts {
            count: artifact.fonts.len(),
            limit: limits.max_fonts,
        });
    }
    if artifact.effects.len() > limits.max_effects {
        return Err(ArtifactValidationError::TooManyEffects {
            count: artifact.effects.len(),
            limit: limits.max_effects,
        });
    }
    if artifact.math_events.len() > limits.max_math_events {
        return Err(ArtifactValidationError::TooManyMathEvents {
            count: artifact.math_events.len(),
            limit: limits.max_math_events,
        });
    }

    let mut font_ids = std::collections::BTreeMap::new();
    let mut font_identities = std::collections::BTreeMap::new();
    for font in &artifact.fonts {
        if font_ids
            .insert(font.font_id, font.opentype.is_some())
            .is_some()
        {
            return Err(ArtifactValidationError::DuplicateFont {
                font_id: font.font_id,
            });
        }
        if font.name.is_empty() {
            return Err(ArtifactValidationError::EmptyFontName {
                font_id: font.font_id,
            });
        }
        if font.design_size.raw() <= 0 || font.at_size.raw() <= 0 {
            return Err(ArtifactValidationError::InvalidFontSize {
                font_id: font.font_id,
            });
        }
        let mapped_parts = font
            .opentype
            .as_ref()
            .map_or((false, false, false), |opentype| {
                (
                    opentype.encoding_map_version.is_some(),
                    opentype.encoding_map_identity.is_some(),
                    opentype.fontdimen_synthesis_version.is_some(),
                )
            });
        let mapped_complete = mapped_parts == (true, true, true);
        let mapped_absent = mapped_parts == (false, false, false);
        if (!mapped_complete && !mapped_absent)
            || (mapped_complete
                && font.layout_policy != tex_fonts::FontLayoutPolicy::OpenTypePreferred)
            || (font.mapping_fallback.is_some()
                && (font.layout_policy != tex_fonts::FontLayoutPolicy::OpenTypePreferred
                    || font.opentype.is_some()))
        {
            return Err(ArtifactValidationError::InvalidFontLayoutIdentity {
                font_id: font.font_id,
            });
        }
        font_identities.insert(font.font_id, font.semantic_identity);
    }
    validate_math_events(artifact)?;
    for font in &artifact.fonts {
        let source = match font.construction {
            FontResourceConstruction::Loaded => None,
            FontResourceConstruction::Copied {
                source_font_id,
                source_identity,
            }
            | FontResourceConstruction::Letterspaced {
                source_font_id,
                source_identity,
                ..
            }
            | FontResourceConstruction::Expanded {
                source_font_id,
                source_identity,
                ..
            } => Some((source_font_id, source_identity)),
        };
        if let Some((source_font_id, source_identity)) = source {
            let Some(actual) = font_identities.get(&source_font_id) else {
                return Err(ArtifactValidationError::MissingFontSource {
                    font_id: font.font_id,
                    source_font_id,
                });
            };
            if *actual != source_identity {
                return Err(ArtifactValidationError::RealizedFontIdentityMismatch {
                    font_id: font.font_id,
                    source_font_id,
                });
            }
        }
    }
    for effect in &artifact.effects {
        let stream = match effect {
            PageEffect::OpenOut { stream, .. } | PageEffect::CloseOut { stream } => Some(*stream),
            PageEffect::Write {
                sink: EffectSink::Stream(stream),
                ..
            } => Some(*stream),
            PageEffect::Write { .. }
            | PageEffect::Special { .. }
            | PageEffect::PdfAccessibility(_) => None,
            PageEffect::PdfAnnotation(_)
            | PageEffect::PdfLiteral { .. }
            | PageEffect::PdfSetMatrix { .. }
            | PageEffect::PdfSave
            | PageEffect::PdfRestore => None,
            PageEffect::PdfColorStack { .. } => None,
            PageEffect::PdfSavePosition
            | PageEffect::PdfSnapState { .. }
            | PageEffect::PdfSnapRefPoint
            | PageEffect::PdfSnapY { .. }
            | PageEffect::PdfSnapYComp { .. } => None,
            PageEffect::PdfRefXForm { .. }
            | PageEffect::PdfRefXImage { .. }
            | PageEffect::PdfDestination(_) => None,
            PageEffect::PdfThread(_) | PageEffect::PdfStartThread(_) | PageEffect::PdfEndThread => {
                None
            }
        };
        if stream.is_some_and(|stream| stream >= 16) {
            return Err(ArtifactValidationError::InvalidStream {
                stream: stream.expect("checked Some"),
            });
        }
    }

    let mut count = 0usize;
    for event in crate::node_cursor::ArtifactNodeCursor::for_validation(&artifact.root) {
        let crate::node_cursor::ArtifactNodeEvent::Node { node, depth } = event else {
            continue;
        };
        count = count
            .checked_add(1)
            .expect("an addressable artifact cannot contain usize::MAX nodes");
        if count > limits.max_nodes {
            return Err(ArtifactValidationError::TooManyNodes {
                count,
                limit: limits.max_nodes,
            });
        }
        if depth > limits.max_depth {
            return Err(ArtifactValidationError::NestingTooDeep {
                depth,
                limit: limits.max_depth,
            });
        }
        match node {
            PageNode::Char { font_id, ch, .. } => {
                validate_font_and_char(&font_ids, *font_id, *ch)?;
            }
            PageNode::Lig {
                font_id,
                ch,
                source,
                ..
            } => {
                validate_font_and_char(&font_ids, *font_id, *ch)?;
                if source.is_empty() || source.len() > 63 {
                    return Err(ArtifactValidationError::InvalidLigatureSourceLength {
                        count: source.len(),
                    });
                }
                for source in source {
                    let allows_unicode = font_ids.get(font_id).copied().unwrap_or(false);
                    validate_character(*source, allows_unicode)?;
                }
            }
            PageNode::MarginKern { font_id, ch, .. } => {
                validate_font_and_char(&font_ids, *font_id, u32::from(*ch))?;
            }
            PageNode::HList(_) | PageNode::VList(_) | PageNode::Disc { .. } => {}
            PageNode::Insert { .. } | PageNode::Adjust(_) => {}
            PageNode::WhatsitAnchor { effect_index } => {
                let index = usize::try_from(*effect_index).unwrap_or(usize::MAX);
                if index >= artifact.effects.len() {
                    return Err(ArtifactValidationError::MissingEffect {
                        effect_index: *effect_index,
                    });
                }
            }
            PageNode::Mark { tokens, .. } => {
                for token in tokens {
                    match token {
                        PageToken::Char { ch, .. } | PageToken::ActiveControlSequence(ch)
                            if char::from_u32(*ch).is_none() =>
                        {
                            return Err(ArtifactValidationError::InvalidTokenScalar { ch: *ch });
                        }
                        PageToken::Param(slot) if !(1..=9).contains(slot) => {
                            return Err(ArtifactValidationError::InvalidTokenScalar {
                                ch: u32::from(*slot),
                            });
                        }
                        _ => {}
                    }
                }
            }
            PageNode::Kern { .. }
            | PageNode::Penalty(_)
            | PageNode::Rule { .. }
            | PageNode::Glue { .. }
            | PageNode::MathOn(_)
            | PageNode::MathOff(_) => {}
        }
    }
    Ok(())
}

fn validate_math_events(artifact: &UnvalidatedPageArtifact) -> Result<(), ArtifactValidationError> {
    let instances = artifact
        .fonts
        .iter()
        .filter_map(|font| font.opentype.as_ref().map(|font| font.instance_identity))
        .collect::<std::collections::BTreeSet<_>>();
    let mut ids = std::collections::BTreeSet::new();
    let mut active = false;
    for event in &artifact.math_events {
        match event {
            MathOutputEvent::Start(start) => {
                if active {
                    return Err(ArtifactValidationError::InvalidMathEventSequence);
                }
                if !ids.insert(start.id) {
                    return Err(ArtifactValidationError::DuplicateMathId { id: start.id });
                }
                if [start.width, start.height, start.depth]
                    .into_iter()
                    .any(|value| value.raw() < 0)
                {
                    return Err(ArtifactValidationError::InvalidMathDimensions);
                }
                active = true;
            }
            MathOutputEvent::Glyph(glyph) => {
                if !active {
                    return Err(ArtifactValidationError::InvalidMathEventSequence);
                }
                if !instances.contains(&glyph.font_instance) {
                    return Err(ArtifactValidationError::MissingMathFontInstance);
                }
                if glyph.ssty > 2 {
                    return Err(ArtifactValidationError::InvalidMathSsty { level: glyph.ssty });
                }
                if let MathGlyphSelection::Cmap { scalar } = glyph.selection
                    && char::from_u32(scalar).is_none()
                {
                    return Err(ArtifactValidationError::InvalidMathCmapScalar { scalar });
                }
                if [glyph.width, glyph.height, glyph.depth]
                    .into_iter()
                    .any(|value| value.raw() < 0)
                {
                    return Err(ArtifactValidationError::InvalidMathDimensions);
                }
            }
            MathOutputEvent::Rule(rule) => {
                if !active {
                    return Err(ArtifactValidationError::InvalidMathEventSequence);
                }
                if rule.width.raw() <= 0 || rule.height.raw() <= 0 {
                    return Err(ArtifactValidationError::InvalidMathDimensions);
                }
            }
            MathOutputEvent::End => {
                if !active {
                    return Err(ArtifactValidationError::InvalidMathEventSequence);
                }
                active = false;
            }
        }
    }
    if active {
        return Err(ArtifactValidationError::InvalidMathEventSequence);
    }
    Ok(())
}

fn validate_font_and_char(
    fonts: &std::collections::BTreeMap<u32, bool>,
    font_id: u32,
    ch: u32,
) -> Result<(), ArtifactValidationError> {
    let Some(allows_unicode) = fonts.get(&font_id).copied() else {
        return Err(ArtifactValidationError::MissingFont { font_id });
    };
    validate_character(ch, allows_unicode)
}

fn validate_character(ch: u32, allows_unicode: bool) -> Result<(), ArtifactValidationError> {
    if (!allows_unicode && ch > u8::MAX.into()) || char::from_u32(ch).is_none() {
        return Err(ArtifactValidationError::CharacterOutOfRange { ch });
    }
    Ok(())
}
