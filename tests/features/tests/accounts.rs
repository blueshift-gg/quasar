use features::{Amount, By, Counter, ID, Profile, VaultV1, VaultV2};
use quasar_lang::{Address, ProgramError, account::Kind, error::Error, zeropod};
use quasar_test::Test;

fn counter(count: u64) -> Counter {
    Counter { count, authority: Address::new_from_array([1; 32]) }
}

/// The bytes a valid counter account holds.
fn counter_data() -> Vec<u8> {
    [Counter::DISCRIMINATOR, &zeropod::to_vec(&counter(0)).unwrap()].concat()
}

#[test]
fn an_account_owned_by_another_program_is_rejected() {
    let mut t = Test::new(ID, "features");
    let data = counter_data();
    let key = t.account_with(Address::new_unique(), t.rent(data.len()), data);

    t.run(features::increment::instruction(key, By { by: 1 })).fails(ProgramError::IllegalOwner);
}

#[test]
fn an_account_of_the_wrong_length_is_rejected() {
    let mut t = Test::new(ID, "features");
    let mut data = counter_data();
    data.push(0);
    let key = t.account_with(ID, t.rent(data.len()), data);

    t.run(features::increment::instruction(key, By { by: 1 })).fails(Error::DataLength);
}

#[test]
fn an_account_with_another_discriminator_is_rejected() {
    let mut t = Test::new(ID, "features");
    let mut data = counter_data();
    data[0] = 2;
    let key = t.account_with(ID, t.rent(data.len()), data);

    t.run(features::increment::instruction(key, By { by: 1 })).fails(Error::Discriminator);
}

#[test]
fn a_read_only_account_is_rejected_where_mut_is_declared() {
    let mut t = Test::new(ID, "features");
    let key = t.account(&counter(0));
    let mut ix = features::increment::instruction(key, By { by: 1 });
    ix.accounts[0].is_writable = false;

    t.run(ix).fails(ProgramError::Immutable);
}

#[test]
fn a_program_owned_account_is_written_in_place_as_its_discriminator_then_its_fields() {
    let mut t = Test::new(ID, "features");
    let key = t.account(&counter(40));

    t.run(features::increment::instruction(key, By { by: 2 })).succeeds();

    let expected = [[1].as_slice(), &42u64.to_le_bytes(), &[1; 32]].concat();
    assert_eq!(t.data(&key), expected);
}

#[test]
fn a_system_account_must_be_owned_by_the_system_program() {
    let mut t = Test::new(ID, "features");
    let wallet = t.wallet(1_000_000);
    let counter = t.account(&counter(0));

    t.run(features::wallet::instruction(wallet, ())).succeeds();
    t.run(features::wallet::instruction(counter, ())).fails(ProgramError::IllegalOwner);
}

#[test]
fn a_call_reaches_only_its_program() {
    let mut t = Test::new(ID, "features");
    t.add_program(callee::ID, "callee");
    let from = t.wallet(1_000_000);
    let to = t.wallet(0);
    let not_executable = t.wallet(0);

    t.run(features::fund::instruction((from, to, not_executable), Amount { amount: 1 }))
        .fails(Error::NotExecutable);
    // Another program in its place is not called: the call names the System
    // Program, which the runtime does not find among the accounts.
    t.run(features::fund::instruction((from, to, callee::ID), Amount { amount: 1 }))
        .fails(ProgramError::NotEnoughAccountKeys);
}

#[test]
fn remaining_accounts_are_each_checked_as_declared() {
    let mut t = Test::new(ID, "features");
    let signers = vec![t.wallet(1_000_000), t.wallet(1_000_000)];

    assert_eq!(t.run(features::signers::instruction(signers.clone(), ())).return_data(), [2]);

    let mut unsigned = features::signers::instruction(signers.clone(), ());
    unsigned.accounts[1].is_signer = false;
    t.run(unsigned).fails(ProgramError::MissingRequiredSignature);

    let mut read_only = features::signers::instruction(signers, ());
    read_only.accounts[1].is_writable = false;
    t.run(read_only).fails(ProgramError::Immutable);
}

