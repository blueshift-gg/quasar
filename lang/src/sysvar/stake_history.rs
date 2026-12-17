//! The `StakeHistory` sysvar (`solana_stake_history::StakeHistory`).

use core::cmp::Ordering;

use zeropod::ZeroPod;

use super::{Sysvar, SysvarData, sealed};
use crate::{Address, ProgramError, Result, syscalls};

const HEADER_SIZE: usize = 8;
const MAX_ENTRIES: usize = 512;
const ENTRY_SIZE: usize = 32;

/// `solana_stake_history::StakeHistoryEntry`, 24 bytes little-endian.
#[derive(ZeroPod, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[zeropod(crate = zeropod)]
pub struct StakeHistoryEntry {
    /// Effective stake at this epoch, in lamports.
    pub effective: u64,
    /// Sum of portions of stakes not yet fully warmed up, in lamports.
    pub activating: u64,
    /// Requested to be cooled down, not fully deactivated yet, in lamports.
    pub deactivating: u64,
}

/// A single `(epoch, entry)` record in [`StakeHistory`], 32 bytes little-endian.
#[derive(ZeroPod, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[zeropod(crate = zeropod)]
pub struct StakeHistoryRecord {
    pub epoch: u64,
    pub entry: StakeHistoryEntry,
}

const _: () = assert!(matches!(StakeHistoryEntry::SIZE, Some(24)));
const _: () = assert!(matches!(StakeHistoryRecord::SIZE, Some(ENTRY_SIZE)));

/// Marker type for the `StakeHistory` sysvar account (`Sysvar<StakeHistory>`)
/// and offset-based syscall lookups.
pub struct StakeHistory;

impl sealed::Sealed for StakeHistory {}

impl SysvarData for StakeHistory {
    const ID: Address = Address::from_str_const("SysvarStakeHistory1111111111111111111111111");
    const LEN: Option<usize> = None;
}

impl StakeHistory {
    /// Maximum number of entries in `StakeHistory` (512).
    pub const MAX_ENTRIES: usize = MAX_ENTRIES;

    /// Serialized byte size of a single `(epoch, StakeHistoryEntry)` record (32 bytes).
    pub const ENTRY_SIZE: usize = ENTRY_SIZE;

    /// Maximum serialized size of `StakeHistory` (`8 + 512 * 32 = 16_392` bytes).
    pub const MAX_SIZE: usize = HEADER_SIZE + MAX_ENTRIES * ENTRY_SIZE;

    /// Parses a raw `StakeHistory` buffer into a zero-copy view, validating the
    /// entry count and backing slice length once.
    ///
    /// `get_entry` assumes records are sorted in descending epoch order, as
    /// maintained by the Solana runtime.
    pub fn from_bytes(data: &[u8]) -> Result<StakeHistoryView<'_>> {
        let header = data.get(..HEADER_SIZE).ok_or(ProgramError::InvalidAccountData)?;
        let count_u64 =
            u64::from_le_bytes(header.try_into().map_err(|_| ProgramError::InvalidAccountData)?);
        let count = usize::try_from(count_u64).map_err(|_| ProgramError::InvalidAccountData)?;
        if count > MAX_ENTRIES {
            return Err(ProgramError::InvalidAccountData);
        }
        let body_len = count.checked_mul(ENTRY_SIZE).ok_or(ProgramError::InvalidAccountData)?;
        let end = HEADER_SIZE.checked_add(body_len).ok_or(ProgramError::InvalidAccountData)?;
        let entries = data.get(HEADER_SIZE..end).ok_or(ProgramError::InvalidAccountData)?;
        Ok(StakeHistoryView { entries, count })
    }

    /// Number of entries currently stored in `StakeHistory`, via `sol_get_sysvar`.
    pub fn count() -> Result<usize> {
        let mut buf = [0u8; HEADER_SIZE];
        syscalls::sysvar_at(&Self::ID, 0, &mut buf)?;
        let count = usize::try_from(u64::from_le_bytes(buf))
            .map_err(|_| ProgramError::InvalidAccountData)?;
        if count > MAX_ENTRIES {
            return Err(ProgramError::InvalidAccountData);
        }
        Ok(count)
    }

    /// Reads the record at `index` via `sol_get_sysvar`, or `Ok(None)` if
    /// `index >= count()`.
    pub fn record_at(index: usize) -> Result<Option<StakeHistoryRecord>> {
        let count = Self::count()?;
        if index >= count {
            return Ok(None);
        }
        Ok(Some(read_record_syscall(index)?))
    }

    /// Looks up the [`StakeHistoryEntry`] for `epoch` via partial
    /// `sol_get_sysvar` reads.
    ///
    /// Probes the contiguous O(1) index (`latest_epoch - epoch`) first and falls
    /// back to binary search if epochs have gaps, verifying the matched epoch
    /// (unlike `solana_stake_history::StakeHistory::get`, which indexes directly
    /// by `latest - epoch` and can return a different epoch's entry on gaps).
    /// Each probe reads the full 32-byte record so a hit avoids an extra syscall.
    pub fn get_entry(epoch: u64) -> Result<Option<StakeHistoryEntry>> {
        let count = Self::count()?;
        if count == 0 {
            return Ok(None);
        }

        // Read the full latest record (index 0): 2 syscalls total on latest hit.
        let latest = read_record_syscall(0)?;
        if epoch > latest.epoch {
            return Ok(None);
        }
        if epoch == latest.epoch {
            return Ok(Some(latest.entry));
        }

        // Contiguous O(1) hint: 3 syscalls total when epochs are consecutive.
        let diff = latest.epoch - epoch;
        if let Ok(hint) = usize::try_from(diff)
            && hint < count
        {
            let hinted = read_record_syscall(hint)?;
            if hinted.epoch == epoch {
                return Ok(Some(hinted.entry));
            }
        }

        // Fallback binary search over `[1..count]` in descending epoch order.
        let mut lo = 1usize;
        let mut hi = count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let rec = read_record_syscall(mid)?;
            match epoch.cmp(&rec.epoch) {
                Ordering::Equal => return Ok(Some(rec.entry)),
                Ordering::Greater => hi = mid,
                Ordering::Less => lo = mid + 1,
            }
        }
        Ok(None)
    }
}

