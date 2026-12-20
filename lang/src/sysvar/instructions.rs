//! The `Instructions` sysvar (`solana_instructions_sysvar`).
//!
//! Account-only: the Solana runtime does not expose `Instructions` through
//! `sol_get_sysvar`, so `Instructions` implements [`SysvarData`] but not
//! [`FixedSysvar`].

use super::{Sysvar, SysvarData, sealed};
use crate::{Address, ProgramError, Result};

const HEADER_COUNT_SIZE: usize = 2;
const TRAILER_INDEX_SIZE: usize = 2;
const MIN_DATA_LEN: usize = HEADER_COUNT_SIZE + TRAILER_INDEX_SIZE;
const ACCOUNT_META_SIZE: usize = 1 + 32;
const IS_SIGNER_FLAG: u8 = 0b0000_0001;
const IS_WRITABLE_FLAG: u8 = 0b0000_0010;

/// Marker type for the `Instructions` sysvar account (`Sysvar<Instructions>`).
///
/// The `Instructions` sysvar is variable-length and account-only; pass the
/// sysvar account to an instruction via `Sysvar<Instructions>` or parse a raw
/// byte buffer with [`Instructions::from_bytes`].
pub struct Instructions;

impl sealed::Sealed for Instructions {}

impl SysvarData for Instructions {
    const ID: Address = Address::from_str_const("Sysvar1nstructions1111111111111111111111111");
    const LEN: Option<usize> = None;
}

impl Instructions {
    /// Parses a raw `Instructions` sysvar buffer, validating the header length
    /// and trailing `current_index` slot.
    pub fn from_bytes(data: &[u8]) -> Result<InstructionsView<'_>> {
        if data.len() < MIN_DATA_LEN {
            return Err(ProgramError::InvalidAccountData);
        }
        let body_len = data.len() - TRAILER_INDEX_SIZE;
        let body = &data[..body_len];
        let num_instructions = usize::from(read_u16(body, 0)?);
        let header_end = num_instructions
            .checked_mul(2)
            .and_then(|n| n.checked_add(HEADER_COUNT_SIZE))
            .ok_or(ProgramError::InvalidAccountData)?;
        if header_end > body.len() {
            return Err(ProgramError::InvalidAccountData);
        }
        Ok(InstructionsView { data, body, num_instructions, header_end })
    }
}

/// Zero-copy view over a validated `Instructions` sysvar buffer.
#[derive(Clone, Copy, Debug)]
pub struct InstructionsView<'a> {
    data: &'a [u8],
    body: &'a [u8],
    num_instructions: usize,
    header_end: usize,
}

impl<'a> InstructionsView<'a> {
    /// Number of top-level instructions in the transaction.
    pub fn len(&self) -> usize {
        self.num_instructions
    }

    /// Whether the transaction contains zero instructions.
    pub fn is_empty(&self) -> bool {
        self.num_instructions == 0
    }

    /// Index of the currently executing top-level instruction (last two bytes).
    pub fn current_index(&self) -> u16 {
        let start = self.data.len() - TRAILER_INDEX_SIZE;
        u16::from_le_bytes([self.data[start], self.data[start + 1]])
    }

    /// Loads the instruction at `index`, validating that its offset and
    /// immediate neighboring offset-table entries (`index - 1`, `index + 1`)
    /// are strictly increasing, follow the offset table, and stay strictly
    /// before the next record and the 2-byte `current_index` trailer.
    ///
    /// Validation is O(1) and local to `index` (it does not scan unrelated
    /// entries in the table), and undeclared trailing bytes within a record
    /// are ignored, matching Agave's parser semantics.
    pub fn instruction_at(&self, index: usize) -> Result<IntrospectedInstruction<'a>> {
        if index >= self.num_instructions {
            return Err(ProgramError::InvalidArgument);
        }
        let offset_pos = HEADER_COUNT_SIZE + index * 2;
        let start = usize::from(read_u16(self.body, offset_pos)?);
        if start < self.header_end || start > self.body.len() {
            return Err(ProgramError::InvalidAccountData);
        }
        if index > 0 {
            let prev_start = usize::from(read_u16(self.body, offset_pos - 2)?);
            if prev_start < self.header_end || prev_start >= start {
                return Err(ProgramError::InvalidAccountData);
            }
        }
        let record_end = if index + 1 < self.num_instructions {
            let next_start = usize::from(read_u16(self.body, offset_pos + 2)?);
            if next_start <= start || next_start > self.body.len() {
                return Err(ProgramError::InvalidAccountData);
            }
            next_start
        } else {
            self.body.len()
        };
        let record = &self.body[start..record_end];

