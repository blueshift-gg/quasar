//! Deterministic UB regression tests, also run by ordinary `cargo test`.
//! Fixtures own aligned ABI buffers until every account handle is dropped.

use alloc::{string::String, vec, vec::Vec};

use crate::{
    Address, ProgramError,
    account::{Account, Kind},
    input::{Cursor, Header, NOT_DUPLICATE, entry_size},
    remaining::Remaining,
    wrapper::{ProgramId, SystemProgram, UncheckedAccount, Wrapper},
};

pub(super) const OWNER: Address = Address::new_from_array([7; 32]);

/// `duplicates` are compact ABI entries following the full accounts.
/// Handles must only be used inside `run`, while the backing allocation lives.
pub(super) fn with_accounts(
    accounts: &[(u8, &[u8])],
    duplicates: &[u8],
    run: impl FnOnce(&mut Cursor),
) {
    let bytes = 8
        + accounts.iter().map(|(_, data)| entry_size(data.len())).sum::<usize>()
        + duplicates.len() * 8;
    let mut input = vec![0u64; bytes / 8];
    input[0] = (accounts.len() + duplicates.len()) as u64;
    let base = input.as_mut_ptr().cast::<u8>();
    let mut offset = 8;
    for &(key, data) in accounts {
        let header = Header {
            dup: NOT_DUPLICATE,
            is_signer: 1,
            is_writable: 1,
            executable: 1,
            resize_delta: 0,
            key: Address::new_from_array([key; 32]),
            owner: OWNER,
            lamports: 100,
            data_len: data.len() as u64,
        };
        // SAFETY: each aligned entry has a full header, data, reserve and rent epoch.
        unsafe {
            base.add(offset).cast::<Header>().write(header);
            base.add(offset + size_of::<Header>())
                .copy_from_nonoverlapping(data.as_ptr(), data.len());
        }
        offset += entry_size(data.len());
    }
    for &duplicate in duplicates {
        // SAFETY: each duplicate occupies eight initialized bytes in `input`.
        unsafe { base.add(offset).write(duplicate) };
        offset += 8;
    }
    // SAFETY: the buffer follows ABIv1, stays alive through `run`, and has one cursor.
    let mut cursor = unsafe { Cursor::new(base, &SystemProgram::ID) };
    run(&mut cursor);
}

#[derive(zeropod::ZeroPod)]
pub(super) struct Counter {
    pub(super) value: u64,
}

impl Kind for Counter {
    const OWNER: Address = OWNER;
    const DISCRIMINATOR: &'static [u8] = &[9];
    const PROGRAM_OWNED: bool = true;
}

#[test]
fn account_views_alternate_reads_writes_and_reload() {
    // The one-byte discriminator deliberately leaves the u64 unaligned.
    with_accounts(&[(1, &[9, 0, 0, 0, 0, 0, 0, 0, 0])], &[], |cursor| {
        let mut account = cursor.load::<Account<Counter>>(true).unwrap();
        for value in [1, u64::MAX, 0, 42] {
            account.set_value(value).unwrap();
            assert_eq!(account.value(), value);
            assert_eq!(&account.data()[1..], &value.to_le_bytes());
            account.reload().unwrap();
            assert_eq!(account.value(), value);
        }
        account.set_inner(&Counter { value: 123 }).unwrap();
        assert_eq!(account.value(), 123);
    });
}

#[derive(zeropod::ZeroPod)]
struct Dynamic {
    marker: u64,
    #[max_len(16)]
    label: String,
    #[max_len(4)]
    values: Vec<u64>,
}

impl Kind for Dynamic {
    const OWNER: Address = OWNER;
    const DISCRIMINATOR: &'static [u8] = &[9];
    const PROGRAM_OWNED: bool = true;
}