#[test]
fn sysvars_read_in_place_and_by_syscall_match_the_runtime() {
    let mut t = Test::new(ID, "features");
    t.runtime().sysvars.warp_to_slot(1_234);
    let clock = t.runtime().sysvars.clock.clone();
    let accounts = [
        t.runtime().sysvars.keyed_account_for_clock_sysvar(),
        t.runtime().sysvars.keyed_account_for_rent_sysvar(),
    ];
    let [clock_key, rent_key] =
        accounts.map(|(key, account)| t.set(key, account.owner, account.lamports, account.data));

    let report = t
        .run(features::sysvars::instruction((clock_key, rent_key), ()))
        .succeeds()
        .return_data()
        .to_vec();

    let expected = [
        clock.slot.to_le_bytes(),
        clock.epoch_start_timestamp.to_le_bytes(),
        clock.epoch.to_le_bytes(),
        clock.leader_schedule_epoch.to_le_bytes(),
        clock.unix_timestamp.to_le_bytes(),
    ]
    .concat();
    assert_eq!(report[..40], expected);
    assert_eq!(report[40], 1, "`get` reads what the accounts hold");
    assert_eq!(report[41..], t.rent(41).to_le_bytes());

    let not_the_clock = t.account_with(Address::default(), 1_000_000, vec![0; 40]);
    t.run(features::sysvars::instruction((not_the_clock, rent_key), ())).fails(Error::Sysvar);
}

#[test]
fn extended_sysvars_read_in_place_and_by_syscall_match_the_runtime() {
    use quasar_lang::sysvar::{
        EpochRewards, EpochSchedule, Instructions, LastRestartSlot, SlotHashes, StakeHistory,
        SysvarData,
    };

    let mut t = Test::new(ID, "features");
    {
        let sysvars = &mut t.runtime().sysvars;
        // Mainnet-like warmup EpochSchedule (432_000 slots/epoch, first normal epoch 14 @ slot 524_256).
        sysvars.epoch_schedule.slots_per_epoch = 432_000;
        sysvars.epoch_schedule.leader_schedule_slot_offset = 432_000;
        sysvars.epoch_schedule.warmup = true;
        sysvars.epoch_schedule.first_normal_epoch = 14;
        sysvars.epoch_schedule.first_normal_slot = 524_256;

        // Populated 81-byte EpochRewards.
        sysvars.epoch_rewards.distribution_starting_block_height = 250_000_000;
        sysvars.epoch_rewards.num_partitions = 4096;
        sysvars.epoch_rewards.parent_blockhash = [0xAB; 32].into();
        sysvars.epoch_rewards.total_points = 0x0123_4567_89AB_CDEF_FEDC_BA98_7654_3210;
        sysvars.epoch_rewards.total_rewards = 500_000_000_000;
        sysvars.epoch_rewards.distributed_rewards = 250_000_000_000;
        sysvars.epoch_rewards.active = true;

        // Populated LastRestartSlot.
        sysvars.last_restart_slot.last_restart_slot = 987_654_321;

        // Partially filled SlotHashes (descending order maintained by add()).
        sysvars.slot_hashes.add(500, [0x55; 32].into());
        sysvars.slot_hashes.add(300, [0x33; 32].into());
        sysvars.slot_hashes.add(100, [0x11; 32].into());

        // Partially filled StakeHistory with both contiguous (10, 9) and gapped (4) epochs.
        sysvars.stake_history.add(10, Default::default());
        let mut e10 = sysvars.stake_history.get(10).unwrap().clone();
        e10.effective = 1_000;
        e10.activating = 100;
        e10.deactivating = 10;
        let mut e9 = e10.clone();
        e9.effective = 900;
        e9.activating = 90;
        e9.deactivating = 9;
        let mut e4 = e10.clone();
        e4.effective = 400;
        e4.activating = 40;
        e4.deactivating = 4;
        sysvars.stake_history.add(10, e10);
        sysvars.stake_history.add(9, e9);
        sysvars.stake_history.add(4, e4);
    }

    let expected_epoch = t.runtime().sysvars.epoch_schedule.get_epoch(524_256 + 100);
    let expected_leader_epoch = t.runtime().sysvars.epoch_schedule.get_leader_schedule_epoch(100);

    let accounts = [
        t.runtime().sysvars.keyed_account_for_epoch_schedule_sysvar(),
        t.runtime().sysvars.keyed_account_for_epoch_rewards_sysvar(),
        t.runtime().sysvars.keyed_account_for_last_restart_slot_sysvar(),
        t.runtime().sysvars.keyed_account_for_slot_hashes_sysvar(),
        t.runtime().sysvars.keyed_account_for_stake_history_sysvar(),
    ];
    let [es_key, er_key, lrs_key, sh_key, stake_key] =
        accounts.map(|(key, account)| t.set(key, account.owner, account.lamports, account.data));
    assert_eq!(es_key, EpochSchedule::ID);
    assert_eq!(er_key, EpochRewards::ID);
    assert_eq!(lrs_key, LastRestartSlot::ID);
    assert_eq!(sh_key, SlotHashes::ID);
    assert_eq!(stake_key, StakeHistory::ID);

    // Passing Instructions::ID without t.set lets Mollusk synthesize the real Instructions sysvar.
    let report = t
        .run(features::extended_sysvars::instruction(
            (es_key, er_key, lrs_key, sh_key, stake_key, Instructions::ID),
            (),
        ))
        .succeeds()
        .return_data()
        .to_vec();

    assert_eq!(report[0], 1, "EpochSchedule account and syscall must match");
    assert_eq!(report[1], 1, "EpochRewards account and 81-byte syscall must match");
    assert_eq!(report[2], 1, "LastRestartSlot account and syscall must match");
    assert_eq!(report[3], 1, "SlotHashes account view and offset syscalls must match");
    assert_eq!(report[4], 1, "StakeHistory account view and offset syscalls must match");
    assert_eq!(report[5], 1, "Instructions sysvar must introspect the current instruction");
    assert_eq!(report[6..14], expected_epoch.to_le_bytes());
    assert_eq!(report[14..22], expected_leader_epoch.to_le_bytes());
    assert_eq!(report[22..30], 987_654_321u64.to_le_bytes());
    assert_eq!(report[30..46], 0x0123_4567_89AB_CDEF_FEDC_BA98_7654_3210u128.to_le_bytes());
    assert_eq!(report[46], 1);

    // Wrong address for a variable-length sysvar fails with Error::Sysvar.
    let fake_ixs = t.account_with(Address::default(), 1_000_000, vec![0; 4]);
    t.run(features::extended_sysvars::instruction(
        (es_key, er_key, lrs_key, sh_key, stake_key, fake_ixs),
        (),
    ))
    .fails(Error::Sysvar);

    // Wrong address for an 81-byte fixed sysvar fails with Error::Sysvar.
    let fake_rewards = t.account_with(Address::default(), 1_000_000, vec![0; 81]);
    t.run(features::extended_sysvars::instruction(
        (es_key, fake_rewards, lrs_key, sh_key, stake_key, Instructions::ID),
        (),
    ))
    .fails(Error::Sysvar);
}