        let num_accounts = usize::from(read_u16(record, 0)?);
        let accounts_len =
            num_accounts.checked_mul(ACCOUNT_META_SIZE).ok_or(ProgramError::InvalidAccountData)?;
        let accounts_end =
            2usize.checked_add(accounts_len).ok_or(ProgramError::InvalidAccountData)?;
        let accounts_bytes = record.get(2..accounts_end).ok_or(ProgramError::InvalidAccountData)?;

        let program_id_end =
            accounts_end.checked_add(32).ok_or(ProgramError::InvalidAccountData)?;
        let program_id_slice =
            record.get(accounts_end..program_id_end).ok_or(ProgramError::InvalidAccountData)?;
        let program_id_bytes: [u8; 32] =
            program_id_slice.try_into().map_err(|_| ProgramError::InvalidAccountData)?;

        let data_len = usize::from(read_u16(record, program_id_end)?);
        let data_start = program_id_end.checked_add(2).ok_or(ProgramError::InvalidAccountData)?;
        let data_end = data_start.checked_add(data_len).ok_or(ProgramError::InvalidAccountData)?;
        let data = record.get(data_start..data_end).ok_or(ProgramError::InvalidAccountData)?;

        Ok(IntrospectedInstruction {
            program_id: Address::new_from_array(program_id_bytes),
            accounts_bytes,
            num_accounts,
            data,
        })
    }

    /// Loads an instruction at `current_index + offset`.
    ///
    /// Returns `InvalidAccountData` if the stored `current_index` is out of
    /// range (`>= len()`), and `InvalidArgument` if the target index is out of
    /// range or overflows.
    pub fn instruction_relative(&self, offset: i64) -> Result<IntrospectedInstruction<'a>> {
        let current = self.current_index();
        if usize::from(current) >= self.num_instructions {
            return Err(ProgramError::InvalidAccountData);
        }
        let target = i64::from(current).checked_add(offset).ok_or(ProgramError::InvalidArgument)?;
        let target = usize::try_from(target).map_err(|_| ProgramError::InvalidArgument)?;
        self.instruction_at(target)
    }

    /// Loads the currently executing top-level instruction (`offset = 0`).
    pub fn current_instruction(&self) -> Result<IntrospectedInstruction<'a>> {
        self.instruction_relative(0)
    }
}

/// A single instruction introspected from the `Instructions` sysvar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IntrospectedInstruction<'a> {
    program_id: Address,
    accounts_bytes: &'a [u8],
    num_accounts: usize,
    data: &'a [u8],
}

impl<'a> IntrospectedInstruction<'a> {
    /// Program invoked by this instruction.
    pub fn program_id(&self) -> &Address {
        &self.program_id
    }

    /// Raw instruction data bytes.
    pub fn data(&self) -> &'a [u8] {
        self.data
    }

    /// Number of account metas passed to this instruction.
    pub fn num_accounts(&self) -> usize {
        self.num_accounts
    }

    /// Account meta at `index`, or `None` if out of bounds.
    pub fn account_at(&self, index: usize) -> Option<IntrospectedAccountMeta> {
        if index >= self.num_accounts {
            return None;
        }
        let start = index * ACCOUNT_META_SIZE;
        let slice = self.accounts_bytes.get(start..start + ACCOUNT_META_SIZE)?;
        let flags = slice[0];
        let pubkey_bytes: [u8; 32] = slice[1..ACCOUNT_META_SIZE].try_into().ok()?;
        Some(IntrospectedAccountMeta { flags, pubkey: Address::new_from_array(pubkey_bytes) })
    }

    /// Iterator over every account meta in this instruction.
    pub fn accounts(&self) -> IntrospectedAccountMetas<'a> {
        IntrospectedAccountMetas { bytes: self.accounts_bytes, index: 0, len: self.num_accounts }
    }
}