/// Zero-copy view over a validated `StakeHistory` buffer.
#[derive(Clone, Copy, Debug)]
pub struct StakeHistoryView<'a> {
    entries: &'a [u8],
    count: usize,
}

impl<'a> StakeHistoryView<'a> {
    /// Number of `(epoch, entry)` records.
    pub fn len(&self) -> usize {
        self.count
    }

    /// Whether there are zero records.
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Returns the record at `index`, or `None` if out of bounds.
    pub fn get(&self, index: usize) -> Option<StakeHistoryRecord> {
        if index >= self.count {
            return None;
        }
        let start = index * ENTRY_SIZE;
        let slice = self.entries.get(start..start + ENTRY_SIZE)?;
        let buf: [u8; ENTRY_SIZE] = slice.try_into().ok()?;
        Some(decode_record(&buf))
    }

    /// Looks up the [`StakeHistoryEntry`] for `epoch`.
    ///
    /// Assumes descending epoch order, probes the contiguous O(1) index
    /// (`latest_epoch - epoch`) first, and falls back to binary search when
    /// epochs have gaps (verifying epoch equality rather than indexing blindly).
    pub fn get_entry(&self, epoch: u64) -> Option<StakeHistoryEntry> {
        if self.count == 0 {
            return None;
        }
        let latest = self.epoch_at(0)?;
        if epoch > latest {
            return None;
        }
        if epoch == latest {
            return self.get(0).map(|r| r.entry);
        }

        let diff = latest - epoch;
        if let Ok(hint) = usize::try_from(diff)
            && hint < self.count
            && self.epoch_at(hint) == Some(epoch)
        {
            return self.get(hint).map(|r| r.entry);
        }

        let mut lo = 1usize;
        let mut hi = self.count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let mid_epoch = self.epoch_at(mid)?;
            match epoch.cmp(&mid_epoch) {
                Ordering::Equal => return self.get(mid).map(|r| r.entry),
                Ordering::Greater => hi = mid,
                Ordering::Less => lo = mid + 1,
            }
        }
        None
    }

    /// Iterator over all records in descending epoch order.
    pub fn iter(&self) -> StakeHistoryIter<'a> {
        StakeHistoryIter { view: *self, index: 0 }
    }

    #[inline(always)]
    fn epoch_at(&self, index: usize) -> Option<u64> {
        let start = index * ENTRY_SIZE;
        let slice = self.entries.get(start..start + 8)?;
        Some(u64::from_le_bytes([
            slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
        ]))
    }
}

/// Iterator over [`StakeHistoryView`] records.
#[derive(Clone, Debug)]
pub struct StakeHistoryIter<'a> {
    view: StakeHistoryView<'a>,
    index: usize,
}

impl Iterator for StakeHistoryIter<'_> {
    type Item = StakeHistoryRecord;

    fn next(&mut self) -> Option<Self::Item> {
        let item = self.view.get(self.index)?;
        self.index += 1;
        Some(item)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let left = self.view.count - self.index;
        (left, Some(left))
    }
}

