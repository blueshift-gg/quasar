//! The `Clock` sysvar (`solana_clock::Clock`).

use zeropod::ZeroPod;

use super::{FixedSysvar, SysvarData, get_fixed, sealed};
use crate::{Address, Result};

/// `solana_clock::Clock`.
#[derive(ZeroPod, Clone, Copy, Debug, PartialEq, Eq)]
#[zeropod(crate = zeropod)]
pub struct Clock {
    pub slot: u64,
    pub epoch_start_timestamp: i64,
    pub epoch: u64,
    pub leader_schedule_epoch: u64,
    pub unix_timestamp: i64,
}

impl sealed::Sealed for Clock {}

impl SysvarData for Clock {
    const ID: Address = Address::from_str_const("SysvarC1ock11111111111111111111111111111111");
    const LEN: Option<usize> = Self::SIZE;
}

impl FixedSysvar for Clock {
    #[inline(always)]
    fn get() -> Result<Self> {
        get_fixed::<Self, 40>()
    }
}
