//! Declarative primitive spelling, meaning, and profile metadata.

use tex_state::meaning::{ExpandablePrimitive, Meaning, UnexpandablePrimitive};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum PrimitiveSet {
    Tex82,
    Etex,
    Latex,
    Pdftex,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PrimitiveSpelling {
    pub(crate) set: PrimitiveSet,
    pub(crate) name: &'static str,
    pub(crate) install_in_initex: bool,
    pub(crate) register_after_format_load: bool,
}

impl PrimitiveSpelling {
    pub(crate) const fn installation(self) -> super::InstallationPolicy {
        match (self.install_in_initex, self.register_after_format_load) {
            (true, true) => super::InstallationPolicy::BOTH,
            (true, false) => super::InstallationPolicy::INITEX,
            (false, true) => super::InstallationPolicy::FORMAT_REGISTRY,
            (false, false) => super::InstallationPolicy::NONE,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct PrimitiveMetadata {
    pub(crate) meaning: Meaning,
    pub(crate) spellings: &'static [PrimitiveSpelling],
}

macro_rules! primitive_metadata {
    (
        expandable($expandable_dialect:ident) {
            $(
                $expandable:ident => {
                    spellings: [$(($expandable_set:ident, $expandable_name:literal)),* $(,)?],
                    identity: ($expandable_command:literal, $expandable_operand:expr)
                }
            ),* $(,)?
        }
        unexpandable($unexpandable_dialect:ident) {
            $(
                $unexpandable:ident => {
                    spellings: [$(($unexpandable_set:ident, $unexpandable_name:literal)),* $(,)?],
                    identity: ($unexpandable_command:literal, $unexpandable_operand:expr)
                }
            ),* $(,)?
        }
    ) => {
        pub(crate) const EXPANDABLE_PRIMITIVES: &[PrimitiveMetadata] = &[
            $(PrimitiveMetadata {
                meaning: Meaning::ExpandablePrimitive(ExpandablePrimitive::$expandable),
                spellings: &[$(PrimitiveSpelling {
                    set: PrimitiveSet::$expandable_set,
                    name: $expandable_name,
                    install_in_initex: true,
                    register_after_format_load: true,
                }),*],
            }),*
        ];

        pub(crate) const UNEXPANDABLE_PRIMITIVES: &[PrimitiveMetadata] = &[
            $(PrimitiveMetadata {
                meaning: Meaning::UnexpandablePrimitive(UnexpandablePrimitive::$unexpandable),
                spellings: &[$(PrimitiveSpelling {
                    set: PrimitiveSet::$unexpandable_set,
                    name: $unexpandable_name,
                    install_in_initex: true,
                    register_after_format_load: true,
                }),*],
            }),*
        ];
    };
}

include!("primitive_metadata.rs");
