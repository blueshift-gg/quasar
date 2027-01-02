//! The System Program: transfers, account creation, and the `init`, `migrate`
//! and `zero` steps of an accounts struct.

use crate::{
    Address, ProgramError, Result,
    account::{Account, Kind, capacity, holds, is_zeroed, len},
    cpi::{Cpi, CpiAccount},
    error::Error,
    input::{self, Entry},
    pda::{Seeds, SignerSeeds},
    sysvar::RentSource,
    wrapper::{Program, Signer, SystemProgram, UncheckedAccount, Wrapper},
};

/// `SystemInstruction` variants: a little-endian `u32` index, then the fields.
const TRANSFER: u32 = 2;
const CREATE_ACCOUNT_ALLOW_PREFUND: u32 = 13;

impl Program<SystemProgram> {
    /// Moves lamports out of an account the System Program owns; `from` signs.
    pub fn transfer<'a, F: Wrapper, T: Wrapper>(
        &'a self,
        from: &'a mut F,
        to: &'a mut T,
        lamports: u64,
    ) -> Cpi<'a, SystemProgram, 2, 12> {
        // A transfer changes only lamports.
        let accounts = [CpiAccount::kept(from).signer(), CpiAccount::kept(to)];
        Cpi::new(self, accounts, transfer_data(lamports))
    }
}

#[inline(always)]
pub(crate) fn transfer_data(lamports: u64) -> [u8; 12] {
    let mut data = [0; 12];
    data[..4].copy_from_slice(&TRANSFER.to_le_bytes());
    data[4..].copy_from_slice(&lamports.to_le_bytes());
    data
}

#[inline(always)]
fn create_account_data(lamports: u64, space: u64, owner: &Address) -> [u8; 52] {
    let mut data = [0; 52];
    data[..4].copy_from_slice(&CREATE_ACCOUNT_ALLOW_PREFUND.to_le_bytes());
    data[4..12].copy_from_slice(&lamports.to_le_bytes());
    data[12..20].copy_from_slice(&space.to_le_bytes());
    data[20..].copy_from_slice(owner.as_ref());
    data
}

/// Creates `account`, rent exempt for `space` bytes and owned by `owner`,
/// signing with `signer` if it is a PDA. `CreateAccount` fails on an account
/// that holds lamports, which anyone can send to any address, so this calls
/// `CreateAccountAllowPrefund`, which adds to what the account holds: `payer`
/// pays only what is missing, but must be a writable signer even when nothing
/// is. The cluster must have SIMD-0312 active, as mainnet does.
pub fn create<P: Wrapper, W: Wrapper, const S: usize>(
    system: &Program<SystemProgram>,
    payer: &P,
    account: &mut W,
    space: usize,
    owner: &Address,
    signer: Option<&SignerSeeds<'_, S>>,
    rent: &RentSource,
) -> Result {
    let rent = rent.minimum_balance(space)?;
    let held = account.lamports();
    // Cheaper on SBF than `saturating_sub`, which has no instruction (measured).
    #[allow(clippy::implicit_saturating_sub)]
    let lamports = if held == 0 {
        rent
    } else if held < rent {
        rent - held
    } else {
        0
    };
    // SAFETY: of the payer, creating an account changes only the lamports.
    let payer = unsafe { CpiAccount::paying(payer) };
    let accounts = [CpiAccount::writable(account).signer(), payer];
    let data = create_account_data(lamports, space as u64, owner);
    // Returned as is, the callers would check the result twice (measured).
    invoke(Cpi::new(system, accounts, data), signer)?;
    Ok(())
}

#[inline(always)]
fn invoke<const N: usize, const D: usize, const S: usize>(
    cpi: Cpi<'_, SystemProgram, N, D>,
    signer: Option<&SignerSeeds<'_, S>>,
) -> Result {
    match signer {
        Some(signer) => cpi.invoke_signed(signer),
        None => cpi.invoke(),
    }
}

