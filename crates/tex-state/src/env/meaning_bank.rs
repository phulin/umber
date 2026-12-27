//! Structure-of-arrays storage for Symbol-indexed control-sequence meanings.

use std::sync::Arc;

use super::banks::{BankError, LEVEL_ZERO};

/// Structure-of-arrays storage for the control-sequence meaning namespace
/// with copy-on-write snapshot sharing.
///
/// Meaning resolution reads only `values`, which is the one dense hot array
/// indexed by a compact [`Symbol`](crate::interner::Symbol) slot. Assignment
/// and grouping use the equally indexed `levels` array only on mutation and
/// rollback paths.
#[derive(Clone)]
pub(crate) struct MeaningBank<T: Clone> {
    values: Arc<Vec<T>>,
    levels: Arc<Vec<u32>>,
    capacity: usize,
    default: T,
}

impl<T: Clone> MeaningBank<T> {
    /// Allocates empty, once-reserved storage for a session meaning domain.
    pub(crate) fn new(capacity: usize, default: T) -> Result<Self, BankError> {
        let mut values = Vec::new();
        values
            .try_reserve_exact(capacity)
            .map_err(|_| BankError::AllocationFailed)?;
        let mut levels = Vec::new();
        levels
            .try_reserve_exact(capacity)
            .map_err(|_| BankError::AllocationFailed)?;
        Ok(Self {
            values: Arc::new(values),
            levels: Arc::new(levels),
            capacity,
            default,
        })
    }

    /// Allocates a format prefix while retaining the session's full future
    /// Symbol capacity for names admitted after the format is loaded.
    pub(crate) fn format_prefix(
        len: usize,
        capacity: usize,
        default: T,
    ) -> Result<Self, BankError> {
        if len > capacity {
            return Err(BankError::IndexOutOfBounds);
        }
        let mut bank = Self::new(capacity, default.clone())?;
        Arc::make_mut(&mut bank.values).resize(len, default);
        Arc::make_mut(&mut bank.levels).resize(len, LEVEL_ZERO);
        Ok(bank)
    }

    /// Admits every row through `index`, preserving direct Symbol indexing.
    /// Interner slots are append-only but can include retained spellings, so
    /// a control symbol may require filling undefined rows for earlier slots.
    pub(crate) fn admit_through(&mut self, index: u32) -> Result<(), BankError> {
        let required = usize::try_from(index)
            .ok()
            .and_then(|index| index.checked_add(1))
            .ok_or(BankError::IndexOutOfBounds)?;
        if required > self.capacity {
            return Err(BankError::IndexOutOfBounds);
        }
        if required <= self.values.len() {
            return Ok(());
        }
        debug_assert_eq!(self.values.len(), self.levels.len());
        let values = Arc::make_mut(&mut self.values);
        let levels = Arc::make_mut(&mut self.levels);
        if required > values.capacity() {
            values
                .try_reserve(required - values.len())
                .map_err(|_| BankError::AllocationFailed)?;
        }
        if required > levels.capacity() {
            levels
                .try_reserve(required - levels.len())
                .map_err(|_| BankError::AllocationFailed)?;
        }
        values.resize(required, self.default.clone());
        levels.resize(required, LEVEL_ZERO);
        Ok(())
    }

    /// Borrows the hot meaning word with one direct bounds-checked lookup.
    #[inline(always)]
    pub(crate) fn get_ref(&self, index: u32) -> Result<&T, BankError> {
        self.values
            .get(usize::try_from(index).map_err(|_| BankError::IndexOutOfBounds)?)
            .ok_or(BankError::IndexOutOfBounds)
    }

    /// Reads a complete row for cold mutation/journal coordination.
    #[inline]
    pub(crate) fn row(&self, index: u32) -> Result<(T, u32), BankError> {
        let index = usize::try_from(index).map_err(|_| BankError::IndexOutOfBounds)?;
        Ok((
            self.values
                .get(index)
                .cloned()
                .ok_or(BankError::IndexOutOfBounds)?,
            *self.levels.get(index).ok_or(BankError::IndexOutOfBounds)?,
        ))
    }

    /// Writes one coordinated row after journaling has captured its prior
    /// value and level.
    #[inline]
    pub(crate) fn write(&mut self, index: u32, value: T, level: u32) -> Result<(), BankError> {
        let index = usize::try_from(index).map_err(|_| BankError::IndexOutOfBounds)?;
        if index >= self.values.len() {
            return Err(BankError::IndexOutOfBounds);
        }
        Arc::make_mut(&mut self.values)[index] = value;
        Arc::make_mut(&mut self.levels)[index] = level;
        Ok(())
    }

    pub(crate) fn values_slice(&self) -> &[T] {
        &self.values
    }

    pub(crate) fn values(&self) -> impl Iterator<Item = T> + '_ {
        self.values.iter().cloned()
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.values.len()
    }

    #[cfg(test)]
    pub(crate) fn capacity(&self) -> usize {
        self.capacity
    }
}

#[cfg(test)]
#[path = "meaning_bank/tests.rs"]
mod tests;
