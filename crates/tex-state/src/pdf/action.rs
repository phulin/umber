//! Generation-typed PDF action specifications.

use crate::durable_arena::TokenListId;
use crate::state_hash::{StateHashFragment, StateHasher};

const PDF_ACTION_DOMAIN: u64 = 0x7064_665f_6163_746e;

#[derive(Debug, Eq, Hash, PartialEq)]
pub enum PdfActionIdentifier {
    Name(TokenListId),
    Number(u32),
    Raw(TokenListId),
}

impl Clone for PdfActionIdentifier {
    fn clone(&self) -> Self {
        match self {
            Self::Name(tokens) => Self::Name(tokens.clone()),
            Self::Number(number) => Self::Number(*number),
            Self::Raw(tokens) => Self::Raw(tokens.clone()),
        }
    }
}

#[derive(Debug, Eq, Hash, PartialEq)]
pub enum PdfActionTarget {
    Page { number: u32, view: TokenListId },
    Destination(PdfActionIdentifier),
}

impl Clone for PdfActionTarget {
    fn clone(&self) -> Self {
        match self {
            Self::Page { number, view } => Self::Page {
                number: *number,
                view: view.clone(),
            },
            Self::Destination(identifier) => Self::Destination(identifier.clone()),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum PdfActionWindow {
    Unspecified,
    New,
    Same,
}

#[derive(Debug, Eq, Hash, PartialEq)]
pub struct PdfActionDestination {
    pub file: Option<TokenListId>,
    pub structure: Option<PdfActionIdentifier>,
    pub target: PdfActionTarget,
    pub window: PdfActionWindow,
}

impl Clone for PdfActionDestination {
    fn clone(&self) -> Self {
        Self {
            file: self.file.clone(),
            structure: self.structure.clone(),
            target: self.target.clone(),
            window: self.window,
        }
    }
}

#[derive(Debug, Eq, Hash, PartialEq)]
pub enum PdfActionSpec {
    User(TokenListId),
    GoTo(PdfActionDestination),
    Thread(PdfActionDestination),
}

impl Clone for PdfActionSpec {
    fn clone(&self) -> Self {
        match self {
            Self::User(tokens) => Self::User(tokens.clone()),
            Self::GoTo(destination) => Self::GoTo(destination.clone()),
            Self::Thread(destination) => Self::Thread(destination.clone()),
        }
    }
}

impl PdfActionSpec {
    #[must_use]
    pub(crate) fn needs_target_object(&self) -> bool {
        matches!(
            self,
            Self::GoTo(PdfActionDestination { file: None, .. })
                | Self::Thread(PdfActionDestination { file: None, .. })
        )
    }

    #[must_use]
    pub(crate) fn needs_structure_object(&self) -> bool {
        matches!(
            self,
            Self::GoTo(PdfActionDestination {
                file: None,
                structure: Some(_),
                ..
            })
        )
    }

    pub(crate) fn fingerprint(
        &self,
        mut semantic_id: impl FnMut(TokenListId) -> StateHashFragment,
    ) -> StateHashFragment {
        let mut hasher = StateHasher::new(PDF_ACTION_DOMAIN);
        match self {
            Self::User(tokens) => {
                hasher.u8(0);
                hash_tokens(tokens.clone(), &mut hasher, &mut semantic_id);
            }
            Self::GoTo(action) => {
                hasher.u8(1);
                hash_destination(action, &mut hasher, &mut semantic_id);
            }
            Self::Thread(action) => {
                hasher.u8(2);
                hash_destination(action, &mut hasher, &mut semantic_id);
            }
        }
        hasher.finish_fragment()
    }
}

fn hash_destination(
    action: &PdfActionDestination,
    hasher: &mut StateHasher,
    semantic_id: &mut impl FnMut(TokenListId) -> StateHashFragment,
) {
    hasher.bool(action.file.is_some());
    if let Some(tokens) = &action.file {
        hash_tokens(tokens.clone(), hasher, semantic_id);
    }
    hasher.bool(action.structure.is_some());
    if let Some(identifier) = &action.structure {
        hash_identifier(identifier.clone(), hasher, semantic_id);
    }
    match &action.target {
        PdfActionTarget::Page { number, view } => {
            hasher.u8(0);
            hasher.u32(*number);
            hash_tokens(view.clone(), hasher, semantic_id);
        }
        PdfActionTarget::Destination(identifier) => {
            hasher.u8(1);
            hash_identifier(identifier.clone(), hasher, semantic_id);
        }
    }
    hasher.u8(match action.window {
        PdfActionWindow::Unspecified => 0,
        PdfActionWindow::New => 1,
        PdfActionWindow::Same => 2,
    });
}

fn hash_identifier(
    identifier: PdfActionIdentifier,
    hasher: &mut StateHasher,
    semantic_id: &mut impl FnMut(TokenListId) -> StateHashFragment,
) {
    match identifier {
        PdfActionIdentifier::Name(tokens) => {
            hasher.u8(0);
            hash_tokens(tokens, hasher, semantic_id);
        }
        PdfActionIdentifier::Number(number) => {
            hasher.u8(1);
            hasher.u32(number);
        }
        PdfActionIdentifier::Raw(tokens) => {
            hasher.u8(2);
            hash_tokens(tokens, hasher, semantic_id);
        }
    }
}

fn hash_tokens(
    tokens: TokenListId,
    hasher: &mut StateHasher,
    semantic_id: &mut impl FnMut(TokenListId) -> StateHashFragment,
) {
    hasher.bytes(&semantic_id(tokens).bytes());
}

#[derive(Debug, Eq, Hash, PartialEq)]
pub struct PdfActionRecord {
    id: u32,
    spec: PdfActionSpec,
    target_object: Option<u32>,
    structure_object: Option<u32>,
}

impl Clone for PdfActionRecord {
    fn clone(&self) -> Self {
        Self {
            id: self.id,
            spec: self.spec.clone(),
            target_object: self.target_object,
            structure_object: self.structure_object,
        }
    }
}

impl PdfActionRecord {
    pub(crate) fn new(
        id: u32,
        spec: PdfActionSpec,
        target_object: Option<u32>,
        structure_object: Option<u32>,
    ) -> Self {
        Self {
            id,
            spec,
            target_object,
            structure_object,
        }
    }
    #[must_use]
    pub const fn id(&self) -> u32 {
        self.id
    }
    #[must_use]
    pub fn spec(&self) -> PdfActionSpec {
        self.spec.clone()
    }
    #[must_use]
    pub const fn target_object(&self) -> Option<u32> {
        self.target_object
    }
    #[must_use]
    pub const fn structure_object(&self) -> Option<u32> {
        self.structure_object
    }
}
