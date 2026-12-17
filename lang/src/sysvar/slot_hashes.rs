//! The `SlotHashes` sysvar (`solana_slot_hashes::SlotHashes`).

use core::cmp::Ordering;

use zeropod::ZeroPod;

use super::{Sysvar, SysvarData, sealed};
use crate::{Address, ProgramError, Result, syscalls};

const HEADER_SIZE: usize = 8;
const MAX_ENTRIES: usize = 512;
const ENTRY_SIZE: usize = 40;

/// A single `(slot, hash)` entry in [`SlotHashes`], 40 bytes little-endian.
#[derive(ZeroPod, Clone, Copy, Debug, PartialEq, Eq)]
#[zeropod(crate = zeropod)]
pub struct SlotHash {
    pub slot: u64,
    pub hash: [u8; 32],
}

const _: () = assert!(matches!(SlotHash::SIZE, Some(ENTRY_SIZE)));

/// Marker type for the `SlotHashes` sysvar account (`Sysvar<SlotHashes>`) and
/// offset-based syscall lookups.
pub struct SlotHashes;

impl sealed::Sealed for SlotHashes {}

impl SysvarData for SlotHashes {
    const ID: Address = Address::from_str_const("SysvarS1otHashes111111111111111111111111111");
    const LEN: Option<usize> = None;
}

impl SlotHashes {
    /// Maximum number of entries in `SlotHashes` (512).
    pub const MAX_ENTRIES: usize = MAX_ENTRIES;

    /// Serialized byte size of a single `(slot, hash)` entry (40 bytes).
    pub const ENTRY_SIZE: usize = ENTRY_SIZE;

    /// Maximum serialized size of `SlotHashes` (`8 + 512 * 40 = 20_488` bytes).
    pub const MAX_SIZE: usize = HEADER_SIZE + MAX_ENTRIES * ENTRY_SIZE;

    /// Parses a raw `SlotHashes` buffer into a zero-copy view, validating the
    /// entry count and backing slice length once.
    ///
    /// Lookup methods (`position`, `get_hash`) assume entries are sorted in
    /// descending slot order, as maintained by the Solana runtime.
    pub fn from_bytes(data: &[u8]) -> Result<SlotHashesView<'_>> {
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
        Ok(SlotHashesView { entries, count })
    }

    /// Number of entries currently stored in `SlotHashes`, via `sol_get_sysvar`.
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

    /// Reads the entry at `index` via `sol_get_sysvar`, or `Ok(None)` if
    /// `index >= count()`.
    pub fn entry_at(index: usize) -> Result<Option<SlotHash>> {
        let count = Self::count()?;
        if index >= count {
            return Ok(None);
        }
        Ok(Some(read_entry_syscall(index)?))
    }

    /// Binary-searches `SlotHashes` for `slot` via partial `sol_get_sysvar`
    /// reads, returning its 32-byte hash if present.
    ///
    /// Each probe reads the full 40-byte entry so a match avoids an extra
    /// syscall (~100 CU saved on hits at zero extra byte cost per probe).
    pub fn get_hash(slot: u64) -> Result<Option<[u8; 32]>> {
        let mut lo = 0usize;
        let mut hi = Self::count()?;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let entry = read_entry_syscall(mid)?;
            // Entries are sorted in descending slot order.
            match slot.cmp(&entry.slot) {
                Ordering::Equal => return Ok(Some(entry.hash)),
                Ordering::Greater => hi = mid,
                Ordering::Less => lo = mid + 1,
            }
        }
        Ok(None)
    }
}

/// Zero-copy view over a validated `SlotHashes` buffer.
#[derive(Clone, Copy, Debug)]
pub struct SlotHashesView<'a> {
    entries: &'a [u8],
    count: usize,
}

impl<'a> SlotHashesView<'a> {
    /// Number of `(slot, hash)` entries.
    pub fn len(&self) -> usize {
        self.count
    }

    /// Whether there are zero entries.
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Returns the entry at `index`, or `None` if out of bounds.
    pub fn get(&self, index: usize) -> Option<SlotHash> {
        if index >= self.count {
            return None;
        }
        let start = index * ENTRY_SIZE;
        let slice = self.entries.get(start..start + ENTRY_SIZE)?;
        let slot = u64::from_le_bytes([
            slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
        ]);
        let mut hash = [0u8; 32];
        hash.copy_from_slice(&slice[8..ENTRY_SIZE]);
        Some(SlotHash { slot, hash })
    }

