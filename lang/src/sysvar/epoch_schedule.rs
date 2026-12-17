//! The `EpochSchedule` sysvar (`solana_epoch_schedule::EpochSchedule`).

use zeropod::ZeroPod;

use super::{FixedSysvar, SysvarData, get_fixed, sealed};
use crate::{Address, Result};

/// Minimum number of slots in a warmup epoch (32).
pub const MINIMUM_SLOTS_PER_EPOCH: u64 = 32;

/// Default number of slots in a normal epoch (432,000).
pub const DEFAULT_SLOTS_PER_EPOCH: u64 = 432_000;

/// Default number of slots before an epoch starts to calculate the leader schedule.
pub const DEFAULT_LEADER_SCHEDULE_SLOT_OFFSET: u64 = DEFAULT_SLOTS_PER_EPOCH;

/// `solana_epoch_schedule::EpochSchedule`, 33 bytes little-endian.
#[derive(ZeroPod, Clone, Copy, Debug, PartialEq, Eq)]
#[zeropod(crate = zeropod)]
pub struct EpochSchedule {
    /// Maximum number of slots in each epoch.
    pub slots_per_epoch: u64,
    /// Number of slots before the start of an epoch to calculate a leader schedule.
    pub leader_schedule_slot_offset: u64,
    /// Whether epochs start short and grow exponentially.
    pub warmup: bool,
    /// First normal-length epoch, `log2(slots_per_epoch) - log2(MINIMUM_SLOTS_PER_EPOCH)`.
    pub first_normal_epoch: u64,
    /// First slot of `first_normal_epoch`, `MINIMUM_SLOTS_PER_EPOCH * (2^first_normal_epoch - 1)`.
    pub first_normal_slot: u64,
}

impl sealed::Sealed for EpochSchedule {}

impl SysvarData for EpochSchedule {
    const ID: Address = Address::from_str_const("SysvarEpochSchedu1e111111111111111111111111");
    const LEN: Option<usize> = Self::SIZE;
}

impl FixedSysvar for EpochSchedule {
    #[inline(always)]
    fn get() -> Result<Self> {
        get_fixed::<Self, 33>()
    }
}

/// `2u64.saturating_pow(exp)` via shift, avoiding overflow traps and keeping
/// symbolic verification tractable.
#[inline(always)]
const fn pow2_saturating(exp: u32) -> u64 {
    if exp >= u64::BITS { u64::MAX } else { 1u64 << exp }
}

impl EpochSchedule {
    /// Length of `epoch` in slots.
    pub const fn get_slots_in_epoch(&self, epoch: u64) -> u64 {
        if epoch < self.first_normal_epoch {
            pow2_saturating((epoch as u32).saturating_add(MINIMUM_SLOTS_PER_EPOCH.trailing_zeros()))
        } else {
            self.slots_per_epoch
        }
    }

    /// Epoch for which `slot` should snapshot staker information for the leader schedule.
    pub const fn get_leader_schedule_epoch(&self, slot: u64) -> u64 {
        if slot < self.first_normal_slot {
            self.get_epoch_and_slot_index(slot).0.saturating_add(1)
        } else {
            let new_slots_since_first_normal_slot = slot.saturating_sub(self.first_normal_slot);
            let new_first_normal_leader_schedule_slot =
                new_slots_since_first_normal_slot.saturating_add(self.leader_schedule_slot_offset);
            let new_epochs_since_first_normal_leader_schedule =
                match new_first_normal_leader_schedule_slot.checked_div(self.slots_per_epoch) {
                    Some(epochs) => epochs,
                    None => 0,
                };
            self.first_normal_epoch.saturating_add(new_epochs_since_first_normal_leader_schedule)
        }
    }

    /// Epoch containing `slot`.
    pub const fn get_epoch(&self, slot: u64) -> u64 {
        self.get_epoch_and_slot_index(slot).0
    }

