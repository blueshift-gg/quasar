//! The `EpochRewards` sysvar (`solana_epoch_rewards::EpochRewards`).

use zeropod::ZeroPod;

use super::{FixedSysvar, SysvarData, get_fixed, sealed};
use crate::{Address, Result};

/// `solana_epoch_rewards::EpochRewards`, 81 bytes little-endian.
#[derive(ZeroPod, Clone, Copy, Debug, PartialEq, Eq)]
#[zeropod(crate = zeropod)]
pub struct EpochRewards {
    /// Starting block height of the rewards distribution in the current epoch.
    pub distribution_starting_block_height: u64,
    /// Number of partitions in the rewards distribution in the current epoch.
    pub num_partitions: u64,
    /// Blockhash of the parent block of the first block in the epoch.
    pub parent_blockhash: [u8; 32],
    /// Total rewards points calculated for the current epoch.
    pub total_points: u128,
    /// Total rewards calculated for the current epoch, in lamports.
    pub total_rewards: u64,
    /// Rewards currently distributed for the current epoch, in lamports.
    pub distributed_rewards: u64,
    /// Whether the rewards period is active.
    pub active: bool,
}

impl sealed::Sealed for EpochRewards {}

impl SysvarData for EpochRewards {
    const ID: Address = Address::from_str_const("SysvarEpochRewards1111111111111111111111111");
    const LEN: Option<usize> = Self::SIZE;
}

impl FixedSysvar for EpochRewards {
    #[inline(always)]
    fn get() -> Result<Self> {
        get_fixed::<Self, 81>()
    }
}

#[cfg(test)]
mod tests {
    use zeropod::Layout;

    use super::*;
    use crate::sysvar::test_hook::with_mock_sysvar;

    #[test]
    fn size_and_round_trip() {
        assert_eq!(EpochRewards::SIZE, Some(81));
        let rewards = EpochRewards {
            distribution_starting_block_height: 250_000_000,
            num_partitions: 4096,
            parent_blockhash: [0xAB; 32],
            total_points: 0x0123_4567_89AB_CDEF_FEDC_BA98_7654_3210,
            total_rewards: 500_000_000_000,
            distributed_rewards: 250_000_000_000,
            active: true,
        };
        let bytes = zeropod::to_vec(&rewards).unwrap();
        assert_eq!(bytes.len(), 81);
        let view = EpochRewards::view(&bytes).unwrap();
        assert_eq!(view.to_owned(), rewards);
        let fetched = with_mock_sysvar(EpochRewards::ID, &bytes, EpochRewards::get).unwrap();
        assert_eq!(fetched, rewards);
    }
}