/// `init` on a `Pda` field with `seeds(..)`: creates the account at
/// the canonical PDA of `seeds`, rent exempt at its layout's length, and returns it
/// with its bump. With `idempotent`, an account that already holds a `K` is
/// loaded instead. To create, `payer` must be a writable signer (`create`).
// Inlined, except in debug builds, which it makes slower (measured).
#[cfg_attr(not(feature = "debug"), inline(always))]
pub fn init_pda<K: Kind, P: Wrapper, const S: usize>(
    system: &Program<SystemProgram>,
    payer: &P,
    mut account: UncheckedAccount,
    seeds: Seeds<'_, S>,
    idempotent: bool,
    rent: &RentSource,
) -> Result<(Account<K>, u8)> {
    const { assert!(K::PROGRAM_OWNED, "`init` creates accounts this program owns") };
    const { assert!(!UncheckedAccount::ASSIGNED, "a new PDA needs the canonical bump") };
    let bump = seeds.bump_of(&account, &K::OWNER)?;
    if idempotent {
        match input::existing(account) {
            Ok(existing) => return Ok((existing, bump)),
            Err(new) => account = new,
        }
    }
    let signer = seeds.with_bump(bump);
    create(system, payer, &mut account, capacity::<K>(), &K::OWNER, Some(&signer), rent)?;
    // SAFETY: `create` gave it `K::OWNER` and `capacity::<K>()` bytes, which
    // hold the discriminator.
    unsafe { write_discriminator::<K>(&mut account) };
    // SAFETY: as above, and the discriminator is written.
    Ok((unsafe { Account::created(account.into_entry()) }?, bump))
}

/// `init` on a field without seeds: the new account signs for itself. To
/// create, `payer` must be a writable signer (`create`).
pub fn init<K: Kind, P: Wrapper>(
    system: &Program<SystemProgram>,
    payer: &P,
    mut account: Signer,
    idempotent: bool,
    rent: &RentSource,
) -> Result<Account<K>> {
    const { assert!(K::PROGRAM_OWNED, "`init` creates accounts this program owns") };
    if idempotent {
        match input::existing(account) {
            Ok(existing) => return Ok(existing),
            Err(new) => account = new,
        }
    }
    let signer = None::<&SignerSeeds<0>>;
    create(system, payer, &mut account, capacity::<K>(), &K::OWNER, signer, rent)?;
    // SAFETY: `create` gave it `K::OWNER` and `capacity::<K>()` bytes, which
    // hold the discriminator.
    unsafe { write_discriminator::<K>(&mut account) };
    // SAFETY: as above, and the discriminator is written.
    unsafe { Account::created(account.into_entry()) }
}

/// `migrate(from = O), payer = ..` on an `Account<N>` field: an account still
/// holding `O` becomes an `N`, converted by `N::from`, rewritten in place and
/// kept rent exempt with the payer's lamports. An account already holding
/// `N` loads as it is.
pub fn migrate<O: Kind, N: Kind + From<O>, P: Wrapper>(
    system: &Program<SystemProgram>,
    payer: &P,
    mut account: UncheckedAccount,
    rent: &RentSource,
) -> Result<Account<N>> {
    const { assert!(O::PROGRAM_OWNED && N::PROGRAM_OWNED, "only this program's kinds migrate") };
    let fits = len::<O>().is_none_or(|len| account.data().len() == len);
    if !(fits && holds::<O>(account.entry())) {
        // Already an `N`, or neither. The privileges were checked as the
        // account loaded, and cannot change.
        return input::finish(account.into_entry());
    }
    // SAFETY: `holds` found a valid `O` after the discriminator.
    let old = unsafe { O::read(account.data().get_unchecked(O::DISCRIMINATOR.len()..)) };
    let new = N::from(O::own(old));
    let len = N::DISCRIMINATOR.len() + N::encoded_len(&new.input(), &[])?;
    let rent = rent.minimum_balance(len)?;
    if let Some(top_up) = rent.checked_sub(account.lamports()).filter(|&top_up| top_up > 0) {
        // SAFETY: a transfer changes only the payer's lamports.
        let payer = unsafe { CpiAccount::paying(payer) };
        let accounts = [payer, CpiAccount::writable(&mut account)];
        Cpi::new(system, accounts, transfer_data(top_up)).invoke()?;
    }
    account.resize(len)?;
    let data = account.data_mut();
    data[..N::DISCRIMINATOR.len()].copy_from_slice(N::DISCRIMINATOR);
    zeropod::write(&new, &mut data[N::DISCRIMINATOR.len()..])?;
    // SAFETY: this program owns the account, which now holds `N`'s
    // discriminator, then a valid `N` exactly as long as the data.
    Ok(unsafe { Account::new_unchecked(account.into_entry()) })
}

