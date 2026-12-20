//! The `LastRestartSlot` sysvar (`solana_last_restart_slot::LastRestartSlot`).

use zeropod::ZeroPod;

use super::{FixedSysvar, SysvarData, get_fixed, sealed};
use crate::{Address, Result};

/// `solana_last_restart_slot::LastRestartSlot`, 8 bytes little-endian.
#[derive(ZeroPod, Clone, Copy, Debug, PartialEq, Eq)]
#[zeropod(crate = zeropod)]
pub struct LastRestartSlot {
    /// The last restart slot, or 0 if no restart has occurred.
    pub last_restart_slot: u64,
}

impl sealed::Sealed for LastRestartSlot {}

impl SysvarData for LastRestartSlot {
    const ID: Address = Address::from_str_const("SysvarLastRestartS1ot1111111111111111111111");
    const LEN: Option<usize> = Self::SIZE;
}

impl FixedSysvar for LastRestartSlot {
    #[inline(always)]
    fn get() -> Result<Self> {
        get_fixed::<Self, 8>()
    }
}

#[cfg(test)]
mod tests {
    use zeropod::Layout;

    use super::*;
    use crate::sysvar::test_hook::with_mock_sysvar;

    #[test]
    fn size_and_round_trip() {
        assert_eq!(LastRestartSlot::SIZE, Some(8));
        let restart = LastRestartSlot { last_restart_slot: 314_159_265 };
        let bytes = zeropod::to_vec(&restart).unwrap();
        assert_eq!(bytes.len(), 8);
        let view = LastRestartSlot::view(&bytes).unwrap();
        assert_eq!(view.to_owned(), restart);
        let fetched = with_mock_sysvar(LastRestartSlot::ID, &bytes, LastRestartSlot::get).unwrap();
        assert_eq!(fetched, restart);
    }
}
