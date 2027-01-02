use features::{By, Counter, Flagged, ID, Large, Profile, Vault, VaultV1};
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
fn zero_requires_a_signature_unless_unsigned() {
    let mut t = Test::new(ID, "features");
    let counter = zeroed_account(&mut t, COUNTER_CAP);

    let mut ix = features::claim_minimal::instruction(counter, ());
    ix.accounts[0].is_signer = false;
    t.run(ix).fails(ProgramError::MissingRequiredSignature);
    assert_eq!(t.data(&counter), [0; COUNTER_CAP]);

    let ix = features::claim_unsigned::instruction(counter, ());
    assert!(!ix.accounts[0].is_signer && ix.accounts[0].is_writable);
    t.run(ix).succeeds();
    assert_eq!(t.data(&counter)[0], Counter::DISCRIMINATOR[0]);
}

#[test]
fn zero_rejects_zero_lamports() {
    let mut t = Test::new(ID, "features");
    let user = t.wallet(1_000_000);
    let unfunded = t.account_with(ID, 0, vec![0; COUNTER_CAP]);

    t.run(features::claim_counter::instruction((user, unfunded), By { by: 1 }))
        .fails(ProgramError::AccountNotRentExempt);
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

    // Invalid body bytes (`bool` = 2) with zero discriminator rejected before writing discriminator.
    let mut bad_flagged = vec![0u8; capacity::<Flagged>()];
    bad_flagged[1] = 2;
    let flagged = t.account_with(ID, t.rent(bad_flagged.len()), bad_flagged);
    t.run(features::claim_flagged::instruction((user, flagged), By { by: 5 }))
        .fails(ProgramError::InvalidAccountData);

    // Valid pre-existing body (active = true, value = 9) with zero discriminator is claimed.
    let mut valid_flagged = vec![0u8; capacity::<Flagged>()];
    valid_flagged[1] = 1;
    valid_flagged[2..10].copy_from_slice(&9u64.to_le_bytes());
    let ok_flagged = t.account_with(ID, t.rent(valid_flagged.len()), valid_flagged);
    t.run(features::claim_flagged::instruction((user, ok_flagged), By { by: 12 })).succeeds();
    let saved = t.read::<Flagged>(&ok_flagged);
    assert!(saved.active);
    assert_eq!(saved.value, 12);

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
fn zero_claims_multiple_fields_and_rejects_duplicates() {
    let mut t = Test::new(ID, "features");
    let first = zeroed_account(&mut t, COUNTER_CAP);
    let second = zeroed_account(&mut t, capacity::<Flagged>());

    t.run(features::claim_two::instruction((first, second), ())).succeeds();
    assert_eq!(t.read::<Counter>(&first).count, 11);
    let saved = t.read::<Flagged>(&second);
    assert!(saved.active);
    assert_eq!(saved.value, 22);

    let dup = zeroed_account(&mut t, COUNTER_CAP);
    t.run(features::claim_two::instruction((dup, dup), ())).fails(Error::DuplicateAccount);
}

#[test]
fn zero_works_beside_init_and_instruction_data_checks() {
    let mut t = Test::new(ID, "features");
    let payer = t.wallet(1_000_000_000);
    let counter = zeroed_account(&mut t, COUNTER_CAP);
    let profile = t.wallet(0);

    // `check(data.by == 7)` fails when `by != 7`.
    t.run(features::claim_with_init::instruction(
        (payer, counter, profile, Address::default()),
        By { by: 8 },
    ))
    .fails(Error::Constraint);

    // Succeeds when `by == 7`, claiming `counter` and creating+settling `profile`.
    t.run(features::claim_with_init::instruction(
        (payer, counter, profile, Address::default()),
        By { by: 7 },
    ))
    .succeeds();
    assert_eq!(t.read::<Counter>(&counter).count, 7);
    assert_eq!(t.read::<Profile>(&profile).name, "paired");
    assert_eq!(t.lamports(&profile), t.rent(t.data(&profile).len()));
}

#[test]
fn zero_closed_account_cannot_be_reclaimed_without_recreating() {
    let mut t = Test::new(ID, "features");
    let to = t.wallet(1_000_000);
    let counter = zeroed_account(&mut t, COUNTER_CAP);

    t.run(features::claim_minimal::instruction(counter, ())).succeeds();
    t.run(features::close_counter::instruction((counter, to), ())).succeeds();
    assert_eq!(t.owner(&counter), Address::default());

    t.run(features::claim_minimal::instruction(counter, ())).fails(ProgramError::IllegalOwner);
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
fn zero_idl_and_metas_are_writable_and_signer() {
    let user = Address::new_unique();
    let counter = Address::new_unique();

    let ix = features::claim_counter::instruction((user, counter), By { by: 1 });
    assert_eq!(ix.accounts.len(), 2);
    assert!(ix.accounts[0].is_signer && !ix.accounts[0].is_writable);
    assert!(ix.accounts[1].is_signer && ix.accounts[1].is_writable);

    let min_ix = features::claim_minimal::instruction(counter, ());
    assert_eq!(min_ix.accounts.len(), 1);
    assert!(min_ix.accounts[0].is_signer && min_ix.accounts[0].is_writable);

    let idl = features::idl();
    let claim_counter = idl
        .instructions
        .iter()
        .find(|ix| ix.name == "claim_counter")
        .expect("claim_counter in IDL");
    let counter_meta = &claim_counter.accounts[1];
    assert_eq!(counter_meta.name, "counter");
    assert!(counter_meta.writable);
    assert!(counter_meta.signer);
    assert!(!counter_meta.optional);
    assert!(!counter_meta.remaining);

    let claim_large =
        idl.instructions.iter().find(|ix| ix.name == "claim_large").expect("claim_large in IDL");
    assert!(claim_large.accounts[0].writable);
    assert!(claim_large.accounts[0].signer);
    let large_kind = idl.kinds.iter().find(|kind| kind.name == "Large").expect("Large in IDL");
    assert_eq!(large_kind.size, Some(capacity::<Large>()));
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

    // Zero lamports.
    let unfunded = t.account_with(ID, 0, vec![0; COUNTER_CAP]);
    let out = t.run(features::claim_counter::instruction((user, unfunded), By { by: 1 }));
    said(out, "error[AccountNotRentExempt]: account `counter` has 0 lamports");

    // Missing signature.
    let unsigned = zeroed_account(&mut t, COUNTER_CAP);
    let mut ix = features::claim_counter::instruction((user, unsigned), By { by: 1 });
    ix.accounts[1].is_signer = false;
    let out = t.run(ix);
    said(out, "error[MissingRequiredSignature]: account `counter` ");

    // Read-only account.
    let ro = zeroed_account(&mut t, COUNTER_CAP);
    let mut ix = features::claim_counter::instruction((user, ro), By { by: 1 });
    ix.accounts[1].is_writable = false;
    let out = t.run(ix);
    said(out, "error[Immutable]: account `counter` is read-only in the instruction");

    // Invalid body rejected before writing discriminator.
    let mut bad_flagged = vec![0u8; capacity::<Flagged>()];
    bad_flagged[1] = 2;
    let flagged = t.account_with(ID, t.rent(bad_flagged.len()), bad_flagged);
    let out = t.run(features::claim_flagged::instruction((user, flagged), By { by: 1 }));
    said(
        out,
        "error[InvalidAccountData]: account `flagged` does not hold a valid value of its type",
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