/// `zero` on an `Account<K>` field: claims an account the client already
/// created through the System Program (owned by this program, sized to
/// `capacity::<K>()`, with a zeroed discriminator), writes `K::DISCRIMINATOR`,
/// and validates the body through `Account::created`.
///
/// Only the discriminator prefix is checked for zeros, not the whole body
/// (a 10 MiB account cannot be scanned). This is sound because every kind a
/// program owns has a nonzero discriminator of one shared width
/// (`account::one_width`), with one exception: data this program itself wrote
/// through `UncheckedAccount` with a zero prefix.
///
/// No signature is required (addresses made with `createAccountWithSeed` have
/// no key). Unless the account is created and claimed in the same transaction,
/// anyone can claim it first.
///
/// For a variable-length kind (`K::SIZE` is `None`), the account must be
/// created at `capacity::<K>()` bytes; after the handler succeeds,
/// `Settle::new` adjusts its length to its content, leaving any excess
/// lamports in the account because there is no payer. It can then grow by at
/// most 10 KiB per instruction, the runtime's limit.
#[inline(always)]
pub fn zero<K: Kind>(mut account: UncheckedAccount, at: &crate::error::At) -> Result<Account<K>> {
    const {
        assert!(K::PROGRAM_OWNED, "`zero` claims accounts this program owns");
        assert!(
            !K::DISCRIMINATOR.is_empty() && !is_zeroed(K::DISCRIMINATOR),
            "`zero` needs a non-empty, nonzero discriminator"
        );
    };
    let data = account.data();
    let rejected = if *account.owner() != K::OWNER {
        Some(ProgramError::IllegalOwner)
    } else if data.len() != capacity::<K>() {
        Some(Error::DataLength.into())
    } else if data.iter().take(K::DISCRIMINATOR.len()).any(|&byte| byte != 0) {
        Some(ProgramError::AccountAlreadyInitialized)
    } else {
        None
    };
    if let Some(error) = rejected {
        if cfg!(feature = "debug") {
            crate::error::located(at, zero_why::<K>(account.entry(), at.name));
        }
        return Err(error);
    }
    // SAFETY: `account` is owned exclusively here, its input buffer is
    // writable, and `data.len() == capacity::<K>() >= K::DISCRIMINATOR.len()`.
    unsafe { write_discriminator::<K>(&mut account) };
    // SAFETY: `*account.owner() == K::OWNER`, its data is `capacity::<K>()`
    // bytes long, and starts with `K::DISCRIMINATOR`.
    match unsafe { Account::created(account.into_entry()) } {
        Ok(created) => Ok(created),
        Err(error) => {
            if cfg!(feature = "debug") {
                crate::error::located(at, zero_body_why(at.name));
            }
            Err(error)
        }
    }
}