    /// Binary-searches descending entries for `slot`, returning its index.
    pub fn position(&self, slot: u64) -> Option<usize> {
        let mut lo = 0usize;
        let mut hi = self.count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let mid_slot = self.slot_at(mid)?;
            match slot.cmp(&mid_slot) {
                Ordering::Equal => return Some(mid),
                Ordering::Greater => hi = mid,
                Ordering::Less => lo = mid + 1,
            }
        }
        None
    }

    /// Binary-searches descending entries for `slot`, returning its hash.
    pub fn get_hash(&self, slot: u64) -> Option<[u8; 32]> {
        let index = self.position(slot)?;
        self.get(index).map(|entry| entry.hash)
    }

    /// Iterator over all entries in descending slot order.
    pub fn iter(&self) -> SlotHashesIter<'a> {
        SlotHashesIter { view: *self, index: 0 }
    }

    #[inline(always)]
    fn slot_at(&self, index: usize) -> Option<u64> {
        let start = index * ENTRY_SIZE;
        let slice = self.entries.get(start..start + 8)?;
        Some(u64::from_le_bytes([
            slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
        ]))
    }
}

/// Iterator over [`SlotHashesView`] entries.
#[derive(Clone, Debug)]
pub struct SlotHashesIter<'a> {
    view: SlotHashesView<'a>,
    index: usize,
}

impl Iterator for SlotHashesIter<'_> {
    type Item = SlotHash;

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

impl ExactSizeIterator for SlotHashesIter<'_> {}

impl Sysvar<SlotHashes> {
    /// Parses the `SlotHashes` account data into a zero-copy view.
    pub fn view(&self) -> Result<SlotHashesView<'_>> {
        SlotHashes::from_bytes(self.0.data())
    }

    /// Number of entries in the account.
    pub fn len(&self) -> Result<usize> {
        Ok(self.view()?.len())
    }

    /// Whether the account holds zero entries.
    pub fn is_empty(&self) -> Result<bool> {
        Ok(self.view()?.is_empty())
    }

    /// Entry at `index`, or `Ok(None)` if out of bounds.
    pub fn get(&self, index: usize) -> Result<Option<SlotHash>> {
        Ok(self.view()?.get(index))
    }

    /// Index of `slot` in the account, or `Ok(None)` if absent.
    pub fn position(&self, slot: u64) -> Result<Option<usize>> {
        Ok(self.view()?.position(slot))
    }

    /// Hash for `slot`, or `Ok(None)` if absent.
    pub fn get_hash(&self, slot: u64) -> Result<Option<[u8; 32]>> {
        Ok(self.view()?.get_hash(slot))
    }
}

