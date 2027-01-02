use features::{BigProfile, By, Counter, ID, Large, Profile, Vault, VaultV1};
use quasar_lang::{
    Address, ProgramError,
    account::{Kind, capacity},
    error::Error,
};
use quasar_test::Test;

const COUNTER_CAP: usize = 1 + 8 + 32;

fn zeroed_account(t: &mut Test, len: usize) -> Address {
    t.account_with(ID, t.rent(len), vec![0; len])
}

#[test]
fn zero_claims_once_and_handler_can_write_and_second_claim_fails() {
    let mut t = Test::new(ID, "features");
    let user = t.wallet(1_000_000);
    let counter = zeroed_account(&mut t, COUNTER_CAP);

    let outcome =
        t.run(features::claim_counter::instruction((user, counter), By { by: 42 })).succeeds();
    // No syscalls or CPIs.
    assert!(!outcome.logs().iter().any(|line| line.contains("invoke [2]")), "{:?}", outcome.logs());
    let saved = t.read::<Counter>(&counter);
    assert_eq!((saved.authority, saved.count), (user, 42));
    let snapshot = t.data(&counter).to_vec();

    // Second claim fails with AccountAlreadyInitialized and leaves data unchanged.
    t.run(features::claim_counter::instruction((user, counter), By { by: 99 }))
        .fails(ProgramError::AccountAlreadyInitialized);
    assert_eq!(t.data(&counter), snapshot.as_slice());
}

#[test]
fn zero_rejects_wrong_owner() {
    let mut t = Test::new(ID, "features");
    let user = t.wallet(1_000_000);
    let system = Address::default();

    // System-owned: empty and full-capacity zeroed.
    for len in [0, COUNTER_CAP] {
        let acct = t.account_with(system, t.rent(len), vec![0; len]);
        t.run(features::claim_counter::instruction((user, acct), By { by: 1 }))
            .fails(ProgramError::IllegalOwner);
    }

    // Owned by another program.
    let other_program = Address::new_unique();
    let foreign = t.account_with(other_program, t.rent(COUNTER_CAP), vec![0; COUNTER_CAP]);
    t.run(features::claim_counter::instruction((user, foreign), By { by: 1 }))
        .fails(ProgramError::IllegalOwner);
}

#[test]
fn zero_rejects_wrong_length() {
    let mut t = Test::new(ID, "features");
    let user = t.wallet(1_000_000);

    for len in [0, COUNTER_CAP - 1, COUNTER_CAP + 1] {
        let acct = zeroed_account(&mut t, len);
        t.run(features::claim_counter::instruction((user, acct), By { by: 1 }))
            .fails(Error::DataLength);
    }
}

#[test]
fn zero_rejects_readonly_account() {
    let mut t = Test::new(ID, "features");
    let user = t.wallet(1_000_000);
    let counter = zeroed_account(&mut t, COUNTER_CAP);

    let mut ix = features::claim_counter::instruction((user, counter), By { by: 1 });
    ix.accounts[1].is_writable = false;
    t.run(ix).fails(ProgramError::Immutable);
}

#[test]
fn zero_rejects_account_already_holding_another_kind() {
    let mut t = Test::new(ID, "features");
    let user = t.wallet(1_000_000);

    // Same length as Counter (41 bytes), different discriminator (VaultV1 = 5).
    let vault_v1 = t.account(&VaultV1 { depositor: user, amount: 7 });
    assert_eq!(t.data(&vault_v1).len(), COUNTER_CAP);
    let snapshot = t.data(&vault_v1).to_vec();
    t.run(features::claim_counter::instruction((user, vault_v1), By { by: 1 }))
        .fails(ProgramError::AccountAlreadyInitialized);
    assert_eq!(t.data(&vault_v1), snapshot.as_slice());

    // Different length (Vault = 42 bytes).
    let vault = t.account(&Vault { depositor: user, bump: 255, amount: 7 });
    let snapshot = t.data(&vault).to_vec();
    t.run(features::claim_counter::instruction((user, vault), By { by: 1 }))
        .fails(Error::DataLength);
    assert_eq!(t.data(&vault), snapshot.as_slice());
}