#[test]
fn dynamic_views_shift_the_tail_and_flush_the_length() {
    // A fixed u64 followed by an empty string and vector.
    let mut data = [0; 17];
    data[0] = 9;
    with_accounts(&[(1, &data)], &[], |cursor| {
        let mut account = cursor.load::<Account<Dynamic>>(true).unwrap();
        account.set_marker(u64::MAX).unwrap();
        for label in ["abcdefghijklmnop", "", "é", "short"] {
            account.set_label(label).unwrap();
            account.set_values(&[1, 2, 3, u64::MAX]).unwrap();
            account.flush();
            assert_eq!(account.label(), label);
            assert_eq!(account.marker(), u64::MAX);
            assert_eq!(account.data().len(), 17 + label.len() + 32);
            account.reload().unwrap();
            // Shrinking the string moves the following vector without losing its contents.
            account.set_label("").unwrap();
            account.flush();
            assert_eq!(&account.data()[17..25], &1u64.to_le_bytes());
            assert_eq!(&account.data()[41..49], &u64::MAX.to_le_bytes());
            account.set_values(&[]).unwrap();
            account.flush();
            assert_eq!(account.data().len(), 17);
            assert_eq!(account.marker(), u64::MAX);
        }
    });
}

#[test]
fn resize_uses_only_its_reserve_and_zeroes_regrowth() {
    for len in [0, 1, 7, 8, 9] {
        let data = vec![0xa5; len];
        with_accounts(&[(1, &data), (2, &[0x5a])], &[], |cursor| {
            let mut first = cursor.load::<UncheckedAccount>(true).unwrap();
            let second = cursor.load::<UncheckedAccount>(false).unwrap();
            let entry = first.entry_mut();
            let limit = len + 10 * 1024;
            entry.resize(limit).unwrap();
            assert!(entry.data()[len..].iter().all(|byte| *byte == 0));
            entry.data_mut().fill(0xff);
            entry.resize(0).unwrap();
            entry.resize(limit).unwrap();
            assert!(entry.data().iter().all(|byte| *byte == 0));
            assert_eq!(entry.resize(limit + 1), Err(ProgramError::InvalidRealloc));
            assert_eq!(entry.data().len(), limit);
            // `clear` leaves the growth stale, which only tightens the limit.
            entry.clear();
            assert!(entry.data().is_empty());
            assert_eq!(entry.resize(limit + 1), Err(ProgramError::InvalidRealloc));
            assert_eq!(second.data(), &[0x5a]);
            assert_eq!(second.lamports(), 100);
        });
    }
}

#[test]
fn aliases_are_used_sequentially_and_poison_preserves_provenance() {
    with_accounts(&[(1, &[0; 8])], &[], |cursor| {
        let mut account = cursor.load::<UncheckedAccount>(true).unwrap();
        // SAFETY: accesses through the two handles are sequential, with no live data references.
        let mut alias = unsafe { account.entry().alias() };
        for value in 0..8 {
            alias.set_lamports(value);
            assert_eq!(account.lamports(), value);
            account.entry_mut().data_mut()[0] = value as u8;
            assert_eq!(alias.data()[0], value as u8);
            alias.poison();
            alias.restore();
            assert_eq!(alias.lamports(), value);
        }
    });
}

#[test]
fn remaining_accounts_walk_alignment_boundaries_without_aliasing() {
    for len in 0..16 {
        let data = vec![0xa5; len];
        with_accounts(&[(1, &data), (2, &[0x5a])], &[], |cursor| {
            let mut remaining = Remaining::<UncheckedAccount>::new(cursor, true);
            assert!(cursor.load::<UncheckedAccount>(false).is_err());
            let mut first = remaining.next().unwrap().unwrap();
            let second = remaining.next().unwrap().unwrap();
            first.entry_mut().data_mut().fill(0xff);
            assert_eq!(second.data(), &[0x5a]);
            assert!(remaining.next().is_none());
            assert!(remaining.is_empty());
        });
    }
}

#[test]
fn compact_duplicates_are_rejected_or_skipped_when_optional() {
    with_accounts(&[(1, &[])], &[0], |cursor| {
        let _first = cursor.load::<UncheckedAccount>(true).unwrap();
        assert!(cursor.load::<UncheckedAccount>(true).is_err());
    });
    with_accounts(&[(0, &[])], &[0], |cursor| {
        assert!(cursor.load_optional::<UncheckedAccount>(false).unwrap().is_none());
        assert!(cursor.load_optional::<UncheckedAccount>(false).unwrap().is_none());
        assert!(cursor.is_empty());
    });
}

#[test]
fn instruction_data_reads_the_declared_length_including_empty() {
    for len in [0usize, 1, 7, 8, 9, 32] {
        let mut words = vec![0u64; 1 + len.div_ceil(8)];
        words[0] = len as u64;
        // SAFETY: the data follows its aligned u64 length, with `len` initialized bytes.
        let data = unsafe { crate::input::instruction_data(words.as_ptr().cast::<u8>().add(8)) };
        assert_eq!(data, vec![0; len]);
    }
}

