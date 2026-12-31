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
    #[inline(always)]
    pub fn minimum_balance(&self, len: usize) -> u64 {
        const TWO: u64 = 2f64.to_bits();
        const ONE: u64 = 1f64.to_bits();
        let lamports = (128 + len as u64) * self.lamports_per_byte_year;
        // SBF has no floating point, so the thresholds the runtime uses, 2 and
        // after SIMD-0194 1, are matched by their bits; only others scale.
        match self.exemption_threshold {
            TWO => lamports * 2,
            ONE => lamports,
            bits => scale(lamports, bits),
        }
    }
}

/// Integer equivalent of `(lamports as f64 * f64::from_bits(bits)) as u64`,
/// avoiding soft-float compiler builtins on SBF.
#[cold]
#[inline(never)]
fn scale(lamports: u64, bits: u64) -> u64 {
    const MANT_MASK: u64 = (1 << 52) - 1;
    const IMPLICIT_BIT: u64 = 1 << 52;

    let sign = bits >> 63;
    let exp = ((bits >> 52) & 0x7ff) as i64;
    let frac = bits & MANT_MASK;

    if lamports == 0 || sign != 0 || exp == 0 {
        return 0;
    }
    if exp == 0x7ff {
        return if frac == 0 { u64::MAX } else { 0 };
    }

    // Smaller on SBF than leading_zeros(). Since lamports is nonzero,
    // at most seven byte shifts and seven bit shifts put its top bit at 63.
    let mut x = lamports;
    let mut a_exp = 63i64;
    while (x >> 56) == 0 {
        x <<= 8;
        a_exp = a_exp.wrapping_sub(8);
    }
    while (x as i64) >= 0 {
        x <<= 1;
        a_exp = a_exp.wrapping_sub(1);
    }

    // Round to 53 bits, ties to even. A carry into bit 53 can stay in
    // the product since the other factor is strictly below 2^53.
    let mut a_mant = x >> 11;
    let a_rem = x & 0x7ff;
    if a_rem > 0x400 || (a_rem == 0x400 && (a_mant & 1) != 0) {
        a_mant += 1;
    }

    let b_mant = IMPLICIT_BIT | frac;
    let b_exp = exp - 1023;

    // Split at 26 bits so the high part of the product starts at bit 52.
    // The cross products and their sum fit in u64, even if a_mant is 2^53.
    const MASK: u64 = (1 << 26) - 1;
    let (a_hi, a_lo) = (a_mant >> 26, a_mant & MASK);
    let (b_hi, b_lo) = (b_mant >> 26, b_mant & MASK);
    let low = a_lo * b_lo;
    let mid = (low >> 26) + a_hi * b_lo + a_lo * b_hi;
    let hi = a_hi * b_hi + (mid >> 26);
    let lo = ((mid & MASK) << 26) | (low & MASK);

    // The product has 105 or 106 bits. Keep 53 and round once.
    let mut p_exp = a_exp + b_exp;
    let (mut q, rem, half) = if hi >= 1 << 53 {
        p_exp += 1;
        (hi >> 1, ((hi & 1) << 52) | lo, 1 << 52)
    } else {
        (hi, lo, 1 << 51)
    };
    if rem > half || (rem == half && (q & 1) != 0) {
        q += 1;
        if q == (1u64 << 53) {
            q >>= 1;
            p_exp += 1;
        }
    }

    if p_exp < 0 {
        0
    } else if p_exp >= 64 {
        u64::MAX
    } else if p_exp >= 52 {
        q << (p_exp - 52)
    } else {
        q >> (52 - p_exp)
    }
}

/// Where `init` and settling read the rent: the instruction's `Sysvar<Rent>`
/// account if it has one, or else the syscall, called once, the first time an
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

    /// From the account, or from the syscall, called once.
    pub fn get(&self) -> Result<Rent> {
        let rent = if let Some(account) = &self.account {
            // SAFETY: `Sysvar<Rent>` checked the account's address, and the
            // runtime keeps the sysvar there valid.
            Rent::own(unsafe { Rent::view_unchecked(account.data()) })
        } else if let Some(rent) = self.read.get() {
            rent
        } else {
            let rent = Rent::get()?;
            self.read.set(Some(rent));
            rent
        };
        Ok(rent)
    }

    /// The balance that makes `len` bytes of data rent exempt.
    pub(crate) fn minimum_balance(&self, len: usize) -> Result<u64> {
        Ok(self.get()?.minimum_balance(len))
    }
}

