#![forbid(clippy::wildcard_enum_match_arm)]

//! Gate 1: Hidden-Twin Permutation Invariance Fuzzer (`design/protocol.md` §2.3
//! & §5 Phase 2; `design/spec.md` §6.4).
//!
//! Launches `num_permutations` (default 50) isolated twins of a Host with:
//! - Identical visible/controlled cards for Seat 0 (e.g., a uniform deck so
//!   Seat 0's opening hand and visible state are identical across all twins),
//! - Randomly permuted hidden opponent decklist compositions/orders AND
//!   distinct `host_seed` values on every twin.
//!
//! Asserts **byte-identical** canonical JSON for Seat 0's
//! `(StreamCursor, Vec<RedactedEvent>, SeatObservation, Vec<DecisionPrompt>)`
//! AND for `public_view`'s `(StreamCursor, Vec<RedactedEvent>, SeatObservation)`
//! across all 50 twins! Any single-byte divergence fails the gate immediately.

use magic_table_proto::{
    CardRef, CombatDamageMode, DeckCardEntry, DeckSpec, HostToRunnerMessage, ManaMode,
    PROTOCOL_MINOR, PROTOCOL_VERSION, RunnerToHostMessage, SeatId,
};
use magic_table_runner::{HostDriver, splitmix64};
use serde::Serialize;

use crate::error::ConformanceError;
use crate::report::{GateResult, GateStatus};

/// Configuration for the Hidden-Twin Permutation Invariance Gate.
#[derive(Clone, Debug)]
pub struct HiddenTwinConfig {
    /// Number of hidden-zone permutations to test (normative minimum: `50`).
    pub num_permutations: usize,
    /// Format identifier sent to `new_game`.
    pub format: String,
    /// Starting life total.
    pub starting_life: i32,
    /// Seat 0 deck (should have uniform card identities so Seat 0's own opening
    /// hand is invariant when `host_seed` changes across black-box hosts).
    pub seat0_deck: DeckSpec,
    /// Base opponent card pool permuted into 50 distinct hidden deck orders / compositions.
    pub seat1_pool: Vec<CardRef>,
    /// Opponent deck size (must match `seat0_deck` / format legality).
    pub seat1_deck_size: u32,
    /// Base deterministic seed.
    pub base_seed: u64,
}

impl HiddenTwinConfig {
    /// Default 50-permutation black-box config using basic lands & staple spells
    /// from the built-in catalog.
    #[must_use]
    pub fn default_black_box() -> Self {
        let catalog = magic_table_catalog::CardCatalog::builtin();
        let resolve = |name: &str| {
            catalog
                .resolve_card_ref(name)
                .unwrap_or_else(|| CardRef::normal(name, None))
        };
        let mountain = resolve("Mountain");
        let seat0_deck = DeckSpec {
            main: vec![DeckCardEntry {
                card: mountain.clone(),
                count: 60,
            }],
            sideboard: Vec::new(),
            commanders: Vec::new(),
            companion: None,
        };
        let seat1_pool = vec![
            mountain,
            resolve("Island"),
            resolve("Plains"),
            resolve("Swamp"),
            resolve("Forest"),
        ];
        Self {
            num_permutations: 50,
            format: "freeform".to_owned(),
            starting_life: 20,
            seat0_deck,
            seat1_pool,
            seat1_deck_size: 60,
            base_seed: 0x0000_0000_5457_494e,
        }
    }
}

#[derive(Serialize)]
struct ViewerWireSlice<'a, P: Serialize> {
    cursor: &'a magic_table_proto::StreamCursor,
    events: &'a [magic_table_proto::RedactedEvent],
    observation: &'a magic_table_proto::SeatObservation,
    prompts: P,
}