/// An account meta inside an [`IntrospectedInstruction`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IntrospectedAccountMeta {
    flags: u8,
    pubkey: Address,
}

impl IntrospectedAccountMeta {
    /// Raw flag byte (bit 0 = signer, bit 1 = writable).
    pub fn flags(&self) -> u8 {
        self.flags
    }

    /// Whether the account signed the transaction.
    pub fn is_signer(&self) -> bool {
        (self.flags & IS_SIGNER_FLAG) != 0
    }

    /// Whether the account is writable in the transaction.
    pub fn is_writable(&self) -> bool {
        (self.flags & IS_WRITABLE_FLAG) != 0
    }

    /// Account address.
    pub fn pubkey(&self) -> &Address {
        &self.pubkey
    }
}

/// Iterator over the account metas of an [`IntrospectedInstruction`].
#[derive(Clone, Debug)]
pub struct IntrospectedAccountMetas<'a> {
    bytes: &'a [u8],
    index: usize,
    len: usize,
}

impl Iterator for IntrospectedAccountMetas<'_> {
    type Item = IntrospectedAccountMeta;

    fn next(&mut self) -> Option<Self::Item> {
        if self.index >= self.len {
            return None;
        }
        let start = self.index * ACCOUNT_META_SIZE;
        let slice = self.bytes.get(start..start + ACCOUNT_META_SIZE)?;
        let flags = slice[0];
        let pubkey_bytes: [u8; 32] = slice[1..ACCOUNT_META_SIZE].try_into().ok()?;
        self.index += 1;
        Some(IntrospectedAccountMeta { flags, pubkey: Address::new_from_array(pubkey_bytes) })
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let left = self.len - self.index;
        (left, Some(left))
    }
}

impl ExactSizeIterator for IntrospectedAccountMetas<'_> {}

impl Sysvar<Instructions> {
    /// Parses the `Instructions` account data into a zero-copy view.
    pub fn view(&self) -> Result<InstructionsView<'_>> {
        Instructions::from_bytes(self.0.data())
    }

    /// Number of top-level instructions in the transaction.
    pub fn len(&self) -> Result<usize> {
        Ok(self.view()?.len())
    }

    /// Whether the transaction contains zero instructions.
    pub fn is_empty(&self) -> Result<bool> {
        Ok(self.view()?.is_empty())
    }

    /// Index of the currently executing top-level instruction.
    pub fn current_index(&self) -> Result<u16> {
        Ok(self.view()?.current_index())
    }

    /// Loads the instruction at `index`.
    pub fn instruction_at(&self, index: usize) -> Result<IntrospectedInstruction<'_>> {
        self.view()?.instruction_at(index)
    }

    /// Loads the instruction at `current_index + offset`.
    pub fn instruction_relative(&self, offset: i64) -> Result<IntrospectedInstruction<'_>> {
        self.view()?.instruction_relative(offset)
    }

    /// Loads the currently executing top-level instruction.
    pub fn current_instruction(&self) -> Result<IntrospectedInstruction<'_>> {
        self.view()?.current_instruction()
    }
}