    /// `(epoch, slot_index)` for `slot`.
    pub const fn get_epoch_and_slot_index(&self, slot: u64) -> (u64, u64) {
        if slot < self.first_normal_slot {
            let sum = slot.saturating_add(MINIMUM_SLOTS_PER_EPOCH).saturating_add(1);
            let trailing_zeros = match sum.checked_next_power_of_two() {
                Some(pow2) => pow2.trailing_zeros(),
                // Matches `solana_epoch_schedule`'s release `0u64.trailing_zeros()`.
                None => u64::BITS,
            };
            let epoch = trailing_zeros
                .saturating_sub(MINIMUM_SLOTS_PER_EPOCH.trailing_zeros())
                .saturating_sub(1);
            let epoch_len =
                pow2_saturating(epoch.saturating_add(MINIMUM_SLOTS_PER_EPOCH.trailing_zeros()));
            let slot_index = slot.saturating_sub(epoch_len.saturating_sub(MINIMUM_SLOTS_PER_EPOCH));
            (epoch as u64, slot_index)
        } else {
            let normal_slot_index = slot.saturating_sub(self.first_normal_slot);
            let normal_epoch_index = match normal_slot_index.checked_div(self.slots_per_epoch) {
                Some(epochs) => epochs,
                None => 0,
            };
            let epoch = self.first_normal_epoch.saturating_add(normal_epoch_index);
            let slot_index = match normal_slot_index.checked_rem(self.slots_per_epoch) {
                Some(rem) => rem,
                None => 0,
            };
            (epoch, slot_index)
        }
    }

    /// First slot of `epoch`.
    pub const fn get_first_slot_in_epoch(&self, epoch: u64) -> u64 {
        if epoch <= self.first_normal_epoch {
            pow2_saturating(epoch as u32).saturating_sub(1).saturating_mul(MINIMUM_SLOTS_PER_EPOCH)
        } else {
            epoch
                .saturating_sub(self.first_normal_epoch)
                .saturating_mul(self.slots_per_epoch)
                .saturating_add(self.first_normal_slot)
        }
    }

    /// Last slot of `epoch`.
    pub const fn get_last_slot_in_epoch(&self, epoch: u64) -> u64 {
        self.get_first_slot_in_epoch(epoch)
            .saturating_add(self.get_slots_in_epoch(epoch))
            .saturating_sub(1)
    }
}

impl EpochScheduleView {
    /// Length of `epoch` in slots.
    pub fn get_slots_in_epoch(&self, epoch: u64) -> u64 {
        self.to_owned().get_slots_in_epoch(epoch)
    }

    /// Epoch for which `slot` should snapshot staker information for the leader schedule.
    pub fn get_leader_schedule_epoch(&self, slot: u64) -> u64 {
        self.to_owned().get_leader_schedule_epoch(slot)
    }

    /// Epoch containing `slot`.
    pub fn get_epoch(&self, slot: u64) -> u64 {
        self.to_owned().get_epoch(slot)
    }

    /// `(epoch, slot_index)` for `slot`.
    pub fn get_epoch_and_slot_index(&self, slot: u64) -> (u64, u64) {
        self.to_owned().get_epoch_and_slot_index(slot)
    }

    /// First slot of `epoch`.
    pub fn get_first_slot_in_epoch(&self, epoch: u64) -> u64 {
        self.to_owned().get_first_slot_in_epoch(epoch)
    }

    /// Last slot of `epoch`.
    pub fn get_last_slot_in_epoch(&self, epoch: u64) -> u64 {
        self.to_owned().get_last_slot_in_epoch(epoch)
    }
}

#[cfg(test)]
mod tests {
    use zeropod::Layout;

    use super::*;
    use crate::sysvar::test_hook::with_mock_sysvar;

    fn mainnet_warmup() -> EpochSchedule {
        // DEFAULT_SLOTS_PER_EPOCH = 432_000 -> next_power_of_two = 524_288 (2^19)
        // first_normal_epoch = 19 - 5 = 14, first_normal_slot = 524_288 - 32 = 524_256
        EpochSchedule {
            slots_per_epoch: DEFAULT_SLOTS_PER_EPOCH,
            leader_schedule_slot_offset: DEFAULT_LEADER_SCHEDULE_SLOT_OFFSET,
            warmup: true,
            first_normal_epoch: 14,
            first_normal_slot: 524_256,
        }
    }

    fn without_warmup() -> EpochSchedule {
        EpochSchedule {
            slots_per_epoch: DEFAULT_SLOTS_PER_EPOCH,
            leader_schedule_slot_offset: DEFAULT_LEADER_SCHEDULE_SLOT_OFFSET,
            warmup: false,
            first_normal_epoch: 0,
            first_normal_slot: 0,
        }
    }

    #[test]
    fn size_and_round_trip() {
        assert_eq!(EpochSchedule::SIZE, Some(33));
        let schedule = mainnet_warmup();
        let bytes = zeropod::to_vec(&schedule).unwrap();
        assert_eq!(bytes.len(), 33);
        let view = EpochSchedule::view(&bytes).unwrap();
        assert_eq!(view.to_owned(), schedule);
        let fetched = with_mock_sysvar(EpochSchedule::ID, &bytes, EpochSchedule::get).unwrap();
        assert_eq!(fetched, schedule);
    }