#[cold]
#[inline(never)]
fn zero_why<K: Kind>(entry: &Entry, name: &str) -> &'static str {
    use crate::error::head;
    if *entry.owner() != K::OWNER {
        head("IllegalOwner", name)
            .text("is owned by ")
            .key(entry.owner())
            .text(", expected ")
            .key(&K::OWNER)
            .log();
        "create the account through the System Program owned by this program before claiming it with `zero`"
    } else if entry.data().len() != capacity::<K>() {
        head("DataLength", name)
            .text("has ")
            .number(entry.data().len() as u64)
            .text(" bytes of data, expected ")
            .number(capacity::<K>() as u64)
            .log();
        "create the account at the kind's full capacity before claiming it with `zero`"
    } else {
        let found = entry.data().get(..K::DISCRIMINATOR.len()).unwrap_or(&[]);
        head("AccountAlreadyInitialized", name)
            .text("starts with ")
            .bytes(found)
            .text(", expected all zeros")
            .log();
        "the account has already been initialized or holds another kind: pass a newly created zeroed account"
    }
}

#[cold]
#[inline(never)]
fn zero_body_why(name: &str) -> &'static str {
    crate::error::head("InvalidAccountData", name)
        .text("does not hold a valid value of its type")
        .log();
    "zero bytes are not a valid value for this kind, or the account's body holds invalid data"
}

/// # Safety
/// `account`'s data is writable and at least the discriminator long.
unsafe fn write_discriminator<K: Kind>(account: &mut impl Wrapper) {
    // Not a slice copy: its bounds check brings in the panic path, about
    // 4.8 KB (measured).
    // SAFETY: the caller's; a constant does not overlap the input.
    unsafe {
        core::ptr::copy_nonoverlapping(
            K::DISCRIMINATOR.as_ptr(),
            account.entry_mut().data_ptr(),
            K::DISCRIMINATOR.len(),
        );
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;
    use crate::{
        error::At,
        input::{Cursor, Header, NOT_DUPLICATE, entry_size},
        wrapper::ProgramId,
    };

    #[derive(zeropod::ZeroPod)]
    struct Probe {
        value: u64,
    }

    impl Kind for Probe {
        const OWNER: Address = Address::new_from_array([7; 32]);
        const DISCRIMINATOR: &'static [u8] = &[9];
        const PROGRAM_OWNED: bool = true;
    }

    const INPUT_WORDS: usize = (size_of::<u64>() + entry_size(16)) / size_of::<u64>();

    #[kani::proof]
    fn zero_claims_exactly_when_owner_capacity_and_zero_discriminator_match() {
        let mut input = [0u64; INPUT_WORDS];
        input[0] = 1;
        let owner_byte: u8 = kani::any();
        let data_len: u64 = kani::any();
        kani::assume(data_len <= 16);
        let first_byte: u8 = kani::any();
        let bytes = input.as_mut_ptr().cast::<u8>();
        let header = Header {
            dup: NOT_DUPLICATE,
            is_signer: 0,
            is_writable: 1,
            executable: 0,
            resize_delta: 0,
            key: Address::default(),
            owner: Address::new_from_array([owner_byte; 32]),
            lamports: 0,
            data_len,
        };
        // SAFETY: the header fits after the count, inside the buffer.
        unsafe { bytes.add(size_of::<u64>()).cast::<Header>().write(header) };
        // SAFETY: the data starts right after the header, inside the buffer.
        unsafe { *bytes.add(size_of::<u64>() + size_of::<Header>()) = first_byte };
        // SAFETY: the buffer is laid out like the runtime's input.
        let mut cursor = unsafe { Cursor::new(bytes, &SystemProgram::ID) };
        let raw = cursor.load::<UncheckedAccount>(true).unwrap();
        let claimed = zero::<Probe>(raw, &At::UNNAMED);
        let expected =
            owner_byte == 7 && data_len as usize == capacity::<Probe>() && first_byte == 0;
        assert_eq!(claimed.is_ok(), expected);
        if let Ok(account) = claimed {
            assert_eq!(account.data()[0], 9);
        }
    }
}
