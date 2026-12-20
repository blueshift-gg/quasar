//! Sysvars, read in place from their account (`Sysvar<Clock>`) or copied
//! through a syscall (`Clock::get()`).
//!
//! Built-in sysvar traits are sealed so external crates cannot forge a sysvar
//! identity or fixed-size wire layout:
//!
//! ```compile_fail
//! use quasar_lang::{Address, sysvar::SysvarData};
//!
//! struct Fake;
//! impl SysvarData for Fake {
//!     const ID: Address = Address::new_from_array([0; 32]);
//! }
//! ```
//!
//! Account-only sysvars like [`Instructions`] do not implement [`FixedSysvar`]:
//!
//! ```compile_fail
//! use quasar_lang::sysvar::{FixedSysvar, Instructions};
//!
//! let _ = Instructions::get();
//! ```

mod clock;
mod epoch_rewards;
mod epoch_schedule;
mod instructions;
mod last_restart_slot;
mod rent;
mod slot_hashes;
mod stake_history;

use core::{marker::PhantomData, ops::Deref};

use zeropod::Layout;

use crate::{
    Address, Result,
    error::Error,
    input::{Checked, Entry, Privileges},
    syscalls,
    wrapper::{Wrapper, entry_accessors},
};

pub use clock::{Clock, ClockView};
pub use epoch_rewards::{EpochRewards, EpochRewardsView};
pub use epoch_schedule::{
    DEFAULT_LEADER_SCHEDULE_SLOT_OFFSET, DEFAULT_SLOTS_PER_EPOCH, EpochSchedule, EpochScheduleView,
    MINIMUM_SLOTS_PER_EPOCH,
};
pub use instructions::{
    Instructions, InstructionsView, IntrospectedAccountMeta, IntrospectedAccountMetas,
    IntrospectedInstruction,
};
pub use last_restart_slot::{LastRestartSlot, LastRestartSlotView};
pub use rent::{Rent, RentSource, RentView};
pub use slot_hashes::{SlotHash, SlotHashView, SlotHashes, SlotHashesIter, SlotHashesView};
pub use stake_history::{
    StakeHistory, StakeHistoryEntry, StakeHistoryEntryView, StakeHistoryIter, StakeHistoryRecord,
    StakeHistoryRecordView, StakeHistoryView,
};

mod sealed {
    pub trait Sealed {}
}

/// A built-in Solana sysvar account, loaded in place via [`Sysvar<S>`].
///
/// Fixed-size sysvars ([`Clock`], [`Rent`], [`EpochSchedule`], [`EpochRewards`],
/// [`LastRestartSlot`]) also implement [`FixedSysvar`], providing [`Deref`] to
/// their zero-copy view and [`FixedSysvar::get`] through `sol_get_sysvar`.
///
/// Variable-length sysvars ([`Instructions`], [`SlotHashes`], [`StakeHistory`])
/// expose zero-copy typed accessors on [`Sysvar<S>`] (and raw-slice parsers
/// via `from_bytes`).
pub trait SysvarData: sealed::Sealed {
    const ID: Address;

    /// Fixed account data length checked by the cursor, or `None` for
    /// variable-length sysvars.
    const LEN: Option<usize> = None;

    /// Whether this is `Rent`, whose account `init` and settling read
    /// instead of the syscall.
    const IS_RENT: bool = false;
}

/// A fixed-size built-in sysvar laid out as the runtime serializes it:
/// little-endian fields, as zeropod stores them.
pub trait FixedSysvar: SysvarData + Layout {
    /// Copies the sysvar through `sol_get_sysvar`, without its account.
    fn get() -> Result<Self>;
}

/// Copies a fixed-size sysvar of `N` bytes through `sol_get_sysvar`.
#[inline(always)]
pub(crate) fn get_fixed<S: FixedSysvar, const N: usize>() -> Result<S> {
    const {
        assert!(matches!(S::SIZE, Some(size) if size == N), "fixed sysvar buffer must match SIZE");
        assert!(matches!(S::LEN, Some(len) if len == N), "fixed sysvar LEN must match SIZE");
    }
    let mut bytes = [0u8; N];
    syscalls::sysvar(&S::ID, &mut bytes)?;
    // SAFETY: the runtime wrote `N == S::SIZE` bytes of the sysvar in its
    // canonical layout (including `0 | 1` for `bool` fields); `zeropod`'s
    // unchecked `bool::read` also decodes `*b != 0` without UB.
    Ok(S::own(unsafe { S::read(&bytes) }))
}