    #[test]
    fn warmup_epoch_boundaries_and_helpers() {
        let schedule = mainnet_warmup();
        // Warmup epochs 0..14 have lengths 32, 64, 128, ...
        let mut expected_first = 0u64;
        for epoch in 0..14 {
            let len = MINIMUM_SLOTS_PER_EPOCH << epoch;
            assert_eq!(schedule.get_slots_in_epoch(epoch), len);
            assert_eq!(schedule.get_first_slot_in_epoch(epoch), expected_first);
            assert_eq!(schedule.get_last_slot_in_epoch(epoch), expected_first + len - 1);
            assert_eq!(schedule.get_epoch_and_slot_index(expected_first), (epoch, 0));
            assert_eq!(
                schedule.get_epoch_and_slot_index(expected_first + len - 1),
                (epoch, len - 1)
            );
            assert_eq!(schedule.get_leader_schedule_epoch(expected_first), epoch + 1);
            expected_first += len;
        }
        assert_eq!(expected_first, schedule.first_normal_slot);
        // Normal epoch 14
        assert_eq!(schedule.get_slots_in_epoch(14), DEFAULT_SLOTS_PER_EPOCH);
        assert_eq!(schedule.get_first_slot_in_epoch(14), 524_256);
        assert_eq!(schedule.get_last_slot_in_epoch(14), 524_256 + DEFAULT_SLOTS_PER_EPOCH - 1);
        assert_eq!(schedule.get_epoch_and_slot_index(524_256), (14, 0));
        assert_eq!(schedule.get_epoch_and_slot_index(524_256 + 100), (14, 100));
        assert_eq!(schedule.get_leader_schedule_epoch(524_256), 15);
    }

    #[test]
    fn without_warmup_and_extreme_values_never_panic() {
        let schedule = without_warmup();
        assert_eq!(schedule.get_epoch_and_slot_index(0), (0, 0));
        assert_eq!(schedule.get_epoch_and_slot_index(431_999), (0, 431_999));
        assert_eq!(schedule.get_epoch_and_slot_index(432_000), (1, 0));
        assert_eq!(schedule.get_first_slot_in_epoch(2), 864_000);
        assert_eq!(schedule.get_last_slot_in_epoch(2), 1_295_999);

        // Degenerate / boundary values must never overflow or divide by zero.
        let degenerate = EpochSchedule {
            slots_per_epoch: 0,
            leader_schedule_slot_offset: u64::MAX,
            warmup: true,
            first_normal_epoch: u64::MAX,
            first_normal_slot: u64::MAX,
        };
        let _ = degenerate.get_epoch_and_slot_index(u64::MAX);
        let _ = degenerate.get_epoch_and_slot_index(u64::MAX - 1);
        let _ = degenerate.get_leader_schedule_epoch(u64::MAX);
        let _ = degenerate.get_slots_in_epoch(u64::MAX);
        let _ = degenerate.get_first_slot_in_epoch(u64::MAX);
        let _ = degenerate.get_last_slot_in_epoch(u64::MAX);
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;

    #[kani::proof]
    fn epoch_schedule_helpers_never_panic() {
        // Use a power-of-two (or zero) `slots_per_epoch` so division/remainder
        // stays fast in CBMC while exercising all warmup, zero, and overflow branches.
        let use_default: bool = kani::any();
        let shift: u8 = kani::any();
        kani::assume(shift <= 64);
        let slots_per_epoch = if use_default {
            DEFAULT_SLOTS_PER_EPOCH
        } else if shift == 64 {
            0
        } else {
            1u64 << shift
        };
        let schedule = EpochSchedule {
            slots_per_epoch,
            leader_schedule_slot_offset: kani::any(),
            warmup: kani::any(),
            first_normal_epoch: kani::any(),
            first_normal_slot: kani::any(),
        };
        let slot: u64 = kani::any();
        let epoch: u64 = kani::any();
        let _ = schedule.get_epoch_and_slot_index(slot);
        let _ = schedule.get_leader_schedule_epoch(slot);
        let _ = schedule.get_slots_in_epoch(epoch);
        let _ = schedule.get_first_slot_in_epoch(epoch);
        let _ = schedule.get_last_slot_in_epoch(epoch);
    }
}