#[cfg(test)]
mod tests {
    use proptest::{prelude::*, test_runner::RngSeed};

    use super::*;

    #[test]
    #[allow(deprecated)] // the fields `Rent` still has at the pinned version
    fn rent_matches_the_runtime_for_any_threshold() {
        for exemption_threshold in [2.0f64, 1.0, 1.5, 0.5, 1.0 / 3.0] {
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

    #[test]
    fn scale_matches_f64_edge_cases() {
        let lamports_cases = [
            0u64,
            1,
            2,
            3,
            5,
            7,
            9,
            17,
            3480 * 128,
            (1 << 26) - 1,
            1 << 26,
            (1 << 26) + 1,
            (1u64 << 53) - 1,
            1u64 << 53,
            (1u64 << 53) + 1,
            (1u64 << 53) + 2,
            (1u64 << 53) + 3,
            // Halfway cases when rounding the input to 53 significant bits.
            (1u64 << 63) - 1,
            1u64 << 63,
            (1u64 << 63) | 0x400,
            (1u64 << 63) | 0x401,
            (1u64 << 63) | 0xc00,
            u64::MAX - 1025,
            u64::MAX - 1024,
            u64::MAX - 1023,
            u64::MAX - 1,
            u64::MAX,
        ];
        let threshold_cases = [
            0.0f64.to_bits(),
            (-0.0f64).to_bits(),
            1u64,             // smallest positive subnormal
            (1u64 << 52) - 1, // largest positive subnormal
            f64::MIN_POSITIVE.to_bits(),
            // Around 2^-64, where the largest rounded input first yields 1.
            (959u64 << 52) - 1,
            959u64 << 52,
            (959u64 << 52) + 1,
            (1.0 / 3.0f64).to_bits(),
            0.5f64.to_bits(),
            1.0f64.to_bits() - 1,
            1.0f64.to_bits(),
            1.0f64.to_bits() + 1,
            1.0f64.to_bits() + (1 << 31),
            1.0f64.to_bits() + (1 << 26) - 1,
            1.0f64.to_bits() + (1 << 26),
            1.1f64.to_bits(),
            1.5f64.to_bits(),
            1.5f64.to_bits() + 1,
            2.0f64.to_bits() - 1,
            2.0f64.to_bits(),
            (-1.0f64).to_bits(),
            // Products at the u64 saturation boundary for inputs 1 and 2.
            1086u64 << 52,
            (1087u64 << 52) - 1,
            1087u64 << 52,
            f64::MAX.to_bits(),
            f64::INFINITY.to_bits(),
            f64::NEG_INFINITY.to_bits(),
            f64::NAN.to_bits(),
            0x7fff_ffff_ffff_ffff, // quiet NaN
            0xffff_ffff_ffff_ffff, // negative NaN
        ];
        for lamports in lamports_cases {
            for bits in threshold_cases {
                let expected = (lamports as f64 * f64::from_bits(bits)) as u64;
                assert_eq!(
                    scale(lamports, bits),
                    expected,
                    "lamports={lamports}, bits={bits:#018x} ({})",
                    f64::from_bits(bits)
                );
            }
        }
    }

    fn lamports_strategy() -> impl Strategy<Value = u64> {
        prop_oneof![
            any::<u64>(),
            0u64..1024,
            (1u64 << 53) - 16..=(1u64 << 53) + 16,
            u64::MAX - 16..=u64::MAX,
        ]
    }

    fn threshold_bits_strategy() -> impl Strategy<Value = u64> {
        prop_oneof![
            any::<u64>(),
            // Realistic exponents around 2^-64..2^64.
            (960u64..1088, any::<u64>())
                .prop_map(|(exp, frac)| (exp << 52) | (frac & ((1u64 << 52) - 1))),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            cases: 20_000,
            rng_seed: RngSeed::Fixed(0x5245_4e54),
            ..ProptestConfig::default()
        })]

        #[test]
        fn scale_equals_f64_conversion_for_all_inputs(
            lamports in lamports_strategy(),
            bits in threshold_bits_strategy(),
        ) {
            let expected = (lamports as f64 * f64::from_bits(bits)) as u64;
            prop_assert_eq!(scale(lamports, bits), expected);
        }
    }
}