#[inline(always)]
fn read_u16(bytes: &[u8], offset: usize) -> Result<u16> {
    let end = offset.checked_add(2).ok_or(ProgramError::InvalidAccountData)?;
    let slice = bytes.get(offset..end).ok_or(ProgramError::InvalidAccountData)?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

#[cfg(test)]
mod tests {
    use alloc::{vec, vec::Vec};

    use super::*;

    type RawMeta = (bool, bool, Address);
    type RawInstruction<'a> = (Address, &'a [RawMeta], &'a [u8]);

    fn encode_instructions(ixs: &[RawInstruction<'_>], current_index: u16) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(&(ixs.len() as u16).to_le_bytes());
        let offsets_pos = buf.len();
        buf.resize(offsets_pos + ixs.len() * 2, 0);
        for (i, (program_id, metas, data)) in ixs.iter().enumerate() {
            let start = buf.len() as u16;
            buf[offsets_pos + i * 2..offsets_pos + i * 2 + 2].copy_from_slice(&start.to_le_bytes());
            buf.extend_from_slice(&(metas.len() as u16).to_le_bytes());
            for (is_signer, is_writable, key) in *metas {
                let flags = u8::from(*is_signer) | (u8::from(*is_writable) << 1);
                buf.push(flags);
                buf.extend_from_slice(key.as_ref());
            }
            buf.extend_from_slice(program_id.as_ref());
            buf.extend_from_slice(&(data.len() as u16).to_le_bytes());
            buf.extend_from_slice(data);
        }
        buf.extend_from_slice(&current_index.to_le_bytes());
        buf
    }

    #[test]
    fn round_trip_multi_instruction_buffer() {
        let prog0 = Address::new_from_array([1; 32]);
        let prog1 = Address::new_from_array([2; 32]);
        let acc0 = Address::new_from_array([10; 32]);
        let acc1 = Address::new_from_array([11; 32]);
        let raw = encode_instructions(
            &[
                (prog0, &[(true, false, acc0), (false, true, acc1)], b"hello"),
                (prog1, &[(true, true, acc1)], b"world!"),
            ],
            1,
        );

        let view = Instructions::from_bytes(&raw).unwrap();
        assert_eq!(view.len(), 2);
        assert!(!view.is_empty());
        assert_eq!(view.current_index(), 1);

        let ix0 = view.instruction_at(0).unwrap();
        assert_eq!(*ix0.program_id(), prog0);
        assert_eq!(ix0.data(), b"hello");
        assert_eq!(ix0.num_accounts(), 2);
        let metas: Vec<_> = ix0.accounts().collect();
        assert_eq!(metas.len(), 2);
        assert!(metas[0].is_signer() && !metas[0].is_writable() && *metas[0].pubkey() == acc0);
        assert!(!metas[1].is_signer() && metas[1].is_writable() && *metas[1].pubkey() == acc1);
        assert_eq!(ix0.account_at(2), None);

        let cur = view.current_instruction().unwrap();
        assert_eq!(*cur.program_id(), prog1);
        assert_eq!(cur.data(), b"world!");
        let prev = view.instruction_relative(-1).unwrap();
        assert_eq!(*prev.program_id(), prog0);

        assert_eq!(view.instruction_at(2), Err(ProgramError::InvalidArgument));
        assert_eq!(view.instruction_relative(1), Err(ProgramError::InvalidArgument));
        assert_eq!(view.instruction_relative(-2), Err(ProgramError::InvalidArgument));
        assert_eq!(view.instruction_relative(i64::MIN), Err(ProgramError::InvalidArgument));
    }

    #[test]
    fn rejects_empty_truncated_and_malformed_buffers() {
        // Fewer than 4 bytes (must hold num_instructions + current_index).
        for len in 0..4 {
            assert_eq!(
                Instructions::from_bytes(&vec![0u8; len]).unwrap_err(),
                ProgramError::InvalidAccountData
            );
        }

        // Valid empty buffer: 0 instructions, current_index = 0.
        let empty = [0u8, 0, 0, 0];
        let view = Instructions::from_bytes(&empty).unwrap();
        assert!(view.is_empty());
        assert_eq!(view.current_index(), 0);
        assert_eq!(view.instruction_at(0), Err(ProgramError::InvalidArgument));
        assert_eq!(view.current_instruction(), Err(ProgramError::InvalidAccountData));

        // Out-of-range current_index must not resolve via negative relative offset.
        let prog = Address::new_from_array([7; 32]);
        let bad_current = encode_instructions(&[(prog, &[], b"a"), (prog, &[], b"b")], 2);
        let view = Instructions::from_bytes(&bad_current).unwrap();
        assert_eq!(view.current_index(), 2);
        assert_eq!(view.instruction_relative(-1), Err(ProgramError::InvalidAccountData));

        // Truncated last record whose declared payload would spill into the 2-byte trailer.
        let mut spilled = encode_instructions(&[(prog, &[], b"abcd")], 0);
        // Declared data_len is 4; inflate to 6 so it would consume the 2-byte trailer.
        let data_len_pos = spilled.len() - 2 - 4 - 2;
        spilled[data_len_pos..data_len_pos + 2].copy_from_slice(&6u16.to_le_bytes());
        let view = Instructions::from_bytes(&spilled).unwrap();
        assert_eq!(view.instruction_at(0), Err(ProgramError::InvalidAccountData));

        // Inflated first record cannot read across into the second instruction.
        let mut cross = encode_instructions(&[(prog, &[], b"aa"), (prog, &[], b"bb")], 0);
        let first_start = u16::from_le_bytes([cross[2], cross[3]]) as usize;
        let first_data_len_pos = first_start + 2 + 32;
        cross[first_data_len_pos..first_data_len_pos + 2].copy_from_slice(&20u16.to_le_bytes());
        let view = Instructions::from_bytes(&cross).unwrap();
        assert_eq!(view.instruction_at(0), Err(ProgramError::InvalidAccountData));

        // Duplicate and reversed offsets are rejected for every index (including the last).
        let mut dup = encode_instructions(&[(prog, &[], b"a"), (prog, &[], b"b")], 0);
        let second_start = [dup[4], dup[5]];
        dup[2..4].copy_from_slice(&second_start);
        let dup_view = Instructions::from_bytes(&dup).unwrap();
        assert_eq!(dup_view.instruction_at(0), Err(ProgramError::InvalidAccountData));
        assert_eq!(dup_view.instruction_at(1), Err(ProgramError::InvalidAccountData));

        let mut reversed = encode_instructions(&[(prog, &[], b"a"), (prog, &[], b"b")], 0);
        let s0 = [reversed[2], reversed[3]];
        let s1 = [reversed[4], reversed[5]];
        reversed[2..4].copy_from_slice(&s1);
        reversed[4..6].copy_from_slice(&s0);
        let reversed_view = Instructions::from_bytes(&reversed).unwrap();
        assert_eq!(reversed_view.instruction_at(0), Err(ProgramError::InvalidAccountData));
        assert_eq!(reversed_view.instruction_at(1), Err(ProgramError::InvalidAccountData));

        // Three-entry table with a reversed trailing pair: indices touching the reversal fail.
        let mut three =
            encode_instructions(&[(prog, &[], b"a"), (prog, &[], b"b"), (prog, &[], b"c")], 0);
        let o1 = [three[4], three[5]];
        let o2 = [three[6], three[7]];
        three[4..6].copy_from_slice(&o2);
        three[6..8].copy_from_slice(&o1);
        let three_view = Instructions::from_bytes(&three).unwrap();
        assert_eq!(three_view.instruction_at(1), Err(ProgramError::InvalidAccountData));
        assert_eq!(three_view.instruction_at(2), Err(ProgramError::InvalidAccountData));

        // Offset pointing inside header table.
        let mut in_header = encode_instructions(&[(prog, &[], b"a")], 0);
        in_header[2..4].copy_from_slice(&2u16.to_le_bytes());
        assert_eq!(
            Instructions::from_bytes(&in_header).unwrap().instruction_at(0),
            Err(ProgramError::InvalidAccountData)
        );
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;

    #[kani::proof]
    #[kani::unwind(3)]
    fn instructions_parser_never_panics_and_respects_trailer() {
        // 80 bytes fits a complete instruction with 1 account meta (2 + 2 + 2 + 33 + 32 + 2 + 1 + 2 = 76).
        let len: usize = kani::any();
        kani::assume(len <= 80);
        let raw: [u8; 80] = kani::any();
        let data = &raw[..len];

        if let Ok(view) = Instructions::from_bytes(data) {
            let base = data.as_ptr() as usize;
            let body_end = base + (data.len() - TRAILER_INDEX_SIZE);
            let header_end = base + view.header_end;

            let idx: usize = kani::any();
            if let Ok(ix) = view.instruction_at(idx) {
                let d = ix.data();
                if !d.is_empty() {
                    let start = d.as_ptr() as usize;
                    let end = start + d.len();
                    assert!(start >= header_end && end <= body_end);
                }
                let acct_idx: usize = kani::any();
                let _ = ix.account_at(acct_idx);
                let mut iter = ix.accounts();
                let _ = iter.next();
            }

            let offset: i64 = kani::any();
            let _ = view.instruction_relative(offset);
        }
    }
}