fn with_keyed_accounts(accounts: &[(Address, &[u8])], run: impl FnOnce(&mut Cursor)) {
    let bytes = 8 + accounts.iter().map(|(_, data)| entry_size(data.len())).sum::<usize>();
    let mut input = vec![0u64; bytes / 8];
    input[0] = accounts.len() as u64;
    let base = input.as_mut_ptr().cast::<u8>();
    let mut offset = 8;
    for &(key, data) in accounts {
        let header = Header {
            dup: NOT_DUPLICATE,
            is_signer: 0,
            is_writable: 0,
            executable: 0,
            resize_delta: 0,
            key,
            owner: OWNER,
            lamports: 1,
            data_len: data.len() as u64,
        };
        // SAFETY: each aligned entry has a full header, data, reserve and rent epoch.
        unsafe {
            base.add(offset).cast::<Header>().write(header);
            base.add(offset + size_of::<Header>())
                .copy_from_nonoverlapping(data.as_ptr(), data.len());
        }
        offset += entry_size(data.len());
    }
    // SAFETY: the buffer follows ABIv1, stays alive through `run`, and has one cursor.
    let mut cursor = unsafe { Cursor::new(base, &SystemProgram::ID) };
    run(&mut cursor);
}

#[test]
fn fixed_sysvars_load_in_place_and_reject_bad_length_or_key() {
    use crate::{
        error::Error,
        sysvar::{
            Clock, EpochRewards, EpochSchedule, FixedSysvar, LastRestartSlot, Rent, Sysvar,
            SysvarData, test_hook::with_mock_sysvar,
        },
    };

    let clock = Clock {
        slot: 42,
        epoch_start_timestamp: 100,
        epoch: 3,
        leader_schedule_epoch: 4,
        unix_timestamp: 200,
    };
    let rent = Rent {
        lamports_per_byte_year: 3480,
        exemption_threshold: 2.0f64.to_bits(),
        burn_percent: 50,
    };
    let schedule = EpochSchedule {
        slots_per_epoch: 432_000,
        leader_schedule_slot_offset: 432_000,
        warmup: true,
        first_normal_epoch: 14,
        first_normal_slot: 524_256,
    };
    let rewards = EpochRewards {
        distribution_starting_block_height: 10,
        num_partitions: 64,
        parent_blockhash: [0xCD; 32],
        total_points: 999_999_999_999,
        total_rewards: 500,
        distributed_rewards: 250,
        active: true,
    };
    let restart = LastRestartSlot { last_restart_slot: 777 };

    let clock_bytes = zeropod::to_vec(&clock).unwrap();
    let rent_bytes = zeropod::to_vec(&rent).unwrap();
    let schedule_bytes = zeropod::to_vec(&schedule).unwrap();
    let rewards_bytes = zeropod::to_vec(&rewards).unwrap();
    let restart_bytes = zeropod::to_vec(&restart).unwrap();

    with_keyed_accounts(
        &[
            (Clock::ID, &clock_bytes),
            (Rent::ID, &rent_bytes),
            (EpochSchedule::ID, &schedule_bytes),
            (EpochRewards::ID, &rewards_bytes),
            (LastRestartSlot::ID, &restart_bytes),
        ],
        |cursor| {
            let c = cursor.load::<Sysvar<Clock>>(false).unwrap();
            let r = cursor.load::<Sysvar<Rent>>(false).unwrap();
            let es = cursor.load::<Sysvar<EpochSchedule>>(false).unwrap();
            let er = cursor.load::<Sysvar<EpochRewards>>(false).unwrap();
            let lrs = cursor.load::<Sysvar<LastRestartSlot>>(false).unwrap();
            assert_eq!(c.to_owned(), clock);
            assert_eq!(r.to_owned(), rent);
            assert_eq!(es.to_owned(), schedule);
            assert_eq!(es.get_epoch(524_256), 14);
            assert_eq!(er.to_owned(), rewards);
            assert_eq!(lrs.to_owned(), restart);
        },
    );

    // Wrong length is rejected by the cursor before deref is reachable.
    with_keyed_accounts(&[(EpochRewards::ID, &[0; 80])], |cursor| {
        assert_eq!(
            cursor.load::<Sysvar<EpochRewards>>(false).err(),
            Some(Error::DataLength.into())
        );
    });
    // Wrong key is rejected even with matching length.
    with_keyed_accounts(&[(Address::new_from_array([9; 32]), &restart_bytes)], |cursor| {
        assert_eq!(cursor.load::<Sysvar<LastRestartSlot>>(false).err(), Some(Error::Sysvar.into()));
    });

    // Syscall paths under Miri (including 81-byte EpochRewards).
    assert_eq!(with_mock_sysvar(Clock::ID, &clock_bytes, Clock::get).unwrap(), clock);
    assert_eq!(with_mock_sysvar(Rent::ID, &rent_bytes, Rent::get).unwrap(), rent);
    assert_eq!(
        with_mock_sysvar(EpochSchedule::ID, &schedule_bytes, EpochSchedule::get).unwrap(),
        schedule
    );
    assert_eq!(
        with_mock_sysvar(EpochRewards::ID, &rewards_bytes, EpochRewards::get).unwrap(),
        rewards
    );
    assert_eq!(
        with_mock_sysvar(LastRestartSlot::ID, &restart_bytes, LastRestartSlot::get).unwrap(),
        restart
    );
}