impl ExactSizeIterator for StakeHistoryIter<'_> {}

impl Sysvar<StakeHistory> {
    /// Parses the `StakeHistory` account data into a zero-copy view.
    pub fn view(&self) -> Result<StakeHistoryView<'_>> {
        StakeHistory::from_bytes(self.0.data())
    }

    /// Number of records in the account.
    pub fn len(&self) -> Result<usize> {
        Ok(self.view()?.len())
    }

    /// Whether the account holds zero records.
    pub fn is_empty(&self) -> Result<bool> {
        Ok(self.view()?.is_empty())
    }

    /// Record at `index`, or `Ok(None)` if out of bounds.
    pub fn get(&self, index: usize) -> Result<Option<StakeHistoryRecord>> {
        Ok(self.view()?.get(index))
    }

    /// Entry for `epoch`, or `Ok(None)` if absent.
    pub fn get_entry(&self, epoch: u64) -> Result<Option<StakeHistoryEntry>> {
        Ok(self.view()?.get_entry(epoch))
    }
}

#[inline(always)]
fn read_record_syscall(index: usize) -> Result<StakeHistoryRecord> {
    let offset = (HEADER_SIZE + index * ENTRY_SIZE) as u64;
    let mut buf = [0u8; ENTRY_SIZE];
    syscalls::sysvar_at(&StakeHistory::ID, offset, &mut buf)?;
    Ok(decode_record(&buf))
}

#[inline(always)]
fn decode_entry(buf: &[u8; 24]) -> StakeHistoryEntry {
    StakeHistoryEntry {
        effective: u64::from_le_bytes([
            buf[0], buf[1], buf[2], buf[3], buf[4], buf[5], buf[6], buf[7],
        ]),
        activating: u64::from_le_bytes([
            buf[8], buf[9], buf[10], buf[11], buf[12], buf[13], buf[14], buf[15],
        ]),
        deactivating: u64::from_le_bytes([
            buf[16], buf[17], buf[18], buf[19], buf[20], buf[21], buf[22], buf[23],
        ]),
    }
}