#[test]
fn zero_validates_body_and_runs_post_claim_checks() {
    let mut t = Test::new(ID, "features");
    let user = t.wallet(1_000_000);

    // Invalid body bytes (String len 17 > max_len 16) with zero discriminator rejected by Account::created.
    let mut bad_profile = vec![0u8; capacity::<Profile>()];
    bad_profile[1..5].copy_from_slice(&17u32.to_le_bytes());
    let profile = t.account_with(ID, t.rent(bad_profile.len()), bad_profile);
    t.run(features::claim_profile::instruction((user, profile), ()))
        .fails(ProgramError::InvalidAccountData);

    // Post-claim `check(counter.count() == 0)` runs after `zero`.
    let clean = zeroed_account(&mut t, COUNTER_CAP);
    t.run(features::claim_counter_checked::instruction((user, clean), By { by: 5 })).succeeds();
    assert_eq!(t.read::<Counter>(&clean).count, 5);

    let mut nonzero_body = vec![0u8; COUNTER_CAP];
    nonzero_body[1..9].copy_from_slice(&9u64.to_le_bytes());
    let dirty = t.account_with(ID, t.rent(COUNTER_CAP), nonzero_body);
    t.run(features::claim_counter_checked::instruction((user, dirty), By { by: 5 }))
        .fails(Error::Constraint);
}

#[test]
fn zero_claims_variable_length_kind_and_settles_length_keeping_lamports() {
    let mut t = Test::new(ID, "features");
    let owner = t.wallet(1_000_000);
    let cap = capacity::<Profile>();
    let rent = t.rent(cap);
    let profile = t.account_with(ID, rent, vec![0; cap]);

    t.run(features::claim_profile::instruction((owner, profile), ())).succeeds();

    let saved = t.read::<Profile>(&profile);
    assert_eq!(saved.name, "quasar");
    assert_eq!(saved.members, vec![owner]);
    let settled_len = 1 + (4 + 6) + (4 + 32);
    assert_eq!(t.data(&profile).len(), settled_len);
    // Excess lamports stay in the account because there is no payer.
    assert_eq!(t.lamports(&profile), rent);
}

#[test]
fn zero_variable_length_kind_over_10kib_shrinks_then_grows_at_most_10kib() {
    let mut t = Test::new(ID, "features");
    let cap = capacity::<BigProfile>();
    assert!(cap > 10 * 1024);
    let rent = t.rent(cap);
    let big = t.account_with(ID, rent, vec![0; cap]);

    // Claimed at full >10 KiB capacity, writes 4 bytes -> settles down to 9 bytes.
    t.run(features::claim_big_profile::instruction(big, ())).succeeds();
    assert_eq!(t.data(&big).len(), 1 + 4 + 4);
    assert_eq!(t.lamports(&big), rent);

    // Growing by more than 10 KiB in one subsequent instruction fails (capped at original + 10 KiB).
    t.run(features::grow_big_profile::instruction(big, By { by: 12_000 }))
        .fails(ProgramError::AccountDataTooSmall);

    // Growing within the 10 KiB per-instruction realloc reserve succeeds (9 -> 10249 bytes, delta = 10240).
    t.run(features::grow_big_profile::instruction(big, By { by: 10_244 })).succeeds();
    assert_eq!(t.data(&big).len(), 1 + 4 + 10_244);

    // A second instruction can now grow the rest of the way to capacity (12_288 bytes).
    t.run(features::grow_big_profile::instruction(big, By { by: 12_288 })).succeeds();
    assert_eq!(t.data(&big).len(), cap);
}

#[test]
fn zero_claims_fixed_kind_over_10kib() {
    let mut t = Test::new(ID, "features");
    let cap = capacity::<Large>();
    assert_eq!(cap, 1 + 8 + 12_288);
    assert!(cap > 10 * 1024);
    let large = zeroed_account(&mut t, cap);

    t.run(features::claim_large::instruction(large, By { by: 0xDEAD_BEEF })).succeeds();

    assert_eq!(t.data(&large).len(), cap);
    assert_eq!(t.data(&large)[0], Large::DISCRIMINATOR[0]);
    assert_eq!(&t.data(&large)[1..9], &0xDEAD_BEEFu64.to_le_bytes());

    // Second claim fails and leaves data unchanged.
    t.run(features::claim_large::instruction(large, By { by: 1 }))
        .fails(ProgramError::AccountAlreadyInitialized);
    assert_eq!(&t.data(&large)[1..9], &0xDEAD_BEEFu64.to_le_bytes());
}

