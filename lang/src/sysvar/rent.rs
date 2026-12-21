//! The `Rent` sysvar (`solana_rent::Rent`) and its instruction-scoped cache.

use core::cell::Cell;

use zeropod::{Layout, ZeroPod};

use super::{FixedSysvar, SysvarData, get_fixed, sealed};
use crate::{Address, Result, input::Entry};

/// `solana_rent::Rent`.
#[derive(ZeroPod, Clone, Copy, Debug, PartialEq)]
#[zeropod(crate = zeropod)]
pub struct Rent {
    pub lamports_per_byte_year: u64,
    /// The `f64` threshold's bits: zeropod stores no floats.
    pub exemption_threshold: u64,
    pub burn_percent: u8,
}

impl sealed::Sealed for Rent {}

impl SysvarData for Rent {
    const ID: Address = Address::from_str_const("SysvarRent111111111111111111111111111111111");
    const LEN: Option<usize> = Self::SIZE;
    const IS_RENT: bool = true;
}

impl FixedSysvar for Rent {
    #[inline(always)]
    fn get() -> Result<Self> {
        get_fixed::<Self, 17>()
    }
}

impl Rent {
    /// The lamports an account of `len` bytes needs to be rent exempt:
    /// `(128 + len) · lamports_per_byte_year · exemption_threshold`.
    pub fn minimum_balance(&self, len: usize) -> u64 {
        const TWO: u64 = 2f64.to_bits();
        const ONE: u64 = 1f64.to_bits();
        let lamports = (128 + len as u64) * self.lamports_per_byte_year;
        // SBF has no floating point, so the thresholds the runtime uses, 2 and
        // after SIMD-0194 1, are matched by their bits; only others multiply.
        match self.exemption_threshold {
            TWO => lamports * 2,
            ONE => lamports,
            bits => scale(lamports, f64::from_bits(bits)),
        }
    }
}

#[cold]
fn scale(lamports: u64, threshold: f64) -> u64 {
    (lamports as f64 * threshold) as u64
}

/// Where `init` and settling read the rent: the instruction's `Sysvar<Rent>`
/// account if it has one, or else the syscall; once, the first time an
/// account is created or resized.
pub struct RentSource {
    account: Option<Entry>,
    read: Cell<Option<Rent>>,
}

impl RentSource {
    /// From each field's `Field::rent_account`.
    #[inline(always)]
    pub fn new(account: Option<&Entry>) -> Self {
        // SAFETY: the sysvar's account is read-only, and only read.
        let account = account.map(|account| unsafe { account.alias() });
        Self { account, read: Cell::new(None) }
    }

    /// A second handle to the same account, for after the handler.
    ///
    /// # Safety
    /// As for `Entry::alias`.
    pub(crate) unsafe fn alias(&self) -> Self {
        // SAFETY: forwarded.
        let account = self.account.as_ref().map(|account| unsafe { account.alias() });
        Self { account, read: Cell::new(self.read.get()) }
    }

    /// Read once, from the account or the syscall.
    pub fn get(&self) -> Result<Rent> {
        if let Some(rent) = self.read.get() {
            return Ok(rent);
        }
        let rent = match &self.account {
            // SAFETY: `Sysvar<Rent>` checked the account's address, and the
            // runtime keeps the sysvar there valid.
            Some(account) => Rent::own(unsafe { Rent::view_unchecked(account.data()) }),
            None => Rent::get()?,
        };
        self.read.set(Some(rent));
        Ok(rent)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[allow(deprecated)] // the fields `Rent` still has at the pinned version
    fn rent_matches_the_runtime_for_any_threshold() {
        for exemption_threshold in [2.0f64, 1.0, 1.5, 0.5] {
            let reference = solana_rent::Rent {
                lamports_per_byte: 3480,
                exemption_threshold: exemption_threshold.to_le_bytes(),
                burn_percent: 50,
            };
            let rent = Rent {
                lamports_per_byte_year: 3480,
                exemption_threshold: f64::to_bits(exemption_threshold),
                burn_percent: 50,
            };
            for len in [0, 41, 10_240] {
                assert_eq!(rent.minimum_balance(len), reference.minimum_balance(len));
            }
        }
    }
}