#[test]
fn variable_sysvars_load_in_place_and_through_syscalls_under_miri() {
    use crate::{
        error::Error,
        sysvar::{
            Instructions, SlotHash, SlotHashes, StakeHistory, StakeHistoryEntry,
            StakeHistoryRecord, Sysvar, SysvarData, test_hook::with_mock_sysvar,
        },
    };

    // Build a 1-instruction Instructions buffer.
    let prog = Address::new_from_array([3; 32]);
    let acct = Address::new_from_array([4; 32]);
    let mut ix_bytes = Vec::new();
    ix_bytes.extend_from_slice(&1u16.to_le_bytes()); // num_instructions = 1
    ix_bytes.extend_from_slice(&4u16.to_le_bytes()); // offset[0] = 4
    ix_bytes.extend_from_slice(&1u16.to_le_bytes()); // num_accounts = 1
    ix_bytes.push(0b11); // signer + writable
    ix_bytes.extend_from_slice(acct.as_ref());
    ix_bytes.extend_from_slice(prog.as_ref());
    ix_bytes.extend_from_slice(&3u16.to_le_bytes());
    ix_bytes.extend_from_slice(b"abc");
    ix_bytes.extend_from_slice(&0u16.to_le_bytes()); // current_index = 0

    // Build a 2-entry SlotHashes buffer.
    let mut sh_bytes = Vec::new();
    sh_bytes.extend_from_slice(&2u64.to_le_bytes());
    sh_bytes.extend_from_slice(&200u64.to_le_bytes());
    sh_bytes.extend_from_slice(&[0x22; 32]);
    sh_bytes.extend_from_slice(&100u64.to_le_bytes());
    sh_bytes.extend_from_slice(&[0x11; 32]);

    // Build a 2-entry StakeHistory buffer with a gap (epochs 10 and 7).
    let e10 = StakeHistoryEntry { effective: 1000, activating: 10, deactivating: 1 };
    let e7 = StakeHistoryEntry { effective: 700, activating: 7, deactivating: 0 };
    let mut stake_bytes = Vec::new();
    stake_bytes.extend_from_slice(&2u64.to_le_bytes());
    for (epoch, entry) in [(10u64, e10), (7u64, e7)] {
        stake_bytes.extend_from_slice(&epoch.to_le_bytes());
        stake_bytes.extend_from_slice(&entry.effective.to_le_bytes());
        stake_bytes.extend_from_slice(&entry.activating.to_le_bytes());
        stake_bytes.extend_from_slice(&entry.deactivating.to_le_bytes());
    }

    with_keyed_accounts(
        &[
            (Instructions::ID, &ix_bytes),
            (SlotHashes::ID, &sh_bytes),
            (StakeHistory::ID, &stake_bytes),
        ],
        |cursor| {
            let ixs = cursor.load::<Sysvar<Instructions>>(false).unwrap();
            let sh = cursor.load::<Sysvar<SlotHashes>>(false).unwrap();
            let stake = cursor.load::<Sysvar<StakeHistory>>(false).unwrap();

            assert_eq!(ixs.len().unwrap(), 1);
            assert_eq!(ixs.current_index().unwrap(), 0);
            let cur = ixs.current_instruction().unwrap();
            assert_eq!(*cur.program_id(), prog);
            assert_eq!(cur.data(), b"abc");
            let meta = cur.account_at(0).unwrap();
            assert!(meta.is_signer() && meta.is_writable() && *meta.pubkey() == acct);

            assert_eq!(sh.len().unwrap(), 2);
            assert_eq!(sh.get_hash(200).unwrap(), Some([0x22; 32]));
            assert_eq!(sh.get_hash(100).unwrap(), Some([0x11; 32]));
            assert_eq!(sh.get_hash(150).unwrap(), None);

            assert_eq!(stake.len().unwrap(), 2);
            assert_eq!(stake.get_entry(10).unwrap(), Some(e10));
            assert_eq!(stake.get_entry(7).unwrap(), Some(e7));
            assert_eq!(stake.get_entry(9).unwrap(), None);
        },
    );

    // Wrong key rejected for variable-length sysvars.
    with_keyed_accounts(&[(Address::new_from_array([8; 32]), &ix_bytes)], |cursor| {
        assert_eq!(cursor.load::<Sysvar<Instructions>>(false).err(), Some(Error::Sysvar.into()));
    });

    // Offset syscall reads under Miri.
    with_mock_sysvar(SlotHashes::ID, &sh_bytes, || {
        assert_eq!(SlotHashes::count().unwrap(), 2);
        assert_eq!(
            SlotHashes::entry_at(1).unwrap(),
            Some(SlotHash { slot: 100, hash: [0x11; 32] })
        );
        assert_eq!(SlotHashes::entry_at(2).unwrap(), None);
        assert_eq!(SlotHashes::get_hash(100).unwrap(), Some([0x11; 32]));
        assert_eq!(SlotHashes::get_hash(99).unwrap(), None);
    });
    with_mock_sysvar(StakeHistory::ID, &stake_bytes, || {
        assert_eq!(StakeHistory::count().unwrap(), 2);
        assert_eq!(
            StakeHistory::record_at(1).unwrap(),
            Some(StakeHistoryRecord { epoch: 7, entry: e7 })
        );
        assert_eq!(StakeHistory::record_at(2).unwrap(), None);
        assert_eq!(StakeHistory::get_entry(7).unwrap(), Some(e7));
        assert_eq!(StakeHistory::get_entry(11).unwrap(), None);
    });
}