#[inline(always)]
fn read_entry_syscall(index: usize) -> Result<SlotHash> {
    let offset = (HEADER_SIZE + index * ENTRY_SIZE) as u64;
    let mut buf = [0u8; ENTRY_SIZE];
    syscalls::sysvar_at(&SlotHashes::ID, offset, &mut buf)?;
    let slot = u64::from_le_bytes([buf[0], buf[1], buf[2], buf[3], buf[4], buf[5], buf[6], buf[7]]);
    let mut hash = [0u8; 32];
    hash.copy_from_slice(&buf[8..ENTRY_SIZE]);
    Ok(SlotHash { slot, hash })
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;

    use super::*;
    use crate::sysvar::test_hook::with_mock_sysvar;

    fn encode_slot_hashes(entries: &[(u64, [u8; 32])]) -> Vec<u8> {
        let mut buf = Vec::with_capacity(HEADER_SIZE + entries.len() * ENTRY_SIZE);
        buf.extend_from_slice(&(entries.len() as u64).to_le_bytes());
        for (slot, hash) in entries {
            buf.extend_from_slice(&slot.to_le_bytes());
            buf.extend_from_slice(hash);
        }
        buf
    }

    #[test]
    fn view_and_syscall_lookups_match() {
        let entries = [(500, [5u8; 32]), (400, [4u8; 32]), (300, [3u8; 32]), (100, [1u8; 32])];
        let raw = encode_slot_hashes(&entries);

        let view = SlotHashes::from_bytes(&raw).unwrap();
        assert_eq!(view.len(), 4);
        assert!(!view.is_empty());
        assert_eq!(view.get(0), Some(SlotHash { slot: 500, hash: [5; 32] }));
        assert_eq!(view.get(3), Some(SlotHash { slot: 100, hash: [1; 32] }));
        assert_eq!(view.get(4), None);
        assert_eq!(view.position(500), Some(0));
        assert_eq!(view.position(300), Some(2));
        assert_eq!(view.position(100), Some(3));
        assert_eq!(view.position(999), None);
        assert_eq!(view.position(250), None);
        assert_eq!(view.position(0), None);
        assert_eq!(view.get_hash(400), Some([4; 32]));
        assert_eq!(view.iter().count(), 4);

        with_mock_sysvar(SlotHashes::ID, &raw, || {
            assert_eq!(SlotHashes::count().unwrap(), 4);
            assert_eq!(
                SlotHashes::entry_at(0).unwrap(),
                Some(SlotHash { slot: 500, hash: [5; 32] })
            );
            assert_eq!(
                SlotHashes::entry_at(3).unwrap(),
                Some(SlotHash { slot: 100, hash: [1; 32] })
            );
            assert_eq!(SlotHashes::entry_at(4).unwrap(), None);
            for (slot, hash) in entries {
                assert_eq!(SlotHashes::get_hash(slot).unwrap(), Some(hash));
            }
            assert_eq!(SlotHashes::get_hash(501).unwrap(), None);
            assert_eq!(SlotHashes::get_hash(350).unwrap(), None);
            assert_eq!(SlotHashes::get_hash(0).unwrap(), None);
        });
    }

    #[test]
    fn empty_and_malformed_slot_hashes() {
        let empty = encode_slot_hashes(&[]);
        let view = SlotHashes::from_bytes(&empty).unwrap();
        assert!(view.is_empty());
        assert_eq!(view.get_hash(0), None);
        with_mock_sysvar(SlotHashes::ID, &empty, || {
            assert_eq!(SlotHashes::count().unwrap(), 0);
            assert_eq!(SlotHashes::entry_at(0).unwrap(), None);
            assert_eq!(SlotHashes::get_hash(0).unwrap(), None);
        });

        // Too short for header.
        assert_eq!(
            SlotHashes::from_bytes(&[0u8; 7]).unwrap_err(),
            ProgramError::InvalidAccountData
        );
        // Count exceeds MAX_ENTRIES.
        let mut over = (MAX_ENTRIES as u64 + 1).to_le_bytes().to_vec();
        over.resize(HEADER_SIZE + (MAX_ENTRIES + 1) * ENTRY_SIZE, 0);
        assert_eq!(SlotHashes::from_bytes(&over).unwrap_err(), ProgramError::InvalidAccountData);
        // Truncated body.
        let mut trunc = 2u64.to_le_bytes().to_vec();
        trunc.resize(HEADER_SIZE + ENTRY_SIZE, 0);
        assert_eq!(SlotHashes::from_bytes(&trunc).unwrap_err(), ProgramError::InvalidAccountData);
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;

    #[kani::proof]
    #[kani::unwind(4)]
    fn slot_hashes_view_never_panics() {
        let len: usize = kani::any();
        kani::assume(len <= HEADER_SIZE + 2 * ENTRY_SIZE);
        let raw: [u8; HEADER_SIZE + 2 * ENTRY_SIZE] = kani::any();
        if let Ok(view) = SlotHashes::from_bytes(&raw[..len]) {
            assert!(view.len() <= 2);
            let idx: usize = kani::any();
            let _ = view.get(idx);
            let slot: u64 = kani::any();
            let _ = view.get_hash(slot);
        }
    }

    #[kani::proof]
    fn slot_hashes_syscall_helpers_never_panic() {
        let count: usize = kani::any();
        kani::assume(count <= 2);
        let idx: usize = kani::any();
        if idx < count {
            let _ = read_entry_syscall(idx);
        }
        let slot: u64 = kani::any();
        let mut lo = 0usize;
        let mut hi = count;
        for _ in 0..2 {
            if lo >= hi {
                break;
            }
            let mid = lo + (hi - lo) / 2;
            match read_entry_syscall(mid) {
                Ok(entry) => match slot.cmp(&entry.slot) {
                    Ordering::Equal => break,
                    Ordering::Greater => hi = mid,
                    Ordering::Less => lo = mid + 1,
                },
                Err(_) => break,
            }
        }
    }
}
