//! Private typed scanner family.

mod expression;
mod font;
mod hyphenation;
mod restricted;
mod scalar;
mod structured;
mod token_list;

pub(crate) use expression::ExpressionFrame;
pub use hyphenation::HyphenationDataKind;
pub use restricted::RestrictedIntegerClass;
pub use scalar::{InternalValue, ScannedScalar};
pub use structured::{
    AlignmentCellOpening, EquationNumberSide, ExpandedWriteText, FileNameComponents,
    FontLoadRequest, FontSizeRecovery, GeneratedFontKind, ImmediateExtension, InputStreamRequest,
    MathDelimiterBoundary, MathDelimiterBoundaryKind, MathFamilySize, MathFieldBody,
    MathFieldEpisode, MathLimitKind, MathRequest, MathScriptKind, MathStyleKind, MathTextFieldKind,
    PdfActionDestination, PdfActionIdentifier, PdfActionSpec, PdfActionTarget,
    PdfAnnotationRequest, PdfColorStackActionRequest, PdfDestinationRequest, PdfFormRequest,
    PdfGraphicsRequest, PdfImagePageBox, PdfImagePageSelection, PdfImageRequest,
    PdfNavigationRequest, PdfObjectRequest, PdfOutlineRequest, PdfStartLinkRequest,
    PdfThreadRequest, ScannedAccent, ScannedAccentBase, ScannedBoxConstruction, ScannedBoxKind,
    ScannedBoxShift, ScannedBoxShiftPayload, ScannedDiscretionaryOpening, ScannedFileName,
    ScannedInsertConstruction, ScannedLeaderPayload, ScannedMathCharacter, ScannedMathDelimiter,
    ScannedMathFraction, ScannedMathMuMaterial, ScannedMathScript, ScannedPackingSpec,
    ScannedSetBoxPath, StructuredProvenance, WriteStreamSelector,
};
