//! Packed handles into one generation's immutable primitive registry.

/// A direct handle into a completely constructed primitive registry.
///
/// The low half names the primitive row and the high half records the exact
/// registry length at issuance.  The length rejects use after a driver extends
/// its profile.  Primitive rows are append-only and their ordering is
/// deterministic for both INITEX construction and format restore.
pub struct PrimitiveHandle {
    session_epoch: u64,
    packed: u32,
}

impl PrimitiveHandle {
    pub(crate) fn new(session_epoch: u64, index: u16, registry_len: u16) -> Self {
        Self {
            session_epoch,
            packed: u32::from(index) | (u32::from(registry_len) << 16),
        }
    }

    pub(crate) const fn session_epoch(self) -> u64 {
        self.session_epoch
    }

    pub(crate) const fn index(self) -> usize {
        (self.packed as u16) as usize
    }

    pub(crate) const fn registry_len(self) -> usize {
        (self.packed >> 16) as usize
    }
}

impl Clone for PrimitiveHandle {
    fn clone(&self) -> Self {
        *self
    }
}

impl Copy for PrimitiveHandle {}

impl core::fmt::Debug for PrimitiveHandle {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("PrimitiveHandle")
            .field("session_epoch", &self.session_epoch)
            .field("packed", &self.packed)
            .finish()
    }
}

impl PartialEq for PrimitiveHandle {
    fn eq(&self, other: &Self) -> bool {
        self.session_epoch == other.session_epoch && self.packed == other.packed
    }
}

impl Eq for PrimitiveHandle {}