#[test]
fn instructions_sysvar_introspects_relative_instructions() {
    use quasar_lang::sysvar::{Instructions, SysvarData};

    let mut t = Test::new(ID, "features");
    let payer = t.wallet(1_000_000_000);

    // Encode a 3-instruction buffer (Agave sets current_index = 0 on single-instruction execution).
    let mut raw = Vec::new();
    raw.extend_from_slice(&3u16.to_le_bytes());
    raw.resize(2 + 6, 0);
    let specs: [(u8, bool, bool, u8); 3] =
        [(0x11, true, false, 0xAA), (0x22, true, true, 0xBB), (0x33, false, true, 0xCC)];
    for (i, (prog_byte, signer, writable, data_byte)) in specs.into_iter().enumerate() {
        let start = raw.len() as u16;
        raw[2 + i * 2..2 + i * 2 + 2].copy_from_slice(&start.to_le_bytes());
        raw.extend_from_slice(&1u16.to_le_bytes()); // 1 account meta
        raw.push(u8::from(signer) | (u8::from(writable) << 1));
        raw.extend_from_slice(payer.as_ref());
        raw.extend_from_slice(&[prog_byte; 32]);
        raw.extend_from_slice(&1u16.to_le_bytes());
        raw.push(data_byte);
    }
    raw.extend_from_slice(&0u16.to_le_bytes()); // current_index = 0

    let sysvar_owner = Address::from_str_const("Sysvar1111111111111111111111111111111111111");
    t.set(Instructions::ID, sysvar_owner, 0, raw);

    let report = t
        .run(features::introspect_multi::instruction((payer, Instructions::ID), ()))
        .succeeds()
        .return_data()
        .to_vec();
    assert_eq!(report, vec![3, 0, 0x11, 0x22, 0x33, 0b01, 0b10, 0xAA, 0xCC, 1]);
}

#[test]
fn instructions_sysvar_runtime_meta_flags_match_agave() {
    use quasar_lang::sysvar::{Instructions, SysvarData};

    let mut t = Test::new(ID, "features");
    let payer = t.wallet(1_000_000_000);
    let signer_only = t.wallet(1_000_000);
    let writable_only = t.wallet(1_000_000);

    // Do not call t.set(Instructions::ID, ...) so Mollusk synthesizes the sysvar from the message.
    let flags = t
        .run(features::introspect_flags::instruction(
            (payer, signer_only, writable_only, Instructions::ID),
            (),
        ))
        .succeeds()
        .return_data()
        .to_vec();
    assert_eq!(flags, vec![0b11, 0b01, 0b10, 0b00]);
}