#[test]
fn zero_claims_fixed_accounts_and_rejects_bad_ones() {
    use crate::{
        account::capacity,
        error::{At, Error},
        system,
    };

    #[derive(zeropod::ZeroPod)]
    struct Wide {
        value: u64,
    }

    impl Kind for Wide {
        const OWNER: Address = OWNER;
        const DISCRIMINATOR: &'static [u8] = &[0, 9];
        const PROGRAM_OWNED: bool = true;
    }

    #[derive(zeropod::ZeroPod)]
    struct Flagged {
        active: bool,
        value: u64,
    }

    impl Kind for Flagged {
        const OWNER: Address = OWNER;
        const DISCRIMINATOR: &'static [u8] = &[7];
        const PROGRAM_OWNED: bool = true;
    }

    // Fixed kind: zeroed account at capacity is claimed, written, and re-claim fails.
    let fixed = vec![0u8; capacity::<Counter>()];
    let mut after_claim = Vec::new();
    with_accounts(&[(1, &fixed)], &[], |cursor| {
        let raw = cursor.load::<UncheckedAccount>(true).unwrap();
        let mut claimed = system::zero::<Counter, _>(raw, &At::UNNAMED).unwrap();
        assert_eq!(claimed.value(), 0);
        claimed.set_value(77).unwrap();
        assert_eq!(claimed.value(), 77);
        assert_eq!(claimed.data()[0], Counter::DISCRIMINATOR[0]);
        after_claim.extend_from_slice(claimed.data());
    });
    with_accounts(&[(1, &after_claim)], &[], |cursor| {
        let raw = cursor.load::<UncheckedAccount>(true).unwrap();
        assert_eq!(
            system::zero::<Counter, _>(raw, &At::UNNAMED).err(),
            Some(ProgramError::AccountAlreadyInitialized)
        );
    });

    // Multi-byte discriminator: both bytes are checked for zero and both are written.
    let zero_wide = vec![0u8; capacity::<Wide>()];
    with_accounts(&[(1, &zero_wide)], &[], |cursor| {
        let raw = cursor.load::<UncheckedAccount>(true).unwrap();
        let claimed = system::zero::<Wide, _>(raw, &At::UNNAMED).unwrap();
        assert_eq!(&claimed.data()[..2], Wide::DISCRIMINATOR);
    });
    for bad_prefix in [[1u8, 0], [0, 1], [0, 9]] {
        let mut nonzero = vec![0u8; capacity::<Wide>()];
        nonzero[..2].copy_from_slice(&bad_prefix);
        with_accounts(&[(1, &nonzero)], &[], |cursor| {
            let raw = cursor.load::<UncheckedAccount>(true).unwrap();
            assert_eq!(
                system::zero::<Wide, _>(raw, &At::UNNAMED).err(),
                Some(ProgramError::AccountAlreadyInitialized)
            );
        });
    }

    // Wrong length (empty, short, long) is rejected with Error::DataLength.
    for len in [0, capacity::<Counter>() - 1, capacity::<Counter>() + 1] {
        let bad = vec![0u8; len];
        with_accounts(&[(1, &bad)], &[], |cursor| {
            let raw = cursor.load::<UncheckedAccount>(true).unwrap();
            assert_eq!(
                system::zero::<Counter, _>(raw, &At::UNNAMED).err(),
                Some(Error::DataLength.into())
            );
        });
    }

    // Zero lamports is rejected with AccountNotRentExempt.
    {
        let data_len = capacity::<Counter>();
        let bytes = 8 + entry_size(data_len);
        let mut input = vec![0u64; bytes / 8];
        input[0] = 1;
        let base = input.as_mut_ptr().cast::<u8>();
        let header = Header {
            dup: NOT_DUPLICATE,
            is_signer: 0,
            is_writable: 1,
            executable: 0,
            resize_delta: 0,
            key: Address::new_from_array([1; 32]),
            owner: OWNER,
            lamports: 0,
            data_len: data_len as u64,
        };
        // SAFETY: aligned buffer holds one entry with zeroed data of `data_len`.
        unsafe { base.add(8).cast::<Header>().write(header) };
        // SAFETY: `input` follows ABIv1 and outlives `cursor`.
        let mut cursor = unsafe { Cursor::new(base, &SystemProgram::ID) };
        let raw = cursor.load::<UncheckedAccount>(true).unwrap();
        assert_eq!(
            system::zero::<Counter, _>(raw, &At::UNNAMED).err(),
            Some(ProgramError::AccountNotRentExempt)
        );
    }

    // Invalid body is rejected BEFORE writing the discriminator (buffer stays zeroed).
    {
        let data_len = capacity::<Flagged>();
        let bytes = 8 + entry_size(data_len);
        let mut input = vec![0u64; bytes / 8];
        input[0] = 1;
        let base = input.as_mut_ptr().cast::<u8>();
        let header = Header {
            dup: NOT_DUPLICATE,
            is_signer: 0,
            is_writable: 1,
            executable: 0,
            resize_delta: 0,
            key: Address::new_from_array([1; 32]),
            owner: OWNER,
            lamports: 100,
            data_len: data_len as u64,
        };
        // SAFETY: aligned buffer holds one entry with `data_len` bytes of data.
        unsafe {
            base.add(8).cast::<Header>().write(header);
            // `bool` byte = 2 is invalid; discriminator byte 0 remains 0.
            *base.add(8 + size_of::<Header>() + 1) = 2;
        }
        // SAFETY: `input` follows ABIv1 and outlives `cursor`.
        let mut cursor = unsafe { Cursor::new(base, &SystemProgram::ID) };
        let raw = cursor.load::<UncheckedAccount>(true).unwrap();
        assert_eq!(
            system::zero::<Flagged, _>(raw, &At::UNNAMED).err(),
            Some(ProgramError::InvalidAccountData)
        );
        // SAFETY: `cursor` and `raw` are gone; inspect the raw discriminator byte.
        let disc = unsafe { *base.add(8 + size_of::<Header>()) };
        assert_eq!(disc, 0, "failed zero claim must not write discriminator");
    }
}