/// The sysvar account of `S`, read in place.
pub struct Sysvar<S>(Entry, PhantomData<S>);

impl<S: SysvarData> Wrapper for Sysvar<S> {
    const REQUIRES: Privileges = Privileges::NONE;
    const LEN: Option<usize> = S::LEN;

    fn from_entry(entry: Entry, _: Checked) -> Result<Self> {
        // The account at the sysvar's address holds it, and the runtime keeps
        // it valid; for fixed-size sysvars the cursor checked its length.
        if *entry.key() == S::ID { Ok(Self(entry, PhantomData)) } else { Err(Error::Sysvar.into()) }
    }

    fn why(entry: &Entry, name: &str) -> &'static str {
        crate::error::head("Sysvar", name)
            .text("is ")
            .key(entry.key())
            .text(", expected the sysvar ")
            .key(&S::ID)
            .log();
        "its field takes a sysvar account: pass that sysvar's address"
    }

    fn rent_account(&self) -> Option<&Entry> {
        S::IS_RENT.then_some(&self.0)
    }

    entry_accessors!();
}

impl<S: FixedSysvar> Deref for Sysvar<S> {
    type Target = S::View;

    fn deref(&self) -> &S::View {
        const {
            assert!(
                matches!((S::SIZE, S::LEN), (Some(size), Some(len)) if size == len),
                "fixed sysvar LEN must equal Layout::SIZE"
            );
        }
        // SAFETY: `S` is a sealed fixed-size sysvar whose `Wrapper::LEN == S::SIZE`
        // was verified by the cursor, and the runtime maintains canonical bytes
        // at `S::ID` (`zeropod`'s unchecked `bool::read` also decodes `*b != 0`
        // without UB).
        unsafe { S::view_unchecked(self.0.data()) }
    }
}

/// Host/Miri test hook for `sol_get_sysvar`, mirroring `cpi::miri::INVOKE`.
#[cfg(all(test, not(target_os = "solana"), not(kani)))]
pub(crate) mod test_hook {
    use core::cell::Cell;

    use crate::{Address, ProgramError, Result};

    pub(crate) type SysvarHook = fn(&Address, u64, &mut [u8]) -> Result;

    std::thread_local! {
        pub(crate) static SYSVAR: Cell<Option<SysvarHook>> = const { Cell::new(None) };
        static MOCK_DATA: core::cell::RefCell<Option<(Address, alloc::vec::Vec<u8>)>> =
            const { core::cell::RefCell::new(None) };
    }

    fn dispatch(id: &Address, offset: u64, out: &mut [u8]) -> Result {
        let Some(end) = offset.checked_add(out.len() as u64) else {
            return Err(ProgramError::InvalidArgument);
        };
        MOCK_DATA.with(|slot| {
            let borrow = slot.borrow();
            let Some((expected, bytes)) = borrow.as_ref() else {
                return Err(ProgramError::UnsupportedSysvar);
            };
            if expected != id {
                return Err(ProgramError::UnsupportedSysvar);
            }
            let Ok(start) = usize::try_from(offset) else {
                return Err(ProgramError::InvalidArgument);
            };
            let Ok(end) = usize::try_from(end) else {
                return Err(ProgramError::InvalidArgument);
            };
            let Some(slice) = bytes.get(start..end) else {
                return Err(ProgramError::InvalidArgument);
            };
            out.copy_from_slice(slice);
            Ok(())
        })
    }

    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            SYSVAR.set(None);
            MOCK_DATA.with(|slot| *slot.borrow_mut() = None);
        }
    }

    pub(crate) fn with_mock_sysvar<R>(id: Address, data: &[u8], f: impl FnOnce() -> R) -> R {
        MOCK_DATA.with(|slot| *slot.borrow_mut() = Some((id, data.to_vec())));
        SYSVAR.set(Some(dispatch));
        let _reset = Reset;
        f()
    }
}