#[test]
fn zero_idl_and_metas_are_writable_and_not_signer() {
    let user = Address::new_unique();
    let counter = Address::new_unique();

    let ix = features::claim_counter::instruction((user, counter), By { by: 1 });
    assert_eq!(ix.accounts.len(), 2);
    assert!(ix.accounts[0].is_signer && !ix.accounts[0].is_writable);
    assert!(!ix.accounts[1].is_signer && ix.accounts[1].is_writable);

    let min_ix = features::claim_minimal::instruction(counter, ());
    assert_eq!(min_ix.accounts.len(), 1);
    assert!(!min_ix.accounts[0].is_signer && min_ix.accounts[0].is_writable);

    let idl = features::idl();
    let claim_counter = idl
        .instructions
        .iter()
        .find(|ix| ix.name == "claim_counter")
        .expect("claim_counter in IDL");
    let counter_meta = &claim_counter.accounts[1];
    assert_eq!(counter_meta.name, "counter");
    assert!(counter_meta.writable);
    assert!(!counter_meta.signer);
    assert!(!counter_meta.optional);
    assert!(!counter_meta.remaining);

    let claim_large =
        idl.instructions.iter().find(|ix| ix.name == "claim_large").expect("claim_large in IDL");
    assert!(claim_large.accounts[0].writable);
    assert!(!claim_large.accounts[0].signer);
    assert!(idl.kinds.iter().any(|kind| kind.name == "Large"));
}

#[test]
fn zero_debug_build_explains_each_rejection() {
    let mut t = Test::debug(ID, "features");
    let user = t.wallet(1_000_000);
    let said = |outcome: quasar_test::Outcome, what: &str| {
        assert!(outcome.logs().iter().any(|line| line.contains(what)), "{:?}", outcome.logs());
    };

    // Wrong owner (System-owned).
    let sys_acct = t.account_with(Address::default(), t.rent(COUNTER_CAP), vec![0; COUNTER_CAP]);
    let out = t.run(features::claim_counter::instruction((user, sys_acct), By { by: 1 }));
    said(
        out,
        "error[IllegalOwner]: account `counter` is owned by 11111111111111111111111111111111",
    );

    // Wrong owner (another program).
    let other_prog = Address::new_unique();
    let other_acct = t.account_with(other_prog, t.rent(COUNTER_CAP), vec![0; COUNTER_CAP]);
    let out = t.run(features::claim_counter::instruction((user, other_acct), By { by: 1 }));
    said(out, "error[IllegalOwner]: account `counter` is owned by ");

    // Wrong length (empty, short, long).
    for len in [0, COUNTER_CAP - 1, COUNTER_CAP + 1] {
        let acct = zeroed_account(&mut t, len);
        let out = t.run(features::claim_counter::instruction((user, acct), By { by: 1 }));
        said(
            out,
            &format!(
                "error[DataLength]: account `counter` has {len} bytes of data, expected {COUNTER_CAP}"
            ),
        );
    }

    // Already initialized (second claim).
    let claimed = zeroed_account(&mut t, COUNTER_CAP);
    t.run(features::claim_counter::instruction((user, claimed), By { by: 1 })).succeeds();
    let out = t.run(features::claim_counter::instruction((user, claimed), By { by: 2 }));
    said(
        out,
        "error[AccountAlreadyInitialized]: account `counter` starts with [1], expected all zeros",
    );

    // Account already holding another kind (VaultV1, same length).
    let vault_v1 = t.account(&VaultV1 { depositor: user, amount: 7 });
    let out = t.run(features::claim_counter::instruction((user, vault_v1), By { by: 1 }));
    said(
        out,
        "error[AccountAlreadyInitialized]: account `counter` starts with [5], expected all zeros",
    );

    // Read-only account.
    let ro = zeroed_account(&mut t, COUNTER_CAP);
    let mut ix = features::claim_counter::instruction((user, ro), By { by: 1 });
    ix.accounts[1].is_writable = false;
    let out = t.run(ix);
    said(out, "error[Immutable]: account `counter` is read-only in the instruction");

    // Invalid body rejected by Account::created.
    let mut bad_profile = vec![0u8; capacity::<Profile>()];
    bad_profile[1..5].copy_from_slice(&17u32.to_le_bytes());
    let profile = t.account_with(ID, t.rent(bad_profile.len()), bad_profile);
    let out = t.run(features::claim_profile::instruction((user, profile), ()));
    said(
        out,
        "error[InvalidAccountData]: account `profile` does not hold a valid value of its type",
    );
}

#[test]
fn zero_minimal_claim_makes_no_call_and_reads_no_rent() {
    let mut t = Test::new(ID, "features");
    let counter = zeroed_account(&mut t, COUNTER_CAP);

    let outcome = t.run(features::claim_minimal::instruction(counter, ())).succeeds();
    assert_eq!(t.data(&counter)[0], Counter::DISCRIMINATOR[0]);
    // Neither a call nor a rent read fits in this.
    assert!(outcome.compute_units() < 100, "minimal claim took {} CU", outcome.compute_units());
}