#[inline(always)]
fn decode_record(buf: &[u8; ENTRY_SIZE]) -> StakeHistoryRecord {
    let epoch =
        u64::from_le_bytes([buf[0], buf[1], buf[2], buf[3], buf[4], buf[5], buf[6], buf[7]]);
    let entry_bytes: [u8; 24] = [
        buf[8], buf[9], buf[10], buf[11], buf[12], buf[13], buf[14], buf[15], buf[16], buf[17],
        buf[18], buf[19], buf[20], buf[21], buf[22], buf[23], buf[24], buf[25], buf[26], buf[27],
        buf[28], buf[29], buf[30], buf[31],
    ];
    StakeHistoryRecord { epoch, entry: decode_entry(&entry_bytes) }
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;

    use super::*;
    use crate::sysvar::test_hook::with_mock_sysvar;

    fn encode_stake_history(records: &[(u64, StakeHistoryEntry)]) -> Vec<u8> {
        let mut buf = Vec::with_capacity(HEADER_SIZE + records.len() * ENTRY_SIZE);
        buf.extend_from_slice(&(records.len() as u64).to_le_bytes());
        for (epoch, entry) in records {
            buf.extend_from_slice(&epoch.to_le_bytes());
            buf.extend_from_slice(&entry.effective.to_le_bytes());
            buf.extend_from_slice(&entry.activating.to_le_bytes());
            buf.extend_from_slice(&entry.deactivating.to_le_bytes());
        }
        buf
    }

    #[test]
    fn contiguous_and_gapped_lookups_match_between_view_and_syscall() {
        let e10 = StakeHistoryEntry { effective: 1000, activating: 100, deactivating: 10 };
        let e9 = StakeHistoryEntry { effective: 900, activating: 90, deactivating: 9 };
        let e5 = StakeHistoryEntry { effective: 500, activating: 50, deactivating: 5 };
        let e2 = StakeHistoryEntry { effective: 200, activating: 20, deactivating: 2 };
        let records = [(10, e10), (9, e9), (5, e5), (2, e2)];
        let raw = encode_stake_history(&records);

        let view = StakeHistory::from_bytes(&raw).unwrap();
        assert_eq!(view.len(), 4);
        assert!(!view.is_empty());
        assert_eq!(view.get(0), Some(StakeHistoryRecord { epoch: 10, entry: e10 }));
        assert_eq!(view.get(3), Some(StakeHistoryRecord { epoch: 2, entry: e2 }));
        assert_eq!(view.get(4), None);
        assert_eq!(view.iter().count(), 4);
        // Latest (O(1)), contiguous hint (9), binary search fallback (5, 2), and misses.
        assert_eq!(view.get_entry(11), None);
        assert_eq!(view.get_entry(10), Some(e10));
        assert_eq!(view.get_entry(9), Some(e9));
        assert_eq!(view.get_entry(7), None);
        assert_eq!(view.get_entry(5), Some(e5));
        assert_eq!(view.get_entry(2), Some(e2));
        assert_eq!(view.get_entry(0), None);

        with_mock_sysvar(StakeHistory::ID, &raw, || {
            assert_eq!(StakeHistory::count().unwrap(), 4);
            assert_eq!(
                StakeHistory::record_at(0).unwrap(),
                Some(StakeHistoryRecord { epoch: 10, entry: e10 })
            );
            assert_eq!(
                StakeHistory::record_at(3).unwrap(),
                Some(StakeHistoryRecord { epoch: 2, entry: e2 })
            );
            assert_eq!(StakeHistory::record_at(4).unwrap(), None);
            for (epoch, entry) in records {
                assert_eq!(StakeHistory::get_entry(epoch).unwrap(), Some(entry));
            }
            assert_eq!(StakeHistory::get_entry(11).unwrap(), None);
            assert_eq!(StakeHistory::get_entry(7).unwrap(), None);
            assert_eq!(StakeHistory::get_entry(0).unwrap(), None);
        });
    }

    #[test]
    fn empty_and_malformed_stake_history() {
        let empty = encode_stake_history(&[]);
        let view = StakeHistory::from_bytes(&empty).unwrap();
        assert!(view.is_empty());
        assert_eq!(view.get_entry(0), None);
        with_mock_sysvar(StakeHistory::ID, &empty, || {
            assert_eq!(StakeHistory::count().unwrap(), 0);
            assert_eq!(StakeHistory::record_at(0).unwrap(), None);
            assert_eq!(StakeHistory::get_entry(0).unwrap(), None);
        });

        assert_eq!(
            StakeHistory::from_bytes(&[0u8; 7]).unwrap_err(),
            ProgramError::InvalidAccountData
        );
        let mut over = (MAX_ENTRIES as u64 + 1).to_le_bytes().to_vec();
        over.resize(HEADER_SIZE + (MAX_ENTRIES + 1) * ENTRY_SIZE, 0);
        assert_eq!(StakeHistory::from_bytes(&over).unwrap_err(), ProgramError::InvalidAccountData);
        let mut trunc = 2u64.to_le_bytes().to_vec();
        trunc.resize(HEADER_SIZE + ENTRY_SIZE, 0);
        assert_eq!(StakeHistory::from_bytes(&trunc).unwrap_err(), ProgramError::InvalidAccountData);
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;

    #[kani::proof]
    #[kani::unwind(4)]
    fn stake_history_view_never_panics() {
        let len: usize = kani::any();
        kani::assume(len <= HEADER_SIZE + 2 * ENTRY_SIZE);
        let raw: [u8; HEADER_SIZE + 2 * ENTRY_SIZE] = kani::any();
        if let Ok(view) = StakeHistory::from_bytes(&raw[..len]) {
            assert!(view.len() <= 2);
            let idx: usize = kani::any();
            let _ = view.get(idx);
            let epoch: u64 = kani::any();
            let _ = view.get_entry(epoch);
        }
    }

    #[kani::proof]
    fn stake_history_syscall_helpers_never_panic() {
        let count: usize = kani::any();
        kani::assume(count <= 2);
        let idx: usize = kani::any();
        if idx < count {
            let _ = read_record_syscall(idx);
        }
        let epoch: u64 = kani::any();
        if count > 0
            && let Ok(latest) = read_record_syscall(0)
            && epoch < latest.epoch
        {
            let diff = latest.epoch - epoch;
            if let Ok(hint) = usize::try_from(diff)
                && hint < count
            {
                let _ = read_record_syscall(hint);
            }
            let mut lo = 1usize;
            let mut hi = count;
            for _ in 0..2 {
                if lo >= hi {
                    break;
                }
                let mid = lo + (hi - lo) / 2;
                match read_record_syscall(mid) {
                    Ok(rec) => match epoch.cmp(&rec.epoch) {
                        Ordering::Equal => break,
                        Ordering::Greater => hi = mid,
                        Ordering::Less => lo = mid + 1,
                    },
                    Err(_) => break,
                }
            }
        }
    }
}
