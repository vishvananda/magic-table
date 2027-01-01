#![forbid(clippy::wildcard_enum_match_arm)]

//! Deterministic `SplitMix64` seed derivation (`design/protocol.md` §1.4).

use magic_table_proto::SeatId;

const HOST_SEED_XOR: u64 = 0x484f_5354_5345_4544;
const BOT_SEED_GAMMA: u64 = 0x9e37_79b9_7f4a_7c15;

/// Deterministic `SplitMix64` mixing function.
#[must_use]
pub const fn splitmix64(x: u64) -> u64 {
    let mut z = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// Derives the private authoritative Host RNG seed from `match_seed`
/// (`splitmix64(match_seed ^ 0x484f_5354_5345_4544)`). Never disclosed to bots.
#[must_use]
pub const fn derive_host_seed(match_seed: u64) -> u64 {
    splitmix64(match_seed ^ HOST_SEED_XOR)
}

/// Derives the per-seat deterministic Bot RNG seed from `match_seed` and `seat`.
#[must_use]
pub const fn derive_bot_seed(match_seed: u64, seat: SeatId) -> u64 {
    let seat_factor = (seat.0 as u64 + 1).wrapping_mul(BOT_SEED_GAMMA);
    splitmix64(match_seed ^ seat_factor)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_and_bot_seeds_are_deterministic_and_distinct() {
        let host = derive_host_seed(12345);
        let b0 = derive_bot_seed(12345, SeatId(0));
        let b1 = derive_bot_seed(12345, SeatId(1));

        assert_eq!(host, derive_host_seed(12345));
        assert_ne!(host, b0);
        assert_ne!(host, b1);
        assert_ne!(b0, b1);
    }
}