#[test]
fn epoch_schedule_helpers_match_solana_sdk_across_schedules() {
    use quasar_lang::sysvar::EpochSchedule;

    let mut t = Test::new(ID, "features");
    let configs = [
        (32u64, 32u64, true),
        (33, 16, true),
        (64, 32, true),
        (100, 50, true),
        (512, 256, true),
        (432_000, 432_000, true),
        (432_000, 432_000, false),
        (128, 64, false),
    ];

    for (slots_per_epoch, offset, warmup) in configs {
        let sdk = &mut t.runtime().sysvars.epoch_schedule;
        sdk.slots_per_epoch = slots_per_epoch;
        sdk.leader_schedule_slot_offset = offset;
        sdk.warmup = warmup;
        if warmup {
            let pow2 = slots_per_epoch.next_power_of_two();
            sdk.first_normal_epoch =
                u64::from(pow2.trailing_zeros().saturating_sub(32u64.trailing_zeros()));
            sdk.first_normal_slot = pow2.saturating_sub(32);
        } else {
            sdk.first_normal_epoch = 0;
            sdk.first_normal_slot = 0;
        }
        let q = EpochSchedule {
            slots_per_epoch: sdk.slots_per_epoch,
            leader_schedule_slot_offset: sdk.leader_schedule_slot_offset,
            warmup: sdk.warmup,
            first_normal_epoch: sdk.first_normal_epoch,
            first_normal_slot: sdk.first_normal_slot,
        };

        let sample_slots = [
            0,
            1,
            31,
            32,
            33,
            95,
            96,
            sdk.first_normal_slot.saturating_sub(1),
            sdk.first_normal_slot,
            sdk.first_normal_slot.saturating_add(1),
            sdk.first_normal_slot.saturating_add(slots_per_epoch),
            sdk.first_normal_slot.saturating_add(slots_per_epoch * 3 + 7),
        ];
        for slot in sample_slots {
            assert_eq!(q.get_epoch(slot), sdk.get_epoch(slot), "slot={slot}");
            assert_eq!(
                q.get_epoch_and_slot_index(slot),
                sdk.get_epoch_and_slot_index(slot),
                "slot={slot}"
            );
            assert_eq!(
                q.get_leader_schedule_epoch(slot),
                sdk.get_leader_schedule_epoch(slot),
                "slot={slot}"
            );
        }

        let sample_epochs = [
            0,
            1,
            2,
            sdk.first_normal_epoch.saturating_sub(1),
            sdk.first_normal_epoch,
            sdk.first_normal_epoch.saturating_add(1),
            sdk.first_normal_epoch.saturating_add(5),
        ];
        for epoch in sample_epochs {
            assert_eq!(q.get_slots_in_epoch(epoch), sdk.get_slots_in_epoch(epoch), "epoch={epoch}");
            assert_eq!(
                q.get_first_slot_in_epoch(epoch),
                sdk.get_first_slot_in_epoch(epoch),
                "epoch={epoch}"
            );
            assert_eq!(
                q.get_last_slot_in_epoch(epoch),
                sdk.get_last_slot_in_epoch(epoch),
                "epoch={epoch}"
            );
        }
    }
}

#[test]
fn strings_and_vectors_take_the_room_they_use_and_the_payer_its_rent() {
    let mut t = Test::new(ID, "features");
    let owner = t.wallet(1_000_000_000);
    let profile = t.wallet(0);

    t.run(features::create_profile::instruction((owner, profile, Address::default()), ()))
        .succeeds();

    let stored = t.read::<Profile>(&profile);
    assert_eq!((stored.name.as_str(), stored.members.as_slice()), ("quasar", [owner].as_slice()));
    // The discriminator, then Borsh's four-byte count before the six bytes of
    // name, and before the one member.
    assert_eq!(t.data(&profile).len(), 1 + (4 + 6) + (4 + 32));
    assert_eq!(t.lamports(&profile), t.rent(1 + (4 + 6) + (4 + 32)));
}

#[test]
fn an_old_layout_becomes_the_new_one_on_first_use() {
    let mut t = Test::new(ID, "features");
    let payer = t.wallet(1_000_000_000);
    let depositor = Address::new_unique();
    let vault = t.account(&VaultV1 { depositor, amount: 7 });
    let (payer_before, vault_before) = (t.lamports(&payer), t.lamports(&vault));

    let read =
        t.run(features::read_v2::instruction((payer, vault, Address::default()), ())).succeeds();

    assert_eq!(read.return_data(), 7u64.to_le_bytes());
    let migrated = t.read::<VaultV2>(&vault);
    assert_eq!((migrated.depositor, migrated.amount, migrated.locked_until), (depositor, 7, 0));
    let len = quasar_lang::account::len::<VaultV2>().unwrap();
    assert_eq!(t.data(&vault).len(), len);
    assert_eq!(t.lamports(&vault), t.rent(len));
    assert_eq!(payer_before - t.lamports(&payer), t.rent(len) - vault_before);

    // Already migrated: loaded as it is, and nothing is paid.
    let payer_before = t.lamports(&payer);
    t.run(features::read_v2::instruction((payer, vault, Address::default()), ())).succeeds();
    assert_eq!(t.lamports(&payer), payer_before);
}
