//! Checkpointed annotation and logical-link records.

use super::PdfActionSpec;
use crate::durable_arena::TokenListId;
use crate::scaled::Scaled;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct PdfAnnotationDimensions {
    pub width: Option<Scaled>,
    pub height: Option<Scaled>,
    pub depth: Option<Scaled>,
}

impl PdfAnnotationDimensions {
    pub const RUNNING: Self = Self {
        width: None,
        height: None,
        depth: None,
    };
}

#[derive(Debug, Eq, Hash, PartialEq)]
pub struct PdfAnnotationData {
    pub dimensions: PdfAnnotationDimensions,
    pub entries: TokenListId,
}

impl Clone for PdfAnnotationData {
    fn clone(&self) -> Self {
        Self {
            dimensions: self.dimensions,
            entries: self.entries.clone(),
        }
    }
}

#[derive(Debug, Eq, Hash, PartialEq)]
pub struct PdfAnnotationRecord {
    object: u32,
    data: Option<PdfAnnotationData>,
}

impl Clone for PdfAnnotationRecord {
    fn clone(&self) -> Self {
        Self {
            object: self.object,
            data: self.data.clone(),
        }
    }
}

impl PdfAnnotationRecord {
    pub(super) const fn reserved(object: u32) -> Self {
        Self { object, data: None }
    }
    #[must_use]
    pub const fn object(&self) -> u32 {
        self.object
    }
    #[must_use]
    pub fn data(&self) -> Option<PdfAnnotationData> {
        self.data.clone()
    }
    pub(super) fn initialize(&mut self, data: PdfAnnotationData) -> Result<(), ()> {
        if self.data.is_some() {
            return Err(());
        }
        self.data = Some(data);
        Ok(())
    }
}

#[derive(Debug, Eq, Hash, PartialEq)]
pub struct PdfLinkRecord {
    object: u32,
    dimensions: PdfAnnotationDimensions,
    attributes: TokenListId,
    action: PdfActionSpec,
}

impl Clone for PdfLinkRecord {
    fn clone(&self) -> Self {
        Self {
            object: self.object,
            dimensions: self.dimensions,
            attributes: self.attributes.clone(),
            action: self.action.clone(),
        }
    }
}

#[derive(Debug, Eq, Hash, PartialEq)]
pub struct PdfOpenLink {
    pub record: PdfLinkRecord,
    pub nesting_depth: u32,
}

impl Clone for PdfOpenLink {
    fn clone(&self) -> Self {
        Self {
            record: self.record.clone(),
            nesting_depth: self.nesting_depth,
        }
    }
}

impl PdfLinkRecord {
    pub(super) const fn new(
        object: u32,
        dimensions: PdfAnnotationDimensions,
        attributes: TokenListId,
        action: PdfActionSpec,
    ) -> Self {
        Self {
            object,
            dimensions,
            attributes,
            action,
        }
    }
    #[must_use]
    pub const fn object(&self) -> u32 {
        self.object
    }
    #[must_use]
    pub const fn dimensions(&self) -> PdfAnnotationDimensions {
        self.dimensions
    }
    #[must_use]
    pub fn attributes(&self) -> TokenListId {
        self.attributes.clone()
    }
    #[must_use]
    pub fn action(&self) -> PdfActionSpec {
        self.action.clone()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PdfAnnotationInitializeError(pub u32);

impl core::fmt::Display for PdfAnnotationInitializeError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(formatter, "PDF annotation object {} is unavailable", self.0)
    }
}

impl std::error::Error for PdfAnnotationInitializeError {}
