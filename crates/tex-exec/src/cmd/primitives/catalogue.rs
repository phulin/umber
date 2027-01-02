//! Shared primitive profile, installation policy, and parameter-default types.

/// Engine/profile layer in which primitive metadata applies.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[repr(u8)]
pub enum PrimitiveProfile {
    Tex82 = 1 << 0,
    Etex26 = 1 << 1,
    LatexCompatibility = 1 << 2,
    Pdftex14029 = 1 << 3,
}

/// Fresh-engine and format-restoration installation policy.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct InstallationPolicy(u8);

impl InstallationPolicy {
    pub const NONE: Self = Self(0);
    pub const INITEX: Self = Self(1 << 0);
    pub const FORMAT_REGISTRY: Self = Self(1 << 1);
    pub const BOTH: Self = Self(Self::INITEX.0 | Self::FORMAT_REGISTRY.0);

    #[must_use]
    pub const fn contains(self, policy: Self) -> bool {
        self.0 & policy.0 == policy.0
    }
}

/// Dense state-bank class used by a parameter primitive.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ParameterBankClass {
    Integer,
    Dimension,
    Glue,
    MathGlue,
    Tokens,
}

/// How TeX's mouth classifies the meaning before main control.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ExpansionClass {
    Expandable,
    Unexpandable,
}

/// Stable parameter bank cell named by a primitive.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ParameterCell {
    pub class: ParameterBankClass,
    pub index: u16,
}

/// Initial value policy for a parameter cell.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ParameterDefault {
    Integer(i32),
    Scaled(i32),
    Glue(GlueParameterDefault),
    EmptyTokens,
    /// The host supplies a reproducible job-clock field during initialization.
    JobClock(JobClockField),
}

/// Initial glue value without referring to an allocation identity.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct GlueParameterDefault {
    pub width: i32,
    pub stretch: i32,
    pub stretch_order: u8,
    pub shrink: i32,
    pub shrink_order: u8,
}

/// Reproducible field selected from the host-provided job clock.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum JobClockField {
    MinutesSinceMidnight,
    Day,
    Month,
    Year,
}