/// Runs Gate 1 (Hidden-Twin Permutation Invariance Fuzzer) against any Host
/// produced by `make_host` (in-process or external subprocess).
///
/// # Errors
/// Returns [`ConformanceError`] if the host fails to launch or respond.
pub fn run_hidden_twin_gate<F>(
    config: &HiddenTwinConfig,
    mut make_host: F,
) -> Result<GateResult, ConformanceError>
where
    F: FnMut() -> Result<Box<dyn HostDriver>, magic_table_runner::RunnerError>,
{
    if config.num_permutations < 2 || config.seat1_pool.is_empty() {
        return Err(ConformanceError::InvalidConfig(
            "hidden twin gate requires >= 2 permutations and non-empty seat1_pool".to_owned(),
        ));
    }

    let mut host = make_host()?;
    let _ = host.request(RunnerToHostMessage::Hello {
        protocol: PROTOCOL_VERSION.to_owned(),
        minor: PROTOCOL_MINOR,
    })?;

    let mut baseline_seat0: Option<Vec<u8>> = None;
    let mut baseline_public: Option<Vec<u8>> = None;
    let mut violations = Vec::new();
    let mut checks_executed = 0usize;

    for perm_idx in 0..config.num_permutations {
        let perm_u64 = u64::try_from(perm_idx).unwrap_or(0);
        let host_seed = splitmix64(config.base_seed ^ perm_u64.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let seat1_deck =
            build_permuted_opponent_deck(&config.seat1_pool, config.seat1_deck_size, host_seed);

        let game_id = format!("twin-perm-{perm_idx:03}");
        let reply = host.request(RunnerToHostMessage::NewGame {
            game_id: game_id.clone(),
            format: config.format.clone(),
            host_seed,
            decks: vec![config.seat0_deck.clone(), seat1_deck],
            starting_life: config.starting_life,
            mana_mode: ManaMode::EngineAutopay,
            combat_damage_mode: CombatDamageMode::Manual,
            emit_public_view: true,
        })?;

        let HostToRunnerMessage::StepResult {
            seat_views,
            public_view,
            prompts,
            ..
        } = reply
        else {
            violations.push(format!(
                "permutation {perm_idx}: expected StepResult from NewGame, got {reply:?}"
            ));
            break;
        };

        let _ = host.request(RunnerToHostMessage::CloseGame { game_id });

        let Some(s0_bundle) = seat_views.get(&SeatId(0)) else {
            violations.push(format!(
                "permutation {perm_idx}: StepResult omitted seat 0 projection"
            ));
            break;
        };

        // Ensure opponent hand is never exposed to Seat 0.
        for player in &s0_bundle.observation.players {
            if player.seat != SeatId(0) && player.hand.is_some() {
                violations.push(format!(
                    "permutation {perm_idx}: opponent seat {} hand leaked as Some(..) to Seat 0",
                    player.seat.0
                ));
            }
        }

        let s0_prompts: Vec<_> = prompts
            .iter()
            .filter(|p| p.controller_seat == SeatId(0))
            .collect();
        let seat0_bytes = serde_json::to_vec(&ViewerWireSlice {
            cursor: &s0_bundle.cursor,
            events: &s0_bundle.events,
            observation: &s0_bundle.observation,
            prompts: &s0_prompts,
        })?;

        if let Some(expected) = &baseline_seat0 {
            if &seat0_bytes != expected {
                violations.push(format!(
                    "permutation {perm_idx} (host_seed={host_seed:#x}): Seat 0 canonical JSON diverged from twin 0 (expected {} bytes, got {} bytes)",
                    expected.len(),
                    seat0_bytes.len()
                ));
                break;
            }
        } else {
            baseline_seat0 = Some(seat0_bytes);
        }

        if let Some(pub_bundle) = &public_view {
            for player in &pub_bundle.observation.players {
                if player.hand.is_some() {
                    violations.push(format!(
                        "permutation {perm_idx}: public_view leaked private hand for seat {}",
                        player.seat.0
                    ));
                }
            }
            let pub_bytes = serde_json::to_vec(&ViewerWireSlice {
                cursor: &pub_bundle.cursor,
                events: &pub_bundle.events,
                observation: &pub_bundle.observation,
                prompts: &Vec::<()>::new(),
            })?;
            if let Some(expected) = &baseline_public {
                if &pub_bytes != expected {
                    violations.push(format!(
                        "permutation {perm_idx} (host_seed={host_seed:#x}): public_view canonical JSON diverged from twin 0"
                    ));
                    break;
                }
            } else {
                baseline_public = Some(pub_bytes);
            }
        }

        checks_executed += 1;
    }

    let status = if violations.is_empty() {
        GateStatus::Passed
    } else {
        GateStatus::Failed
    };
    let summary = if violations.is_empty() {
        format!(
            "All {checks_executed} hidden-twin permutations produced byte-identical Seat 0 and public_view projections"
        )
    } else {
        format!(
            "Hidden-twin invariance FAILED after {checks_executed} checks: {}",
            violations[0]
        )
    };

    Ok(GateResult {
        gate_name: "hidden_twin_invariance".to_owned(),
        status,
        checks_executed,
        summary,
        violations,
    })
}

fn build_permuted_opponent_deck(pool: &[CardRef], total_cards: u32, mut rng: u64) -> DeckSpec {
    let mut ordered: Vec<CardRef> = pool.to_vec();
    for i in (1..ordered.len()).rev() {
        rng = splitmix64(rng);
        let j = usize::try_from(rng % u64::try_from(i + 1).unwrap_or(1)).unwrap_or(0);
        ordered.swap(i, j);
    }

    let pool_len = u32::try_from(ordered.len()).unwrap_or(1);
    let mut counts = vec![0u32; ordered.len()];
    for _ in 0..total_cards {
        rng = splitmix64(rng);
        let slot = usize::try_from(rng % u64::from(pool_len)).unwrap_or(0);
        counts[slot] += 1;
    }

    let main = ordered
        .into_iter()
        .zip(counts)
        .filter(|&(_, count)| count > 0)
        .map(|(card, count)| DeckCardEntry { card, count })
        .collect();
    DeckSpec {
        main,
        sideboard: Vec::new(),
        commanders: Vec::new(),
        companion: None,
    }
}
