//! Serde/bincode serialization and in-memory builder for [`PageArtifact`].
//!
//! Node trees are flattened iteratively into a `Vec<FlatPageNode>` before
//! bincode encoding and reconstructed iteratively on decode so deeply nested
//! pages (up to `max_depth = 4096`) never recurse on the call stack.

use crate::{
    BoxNode, DiscKind, FontResource, GlueKind, GlueOrder, GlueSetRatio, GlueSign, GlueSpec,
    JobInfo, KernKind, LeaderPayload, MarginKernSide, MathOutputEvent, PageArtifact, PageEffect,
    PageNode, PageToken, TokenCatcode, UnvalidatedPageArtifact,
};
use bincode::Options as _;
use std::fmt;
use tex_arith::Scaled;

const MAGIC: &[u8; 4] = b"UMPG";
const VERSION: u8 = 24;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ArtifactCodecLimits {
    pub max_bytes: usize,
    pub max_nodes: usize,
    pub max_collection_len: usize,
    pub max_collection_items: usize,
    pub max_depth: usize,
}

impl Default for ArtifactCodecLimits {
    fn default() -> Self {
        Self {
            max_bytes: 256 * 1024 * 1024,
            max_nodes: 1_000_000,
            max_collection_len: 1_000_000,
            max_collection_items: 4_000_000,
            max_depth: 4096,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CodecLimitKind {
    Bytes,
    Nodes,
    CollectionLength,
    CollectionItems,
    Depth,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SerializeError {
    LengthOverflow,
    LimitExceeded {
        kind: CodecLimitKind,
        actual: usize,
        limit: usize,
    },
    Encode(String),
}

impl fmt::Display for SerializeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LengthOverflow => f.write_str("page artifact length exceeds the wire format"),
            Self::LimitExceeded {
                kind,
                actual,
                limit,
            } => write!(
                f,
                "page artifact {kind:?} limit exceeded: {actual} > {limit}"
            ),
            Self::Encode(msg) => write!(f, "page artifact encode error: {msg}"),
        }
    }
}

impl std::error::Error for SerializeError {}

/// Binary parse failure.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ParseError {
    InvalidMagic,
    UnsupportedVersion(u8),
    UnexpectedEof,
    TrailingBytes {
        offset: usize,
        len: usize,
    },
    LimitExceeded {
        kind: CodecLimitKind,
        actual: usize,
        limit: usize,
    },
    Decode(String),
    Validation(crate::ArtifactValidationError),
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidMagic => f.write_str("invalid page artifact magic"),
            Self::UnsupportedVersion(version) => {
                write!(f, "unsupported page artifact version {version}")
            }
            Self::UnexpectedEof => f.write_str("truncated page artifact"),
            Self::TrailingBytes { offset, len } => {
                write!(f, "page artifact has trailing bytes at {offset} of {len}")
            }
            Self::LimitExceeded {
                kind,
                actual,
                limit,
            } => write!(
                f,
                "page artifact {kind:?} limit exceeded: {actual} > {limit}"
            ),
            Self::Decode(msg) => write!(f, "page artifact decode error: {msg}"),
            Self::Validation(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for ParseError {}

impl From<crate::ArtifactValidationError> for ParseError {
    fn from(value: crate::ArtifactValidationError) -> Self {
        Self::Validation(value)
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct FlatBoxHeader {
    width: Scaled,
    height: Scaled,
    depth: Scaled,
    shift: Scaled,
    glue_set: GlueSetRatio,
    glue_sign: GlueSign,
    glue_order: GlueOrder,
    child_count: u32,
}

impl FlatBoxHeader {
    fn from_box(b: &BoxNode) -> Result<Self, SerializeError> {
        Ok(Self {
            width: b.width,
            height: b.height,
            depth: b.depth,
            shift: b.shift,
            glue_set: b.glue_set,
            glue_sign: b.glue_sign,
            glue_order: b.glue_order,
            child_count: u32::try_from(b.children.len())
                .map_err(|_| SerializeError::LengthOverflow)?,
        })
    }

    fn into_box(self, children: Vec<PageNode>) -> BoxNode {
        BoxNode {
            width: self.width,
            height: self.height,
            depth: self.depth,
            shift: self.shift,
            glue_set: self.glue_set,
            glue_sign: self.glue_sign,
            glue_order: self.glue_order,
            children,
        }
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
enum FlatLeader {
    None,
    Rule {
        width: Option<Scaled>,
        height: Option<Scaled>,
        depth: Option<Scaled>,
    },
    HList(FlatBoxHeader),
    VList(FlatBoxHeader),
}

#[derive(serde::Serialize, serde::Deserialize)]
enum FlatNode {
    Char {
        font_id: u32,
        ch: u32,
        width: Scaled,
    },
    Lig {
        font_id: u32,
        ch: u32,
        source: Vec<u32>,
        width: Scaled,
    },
    Kern {
        amount: Scaled,
        kind: KernKind,
    },
    MarginKern {
        amount: Scaled,
        side: MarginKernSide,
        font_id: u32,
        ch: u8,
    },
    Glue {
        spec: GlueSpec,
        kind: GlueKind,
        leader: FlatLeader,
    },
    Penalty(i32),
    Rule {
        width: Option<Scaled>,
        height: Option<Scaled>,
        depth: Option<Scaled>,
    },
    HList(FlatBoxHeader),
    VList(FlatBoxHeader),
    Disc {
        kind: DiscKind,
        pre_count: u32,
        post_count: u32,
        replace_count: u32,
    },
    Mark {
        class: u16,
        tokens: Vec<PageToken>,
    },
    Insert {
        class: u16,
        child_count: u32,
    },
    WhatsitAnchor {
        effect_index: u32,
    },
    MathOn(Scaled),
    MathOff(Scaled),
    Adjust {
        child_count: u32,
    },
}

#[derive(serde::Serialize, serde::Deserialize)]
struct FlatArtifact {
    job: JobInfo,
    fonts: Vec<FontResource>,
    counts: [i32; 10],
    nodes: Vec<FlatNode>,
    effects: Vec<PageEffect>,
    math_events: Vec<MathOutputEvent>,
}

fn flatten_nodes(
    root: &PageNode,
    limits: ArtifactCodecLimits,
) -> Result<Vec<FlatNode>, SerializeError> {
    let mut flat = Vec::new();
    let mut stack = vec![(root, 1usize)];
    while let Some((node, depth)) = stack.pop() {
        if depth > limits.max_depth {
            return Err(SerializeError::LimitExceeded {
                kind: CodecLimitKind::Depth,
                actual: depth,
                limit: limits.max_depth,
            });
        }
        if flat.len() >= limits.max_nodes {
            return Err(SerializeError::LimitExceeded {
                kind: CodecLimitKind::Nodes,
                actual: flat.len() + 1,
                limit: limits.max_nodes,
            });
        }
        let encoded = match node {
            PageNode::Char { font_id, ch, width } => FlatNode::Char {
                font_id: *font_id,
                ch: *ch,
                width: *width,
            },
            PageNode::Lig {
                font_id,
                ch,
                source,
                width,
            } => FlatNode::Lig {
                font_id: *font_id,
                ch: *ch,
                source: source.clone(),
                width: *width,
            },
            PageNode::Kern { amount, kind } => FlatNode::Kern {
                amount: *amount,
                kind: *kind,
            },
            PageNode::MarginKern {
                amount,
                side,
                font_id,
                ch,
            } => FlatNode::MarginKern {
                amount: *amount,
                side: *side,
                font_id: *font_id,
                ch: *ch,
            },
            PageNode::Glue { spec, kind, leader } => {
                let flat_leader = match leader {
                    None => FlatLeader::None,
                    Some(LeaderPayload::Rule {
                        width,
                        height,
                        depth,
                    }) => FlatLeader::Rule {
                        width: *width,
                        height: *height,
                        depth: *depth,
                    },
                    Some(LeaderPayload::HList(b)) => {
                        for child in b.children.iter().rev() {
                            stack.push((child, depth + 1));
                        }
                        FlatLeader::HList(FlatBoxHeader::from_box(b)?)
                    }
                    Some(LeaderPayload::VList(b)) => {
                        for child in b.children.iter().rev() {
                            stack.push((child, depth + 1));
                        }
                        FlatLeader::VList(FlatBoxHeader::from_box(b)?)
                    }
                };
                FlatNode::Glue {
                    spec: *spec,
                    kind: *kind,
                    leader: flat_leader,
                }
            }
            PageNode::Penalty(p) => FlatNode::Penalty(*p),
            PageNode::Rule {
                width,
                height,
                depth,
            } => FlatNode::Rule {
                width: *width,
                height: *height,
                depth: *depth,
            },
            PageNode::HList(b) => {
                for child in b.children.iter().rev() {
                    stack.push((child, depth + 1));
                }
                FlatNode::HList(FlatBoxHeader::from_box(b)?)
            }
            PageNode::VList(b) => {
                for child in b.children.iter().rev() {
                    stack.push((child, depth + 1));
                }
                FlatNode::VList(FlatBoxHeader::from_box(b)?)
            }
            PageNode::Disc {
                kind,
                pre,
                post,
                replace,
            } => {
                let pre_count =
                    u32::try_from(pre.len()).map_err(|_| SerializeError::LengthOverflow)?;
                let post_count =
                    u32::try_from(post.len()).map_err(|_| SerializeError::LengthOverflow)?;
                let replace_count =
                    u32::try_from(replace.len()).map_err(|_| SerializeError::LengthOverflow)?;
                for child in replace.iter().rev() {
                    stack.push((child, depth + 1));
                }
                for child in post.iter().rev() {
                    stack.push((child, depth + 1));
                }
                for child in pre.iter().rev() {
                    stack.push((child, depth + 1));
                }
                FlatNode::Disc {
                    kind: *kind,
                    pre_count,
                    post_count,
                    replace_count,
                }
            }
            PageNode::Mark { class, tokens } => FlatNode::Mark {
                class: *class,
                tokens: tokens.clone(),
            },
            PageNode::Insert { class, content } => {
                let child_count =
                    u32::try_from(content.len()).map_err(|_| SerializeError::LengthOverflow)?;
                for child in content.iter().rev() {
                    stack.push((child, depth + 1));
                }
                FlatNode::Insert {
                    class: *class,
                    child_count,
                }
            }
            PageNode::WhatsitAnchor { effect_index } => FlatNode::WhatsitAnchor {
                effect_index: *effect_index,
            },
            PageNode::MathOn(w) => FlatNode::MathOn(*w),
            PageNode::MathOff(w) => FlatNode::MathOff(*w),
            PageNode::Adjust(content) => {
                let child_count =
                    u32::try_from(content.len()).map_err(|_| SerializeError::LengthOverflow)?;
                for child in content.iter().rev() {
                    stack.push((child, depth + 1));
                }
                FlatNode::Adjust { child_count }
            }
        };
        flat.push(encoded);
    }
    Ok(flat)
}

fn unflatten_nodes(
    nodes: Vec<FlatNode>,
    limits: ArtifactCodecLimits,
) -> Result<PageNode, ParseError> {
    if nodes.len() > limits.max_nodes {
        return Err(ParseError::LimitExceeded {
            kind: CodecLimitKind::Nodes,
            actual: nodes.len(),
            limit: limits.max_nodes,
        });
    }
    enum Pending {
        Box {
            vertical: bool,
            header: FlatBoxHeader,
            children: Vec<PageNode>,
        },
        Leader {
            spec: GlueSpec,
            kind: GlueKind,
            vertical: bool,
            header: FlatBoxHeader,
            children: Vec<PageNode>,
        },
        Disc {
            kind: DiscKind,
            pre_len: usize,
            post_len: usize,
            total: usize,
            children: Vec<PageNode>,
        },
        Insert {
            class: u16,
            remaining: usize,
            children: Vec<PageNode>,
        },
        Adjust {
            remaining: usize,
            children: Vec<PageNode>,
        },
    }

    impl Pending {
        fn is_complete(&self) -> bool {
            match self {
                Self::Box {
                    header, children, ..
                }
                | Self::Leader {
                    header, children, ..
                } => children.len() == header.child_count as usize,
                Self::Disc {
                    total, children, ..
                } => children.len() == *total,
                Self::Insert {
                    remaining,
                    children,
                    ..
                }
                | Self::Adjust {
                    remaining,
                    children,
                } => children.len() == *remaining,
            }
        }

        fn push(&mut self, child: PageNode) {
            match self {
                Self::Box { children, .. }
                | Self::Leader { children, .. }
                | Self::Disc { children, .. }
                | Self::Insert { children, .. }
                | Self::Adjust { children, .. } => children.push(child),
            }
        }

        fn finish(self) -> PageNode {
            match self {
                Self::Box {
                    vertical,
                    header,
                    children,
                } => {
                    let b = header.into_box(children);
                    if vertical {
                        PageNode::VList(b)
                    } else {
                        PageNode::HList(b)
                    }
                }
                Self::Leader {
                    spec,
                    kind,
                    vertical,
                    header,
                    children,
                } => {
                    let b = header.into_box(children);
                    let leader = if vertical {
                        LeaderPayload::VList(b)
                    } else {
                        LeaderPayload::HList(b)
                    };
                    PageNode::Glue {
                        spec,
                        kind,
                        leader: Some(leader),
                    }
                }
                Self::Disc {
                    kind,
                    pre_len,
                    post_len,
                    mut children,
                    ..
                } => {
                    let mut rest = children.split_off(pre_len);
                    let replace = rest.split_off(post_len);
                    PageNode::Disc {
                        kind,
                        pre: children,
                        post: rest,
                        replace,
                    }
                }
                Self::Insert {
                    class, children, ..
                } => PageNode::Insert {
                    class,
                    content: children,
                },
                Self::Adjust { children, .. } => PageNode::Adjust(children),
            }
        }
    }

    let mut stack: Vec<Pending> = Vec::new();
    let mut root: Option<PageNode> = None;

    let attach = |mut node: PageNode,
                  stack: &mut Vec<Pending>,
                  root: &mut Option<PageNode>|
     -> Result<(), ParseError> {
        loop {
            match stack.last_mut() {
                Some(parent) => {
                    parent.push(node);
                    if parent.is_complete() {
                        node = stack.pop().expect("parent exists").finish();
                    } else {
                        return Ok(());
                    }
                }
                None => {
                    if root.is_some() {
                        return Err(ParseError::Decode("multiple root page nodes".to_owned()));
                    }
                    *root = Some(node);
                    return Ok(());
                }
            }
        }
    };

    for flat in nodes {
        let depth = stack.len() + 1;
        if depth > limits.max_depth {
            return Err(ParseError::LimitExceeded {
                kind: CodecLimitKind::Depth,
                actual: depth,
                limit: limits.max_depth,
            });
        }
        let pending = match flat {
            FlatNode::Char { font_id, ch, width } => {
                attach(PageNode::Char { font_id, ch, width }, &mut stack, &mut root)?;
                continue;
            }
            FlatNode::Lig {
                font_id,
                ch,
                source,
                width,
            } => {
                attach(
                    PageNode::Lig {
                        font_id,
                        ch,
                        source,
                        width,
                    },
                    &mut stack,
                    &mut root,
                )?;
                continue;
            }
            FlatNode::Kern { amount, kind } => {
                attach(PageNode::Kern { amount, kind }, &mut stack, &mut root)?;
                continue;
            }
            FlatNode::MarginKern {
                amount,
                side,
                font_id,
                ch,
            } => {
                attach(
                    PageNode::MarginKern {
                        amount,
                        side,
                        font_id,
                        ch,
                    },
                    &mut stack,
                    &mut root,
                )?;
                continue;
            }
            FlatNode::Glue { spec, kind, leader } => match leader {
                FlatLeader::None => {
                    attach(
                        PageNode::Glue {
                            spec,
                            kind,
                            leader: None,
                        },
                        &mut stack,
                        &mut root,
                    )?;
                    continue;
                }
                FlatLeader::Rule {
                    width,
                    height,
                    depth,
                } => {
                    attach(
                        PageNode::Glue {
                            spec,
                            kind,
                            leader: Some(LeaderPayload::Rule {
                                width,
                                height,
                                depth,
                            }),
                        },
                        &mut stack,
                        &mut root,
                    )?;
                    continue;
                }
                FlatLeader::HList(header) => Pending::Leader {
                    spec,
                    kind,
                    vertical: false,
                    children: Vec::with_capacity((header.child_count as usize).min(64)),
                    header,
                },
                FlatLeader::VList(header) => Pending::Leader {
                    spec,
                    kind,
                    vertical: true,
                    children: Vec::with_capacity((header.child_count as usize).min(64)),
                    header,
                },
            },
            FlatNode::Penalty(p) => {
                attach(PageNode::Penalty(p), &mut stack, &mut root)?;
                continue;
            }
            FlatNode::Rule {
                width,
                height,
                depth,
            } => {
                attach(
                    PageNode::Rule {
                        width,
                        height,
                        depth,
                    },
                    &mut stack,
                    &mut root,
                )?;
                continue;
            }
            FlatNode::HList(header) => Pending::Box {
                vertical: false,
                children: Vec::with_capacity((header.child_count as usize).min(64)),
                header,
            },
            FlatNode::VList(header) => Pending::Box {
                vertical: true,
                children: Vec::with_capacity((header.child_count as usize).min(64)),
                header,
            },
            FlatNode::Disc {
                kind,
                pre_count,
                post_count,
                replace_count,
            } => {
                let pre_len = pre_count as usize;
                let post_len = post_count as usize;
                let total = pre_len
                    .checked_add(post_len)
                    .and_then(|v| v.checked_add(replace_count as usize))
                    .ok_or_else(|| ParseError::Decode("disc count overflow".to_owned()))?;
                Pending::Disc {
                    kind,
                    pre_len,
                    post_len,
                    total,
                    children: Vec::with_capacity(total.min(64)),
                }
            }
            FlatNode::Mark { class, tokens } => {
                attach(PageNode::Mark { class, tokens }, &mut stack, &mut root)?;
                continue;
            }
            FlatNode::Insert { class, child_count } => Pending::Insert {
                class,
                remaining: child_count as usize,
                children: Vec::with_capacity((child_count as usize).min(64)),
            },
            FlatNode::WhatsitAnchor { effect_index } => {
                attach(
                    PageNode::WhatsitAnchor { effect_index },
                    &mut stack,
                    &mut root,
                )?;
                continue;
            }
            FlatNode::MathOn(w) => {
                attach(PageNode::MathOn(w), &mut stack, &mut root)?;
                continue;
            }
            FlatNode::MathOff(w) => {
                attach(PageNode::MathOff(w), &mut stack, &mut root)?;
                continue;
            }
            FlatNode::Adjust { child_count } => Pending::Adjust {
                remaining: child_count as usize,
                children: Vec::with_capacity((child_count as usize).min(64)),
            },
        };
        if pending.is_complete() {
            attach(pending.finish(), &mut stack, &mut root)?;
        } else {
            stack.push(pending);
        }
    }

    if !stack.is_empty() {
        return Err(ParseError::UnexpectedEof);
    }
    root.ok_or(ParseError::UnexpectedEof)
}

pub(crate) fn to_bytes(
    artifact: &PageArtifact,
    limits: ArtifactCodecLimits,
) -> Result<Vec<u8>, SerializeError> {
    encode_unvalidated(artifact, limits)
}

fn encode_unvalidated(
    artifact: &UnvalidatedPageArtifact,
    limits: ArtifactCodecLimits,
) -> Result<Vec<u8>, SerializeError> {
    let nodes = flatten_nodes(&artifact.root, limits)?;
    let flat = FlatArtifact {
        job: artifact.job.clone(),
        fonts: artifact.fonts.clone(),
        counts: artifact.counts,
        nodes,
        effects: artifact.effects.clone(),
        math_events: artifact.math_events.clone(),
    };
    let mut bytes = Vec::with_capacity(256);
    bytes.extend_from_slice(MAGIC);
    bytes.push(VERSION);
    bincode::DefaultOptions::new()
        .with_fixint_encoding()
        .serialize_into(&mut bytes, &flat)
        .map_err(|error| SerializeError::Encode(error.to_string()))?;
    if bytes.len() > limits.max_bytes {
        return Err(SerializeError::LimitExceeded {
            kind: CodecLimitKind::Bytes,
            actual: bytes.len(),
            limit: limits.max_bytes,
        });
    }
    Ok(bytes)
}

pub(crate) fn from_bytes(
    bytes: &[u8],
    limits: ArtifactCodecLimits,
) -> Result<UnvalidatedPageArtifact, ParseError> {
    if bytes.len() > limits.max_bytes {
        return Err(ParseError::LimitExceeded {
            kind: CodecLimitKind::Bytes,
            actual: bytes.len(),
            limit: limits.max_bytes,
        });
    }
    if bytes.len() < 5 {
        return Err(ParseError::UnexpectedEof);
    }
    if &bytes[..4] != MAGIC {
        return Err(ParseError::InvalidMagic);
    }
    if bytes[4] != VERSION {
        return Err(ParseError::UnsupportedVersion(bytes[4]));
    }
    let payload = &bytes[5..];
    let mut cursor = std::io::Cursor::new(payload);
    let flat: FlatArtifact = bincode::DefaultOptions::new()
        .with_fixint_encoding()
        .with_limit(limits.max_bytes as u64)
        .deserialize_from(&mut cursor)
        .map_err(|error| ParseError::Decode(error.to_string()))?;
    let consumed = cursor.position() as usize;
    if consumed != payload.len() {
        return Err(ParseError::TrailingBytes {
            offset: consumed + 5,
            len: bytes.len(),
        });
    }
    let root = unflatten_nodes(flat.nodes, limits)?;
    Ok(UnvalidatedPageArtifact {
        job: flat.job,
        fonts: flat.fonts,
        counts: flat.counts,
        root,
        effects: flat.effects,
        math_events: flat.math_events,
    })
}

/// In-memory page-artifact builder fed one root child at a time.
pub struct ArtifactEmitter {
    job: JobInfo,
    counts: [i32; 10],
    vertical: bool,
    root: BoxNode,
    nodes_seen: usize,
    limits: ArtifactCodecLimits,
}

impl ArtifactEmitter {
    #[must_use]
    pub fn new(job: JobInfo, counts: [i32; 10], root: &BoxNode, vertical: bool) -> Self {
        Self {
            job,
            counts,
            vertical,
            root: BoxNode {
                children: Vec::new(),
                ..*root
            },
            nodes_seen: 1,
            limits: ArtifactCodecLimits::default(),
        }
    }

    pub fn push_node(&mut self, node: &PageNode) -> Result<(), SerializeError> {
        self.root.children.push(node.clone());
        Ok(())
    }

    pub fn push_streamed_node<E>(
        &mut self,
        write: impl FnOnce(&mut ArtifactNodeListEmitter<'_>) -> Result<(), E>,
    ) -> Result<(), E>
    where
        E: From<SerializeError>,
    {
        let count = self.stream_root_nodes(write)?;
        if count != 1 {
            return Err(SerializeError::LengthOverflow.into());
        }
        Ok(())
    }

    pub fn stream_root_nodes<E>(
        &mut self,
        write: impl FnOnce(&mut ArtifactNodeListEmitter<'_>) -> Result<(), E>,
    ) -> Result<u32, E>
    where
        E: From<SerializeError>,
    {
        let before = self.root.children.len();
        let mut nodes = ArtifactNodeListEmitter {
            nodes: &mut self.root.children,
            nodes_seen: &mut self.nodes_seen,
            limits: self.limits,
            depth: 1,
        };
        write(&mut nodes)?;
        u32::try_from(self.root.children.len() - before)
            .map_err(|_| SerializeError::LengthOverflow.into())
    }

    pub fn finish(
        self,
        fonts: &[FontResource],
        effects: &[PageEffect],
    ) -> Result<Vec<u8>, SerializeError> {
        self.finish_with_math(fonts, effects, &[])
    }

    pub fn finish_with_math(
        self,
        fonts: &[FontResource],
        effects: &[PageEffect],
        math_events: &[MathOutputEvent],
    ) -> Result<Vec<u8>, SerializeError> {
        let root = if self.vertical {
            PageNode::VList(self.root)
        } else {
            PageNode::HList(self.root)
        };
        let artifact = UnvalidatedPageArtifact {
            job: self.job,
            fonts: fonts.to_vec(),
            counts: self.counts,
            root,
            effects: effects.to_vec(),
            math_events: math_events.to_vec(),
        };
        encode_unvalidated(&artifact, self.limits)
    }
}

pub struct ArtifactNodeListEmitter<'a> {
    nodes: &'a mut Vec<PageNode>,
    nodes_seen: &'a mut usize,
    limits: ArtifactCodecLimits,
    depth: usize,
}

impl ArtifactNodeListEmitter<'_> {
    fn begin_node(&mut self) -> Result<(), SerializeError> {
        if self.depth > self.limits.max_depth {
            return Err(SerializeError::LimitExceeded {
                kind: CodecLimitKind::Depth,
                actual: self.depth,
                limit: self.limits.max_depth,
            });
        }
        *self.nodes_seen = self
            .nodes_seen
            .checked_add(1)
            .ok_or(SerializeError::LengthOverflow)?;
        if *self.nodes_seen > self.limits.max_nodes {
            return Err(SerializeError::LimitExceeded {
                kind: CodecLimitKind::Nodes,
                actual: *self.nodes_seen,
                limit: self.limits.max_nodes,
            });
        }
        Ok(())
    }

    fn collect_list<E>(
        &mut self,
        write: impl FnOnce(&mut ArtifactNodeListEmitter<'_>) -> Result<(), E>,
    ) -> Result<Vec<PageNode>, E> {
        let mut children = Vec::new();
        let mut sub = ArtifactNodeListEmitter {
            nodes: &mut children,
            nodes_seen: self.nodes_seen,
            limits: self.limits,
            depth: self.depth + 1,
        };
        write(&mut sub)?;
        Ok(children)
    }

    pub fn char(&mut self, font_id: u32, ch: u32, width: Scaled) -> Result<(), SerializeError> {
        self.begin_node()?;
        self.nodes.push(PageNode::Char { font_id, ch, width });
        Ok(())
    }

    pub fn lig(
        &mut self,
        font_id: u32,
        ch: u32,
        source: impl ExactSizeIterator<Item = u32>,
        width: Scaled,
    ) -> Result<(), SerializeError> {
        self.begin_node()?;
        let count = source.len();
        if count == 0 || count > 63 {
            return Err(SerializeError::LengthOverflow);
        }
        self.nodes.push(PageNode::Lig {
            font_id,
            ch,
            source: source.collect(),
            width,
        });
        Ok(())
    }

    pub fn kern(&mut self, amount: Scaled, kind: KernKind) -> Result<(), SerializeError> {
        self.begin_node()?;
        self.nodes.push(PageNode::Kern { amount, kind });
        Ok(())
    }

    pub fn margin_kern(
        &mut self,
        amount: Scaled,
        side: MarginKernSide,
        font_id: u32,
        ch: u8,
    ) -> Result<(), SerializeError> {
        self.begin_node()?;
        self.nodes.push(PageNode::MarginKern {
            amount,
            side,
            font_id,
            ch,
        });
        Ok(())
    }

    pub fn penalty(&mut self, value: i32) -> Result<(), SerializeError> {
        self.begin_node()?;
        self.nodes.push(PageNode::Penalty(value));
        Ok(())
    }

    pub fn rule(
        &mut self,
        width: Option<Scaled>,
        height: Option<Scaled>,
        depth: Option<Scaled>,
    ) -> Result<(), SerializeError> {
        self.begin_node()?;
        self.nodes.push(PageNode::Rule {
            width,
            height,
            depth,
        });
        Ok(())
    }

    pub fn box_node<E>(
        &mut self,
        vertical: bool,
        fields: &BoxNode,
        children: impl FnOnce(&mut ArtifactNodeListEmitter<'_>) -> Result<(), E>,
    ) -> Result<(), E>
    where
        E: From<SerializeError>,
    {
        self.begin_node().map_err(E::from)?;
        let children = self.collect_list(children)?;
        let box_node = BoxNode {
            children,
            ..*fields
        };
        self.nodes.push(if vertical {
            PageNode::VList(box_node)
        } else {
            PageNode::HList(box_node)
        });
        Ok(())
    }

    pub fn glue(&mut self, spec: GlueSpec, kind: GlueKind) -> Result<(), SerializeError> {
        self.begin_node()?;
        self.nodes.push(PageNode::Glue {
            spec,
            kind,
            leader: None,
        });
        Ok(())
    }

    pub fn glue_rule_leader(
        &mut self,
        spec: GlueSpec,
        kind: GlueKind,
        width: Option<Scaled>,
        height: Option<Scaled>,
        depth: Option<Scaled>,
    ) -> Result<(), SerializeError> {
        self.begin_node()?;
        self.nodes.push(PageNode::Glue {
            spec,
            kind,
            leader: Some(LeaderPayload::Rule {
                width,
                height,
                depth,
            }),
        });
        Ok(())
    }

    pub fn glue_box_leader<E>(
        &mut self,
        spec: GlueSpec,
        kind: GlueKind,
        vertical: bool,
        fields: &BoxNode,
        children: impl FnOnce(&mut ArtifactNodeListEmitter<'_>) -> Result<(), E>,
    ) -> Result<(), E>
    where
        E: From<SerializeError>,
    {
        self.begin_node().map_err(E::from)?;
        let children = self.collect_list(children)?;
        let box_node = BoxNode {
            children,
            ..*fields
        };
        let leader = if vertical {
            LeaderPayload::VList(box_node)
        } else {
            LeaderPayload::HList(box_node)
        };
        self.nodes.push(PageNode::Glue {
            spec,
            kind,
            leader: Some(leader),
        });
        Ok(())
    }

    pub fn disc<E>(
        &mut self,
        kind: DiscKind,
        write: impl FnOnce(&mut ArtifactDiscEmitter<'_, '_>) -> Result<(), E>,
    ) -> Result<(), E>
    where
        E: From<SerializeError>,
    {
        self.begin_node().map_err(E::from)?;
        let mut disc = ArtifactDiscEmitter {
            nodes: self,
            pre: Vec::new(),
            post: Vec::new(),
            replace: Vec::new(),
            phase: 0,
        };
        write(&mut disc)?;
        if disc.phase != 3 {
            return Err(SerializeError::LengthOverflow.into());
        }
        let ArtifactDiscEmitter {
            pre, post, replace, ..
        } = disc;
        self.nodes.push(PageNode::Disc {
            kind,
            pre,
            post,
            replace,
        });
        Ok(())
    }

    pub fn mark(&mut self, class: u16, tokens: &[PageToken]) -> Result<(), SerializeError> {
        self.begin_node()?;
        self.nodes.push(PageNode::Mark {
            class,
            tokens: tokens.to_vec(),
        });
        Ok(())
    }

    pub fn mark_stream<E>(
        &mut self,
        class: u16,
        write: impl FnOnce(&mut ArtifactTokenEmitter<'_>) -> Result<(), E>,
    ) -> Result<(), E>
    where
        E: From<SerializeError>,
    {
        self.begin_node().map_err(E::from)?;
        let mut tokens = Vec::new();
        let mut emitter = ArtifactTokenEmitter {
            tokens: &mut tokens,
            limits: self.limits,
        };
        write(&mut emitter)?;
        self.nodes.push(PageNode::Mark { class, tokens });
        Ok(())
    }

    pub fn insert<E>(
        &mut self,
        class: u16,
        content: impl FnOnce(&mut ArtifactNodeListEmitter<'_>) -> Result<(), E>,
    ) -> Result<(), E>
    where
        E: From<SerializeError>,
    {
        self.begin_node().map_err(E::from)?;
        let content = self.collect_list(content)?;
        self.nodes.push(PageNode::Insert { class, content });
        Ok(())
    }

    pub fn adjust<E>(
        &mut self,
        content: impl FnOnce(&mut ArtifactNodeListEmitter<'_>) -> Result<(), E>,
    ) -> Result<(), E>
    where
        E: From<SerializeError>,
    {
        self.begin_node().map_err(E::from)?;
        let content = self.collect_list(content)?;
        self.nodes.push(PageNode::Adjust(content));
        Ok(())
    }

    pub fn whatsit_anchor(&mut self, effect_index: u32) -> Result<(), SerializeError> {
        self.begin_node()?;
        self.nodes.push(PageNode::WhatsitAnchor { effect_index });
        Ok(())
    }

    pub fn math_on(&mut self, width: Scaled) -> Result<(), SerializeError> {
        self.begin_node()?;
        self.nodes.push(PageNode::MathOn(width));
        Ok(())
    }

    pub fn math_off(&mut self, width: Scaled) -> Result<(), SerializeError> {
        self.begin_node()?;
        self.nodes.push(PageNode::MathOff(width));
        Ok(())
    }
}

pub struct ArtifactTokenEmitter<'a> {
    tokens: &'a mut Vec<PageToken>,
    limits: ArtifactCodecLimits,
}

impl ArtifactTokenEmitter<'_> {
    fn check_len(&self) -> Result<(), SerializeError> {
        let next = self.tokens.len() + 1;
        if next > self.limits.max_collection_len {
            return Err(SerializeError::LimitExceeded {
                kind: CodecLimitKind::CollectionLength,
                actual: next,
                limit: self.limits.max_collection_len,
            });
        }
        Ok(())
    }

    pub fn char(&mut self, ch: u32, cat: TokenCatcode) -> Result<(), SerializeError> {
        self.check_len()?;
        self.tokens.push(PageToken::Char { ch, cat });
        Ok(())
    }

    pub fn control_sequence(&mut self, name: &str) -> Result<(), SerializeError> {
        self.check_len()?;
        self.tokens
            .push(PageToken::ControlSequence(name.to_owned()));
        Ok(())
    }

    pub fn param(&mut self, slot: u8) -> Result<(), SerializeError> {
        self.check_len()?;
        self.tokens.push(PageToken::Param(slot));
        Ok(())
    }
}

pub struct ArtifactDiscEmitter<'a, 'b> {
    nodes: &'a mut ArtifactNodeListEmitter<'b>,
    pre: Vec<PageNode>,
    post: Vec<PageNode>,
    replace: Vec<PageNode>,
    phase: u8,
}

impl ArtifactDiscEmitter<'_, '_> {
    pub fn pre<E>(
        &mut self,
        write: impl FnOnce(&mut ArtifactNodeListEmitter<'_>) -> Result<(), E>,
    ) -> Result<(), E>
    where
        E: From<SerializeError>,
    {
        if self.phase != 0 {
            return Err(SerializeError::LengthOverflow.into());
        }
        self.pre = self.nodes.collect_list(write)?;
        self.phase = 1;
        Ok(())
    }

    pub fn post<E>(
        &mut self,
        write: impl FnOnce(&mut ArtifactNodeListEmitter<'_>) -> Result<(), E>,
    ) -> Result<(), E>
    where
        E: From<SerializeError>,
    {
        if self.phase != 1 {
            return Err(SerializeError::LengthOverflow.into());
        }
        self.post = self.nodes.collect_list(write)?;
        self.phase = 2;
        Ok(())
    }

    pub fn replace<E>(
        &mut self,
        write: impl FnOnce(&mut ArtifactNodeListEmitter<'_>) -> Result<(), E>,
    ) -> Result<(), E>
    where
        E: From<SerializeError>,
    {
        if self.phase != 2 {
            return Err(SerializeError::LengthOverflow.into());
        }
        self.replace = self.nodes.collect_list(write)?;
        self.phase = 3;
        Ok(())
    }
}
