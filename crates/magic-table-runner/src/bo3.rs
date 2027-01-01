#![forbid(clippy::wildcard_enum_match_arm)]

//! Best-of-3 `DeckPartition` sideboarding (CR 100.4a) and CR 733.2
//! `LoopShortcut` match-control helpers (`design/protocol.md` §3.3 & §5 Phase 3).

use std::collections::BTreeMap;

use magic_table_proto::{
    AnswerSpec, CardRef, DecisionAnswer, DecisionPrompt, DecisionPurpose, DeckCardEntry, DeckSpec,
    InteractionId, PromptSlotKind, PromptSpec, SeatId,
};
use serde::{Deserialize, Serialize};

use crate::bot::BotDriver;
use crate::error::RunnerError;
use crate::host::HostDriver;
use crate::runner::{MatchConfig, MatchOutcome, MatchRunner};

/// Payload carried inside `PromptSpec::MatchControl { control_kind: "deck_partition" }`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeckPartitionPromptPayload {
    /// Combined main + sideboard card pool available to this seat.
    pub pool: Vec<DeckCardEntry>,
    /// Current main-deck counts prior to sideboarding.
    pub current_main: Vec<DeckCardEntry>,
    /// Inclusive minimum cards required in main deck (e.g., `60` Constructed, or deck-specific).
    pub min_main: u32,
    /// Optional maximum cards allowed in main deck.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_main: Option<u32>,
}

/// Payload carried inside `AnswerSpec::MatchControl` replying to `deck_partition`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeckPartitionAnswerPayload {
    /// Chosen main-deck entries (remaining cards from `pool` stay in sideboard).
    pub main: Vec<DeckCardEntry>,
}

/// Payload for `PromptSpec::MatchControl { control_kind: "propose_loop_shortcut" }`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoopShortcutProposal {
    /// Proposing seat.
    pub proposer: SeatId,
    /// Number of iterations proposed (CR 733.2a).
    pub iterations: u32,
    /// Machine-readable loop action tag or sequence description.
    pub loop_tag: String,
}

/// Payload for `AnswerSpec::MatchControl` responding to `reply_loop_shortcut`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoopShortcutReply {
    /// Whether the opponent accepts the proposed iteration count.
    pub accepted: bool,
    /// Optional counter-proposed smaller iteration count if interrupting early (CR 733.2b).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interrupt_after: Option<u32>,
}

/// Builds a `DecisionPrompt` requesting between-games Bo3 sideboarding for `seat`.
///
/// # Errors
/// Returns [`RunnerError::Json`] if payload serialization fails.
pub fn build_deck_partition_prompt(
    decision_seq: u64,
    seat: SeatId,
    current_deck: &DeckSpec,
    min_main: u32,
    max_main: Option<u32>,
) -> Result<DecisionPrompt, RunnerError> {
    let pool = combine_deck_pool(current_deck);
    let payload = DeckPartitionPromptPayload {
        pool,
        current_main: current_deck.main.clone(),
        min_main,
        max_main,
    };
    Ok(DecisionPrompt {
        decision_seq,
        interaction_id: InteractionId(format!("sb_{decision_seq:04}_s{}", seat.0)),
        affected_seat: seat,
        controller_seat: seat,
        slot_kind: PromptSlotKind::Normal,
        purpose: DecisionPurpose::BetweenGamesSideboard,
        source_handle: None,
        source_card: None,
        can_cancel: false,
        cancel_only: false,
        spec: PromptSpec::MatchControl {
            control_kind: "deck_partition".to_owned(),
            details: serde_json::to_value(payload)?,
        },
        extensions: BTreeMap::new(),
    })
}

/// Builds a `DecisionPrompt` asking `responder` to accept or interrupt a CR 733.2 loop shortcut.
///
/// # Errors
/// Returns [`RunnerError::Json`] if serialization fails.
pub fn build_loop_shortcut_reply_prompt(
    decision_seq: u64,
    responder: SeatId,
    proposal: &LoopShortcutProposal,
) -> Result<DecisionPrompt, RunnerError> {
    Ok(DecisionPrompt {
        decision_seq,
        interaction_id: InteractionId(format!("loop_{decision_seq:04}_s{}", responder.0)),
        affected_seat: responder,
        controller_seat: responder,
        slot_kind: PromptSlotKind::Normal,
        purpose: DecisionPurpose::LoopShortcut,
        source_handle: None,
        source_card: None,
        can_cancel: false,
        cancel_only: false,
        spec: PromptSpec::MatchControl {
            control_kind: "reply_loop_shortcut".to_owned(),
            details: serde_json::to_value(proposal)?,
        },
        extensions: BTreeMap::new(),
    })
}

/// Parses and validates a submitted [`DecisionAnswer`] against the seat's exact
/// combined main + sideboard card pool, returning the updated [`DeckSpec`].
///
/// # Errors
/// Returns [`RunnerError::InvalidConfig`] if card counts violate pool conservation
/// or `min_main` / `max_main` bounds.
pub fn apply_deck_partition_answer(
    original_deck: &DeckSpec,
    answer: &DecisionAnswer,
    min_main: u32,
    max_main: Option<u32>,
) -> Result<DeckSpec, RunnerError> {
    let details = match answer {
        DecisionAnswer::Submit {
            payload: AnswerSpec::MatchControl { details },
            ..
        } => details,
        DecisionAnswer::Submit { .. } | DecisionAnswer::Cancel { .. } | DecisionAnswer::Concede => {
            return Err(RunnerError::InvalidConfig(
                "expected MatchControl answer for deck_partition".to_owned(),
            ));
        }
    };

    let parsed: DeckPartitionAnswerPayload = serde_json::from_value(details.clone())?;
    let mut pool_counts: BTreeMap<String, (CardRef, u32)> = BTreeMap::new();
    for entry in combine_deck_pool(original_deck) {
        let e = pool_counts
            .entry(entry.card.full_name.clone())
            .or_insert_with(|| (entry.card.clone(), 0));
        e.1 = e.1.saturating_add(entry.count);
    }

    let mut chosen_main: BTreeMap<String, (CardRef, u32)> = BTreeMap::new();
    let mut main_total: u32 = 0;
    for entry in parsed.main {
        if entry.count == 0 {
            continue;
        }
        let Some((_, available)) = pool_counts.get_mut(&entry.card.full_name) else {
            return Err(RunnerError::InvalidConfig(format!(
                "sideboarded card '{}' is not in seat's registered pool",
                entry.card.full_name
            )));
        };
        if entry.count > *available {
            return Err(RunnerError::InvalidConfig(format!(
                "requested {} copies of '{}', only {} available in pool",
                entry.count, entry.card.full_name, *available
            )));
        }
        *available -= entry.count;
        main_total = main_total.saturating_add(entry.count);
        let m = chosen_main
            .entry(entry.card.full_name.clone())
            .or_insert_with(|| (entry.card, 0));
        m.1 = m.1.saturating_add(entry.count);
    }

    if main_total < min_main {
        return Err(RunnerError::InvalidConfig(format!(
            "sideboarded main deck size {main_total} below minimum {min_main}"
        )));
    }
    if let Some(cap) = max_main
        && main_total > cap
    {
        return Err(RunnerError::InvalidConfig(format!(
            "sideboarded main deck size {main_total} exceeds maximum {cap}"
        )));
    }

    let main = chosen_main
        .into_values()
        .map(|(card, count)| DeckCardEntry { card, count })
        .collect();
    let sideboard = pool_counts
        .into_values()
        .filter(|(_, rem)| *rem > 0)
        .map(|(card, count)| DeckCardEntry { card, count })
        .collect();

    Ok(DeckSpec {
        main,
        sideboard,
        commanders: original_deck.commanders.clone(),
        companion: original_deck.companion.clone(),
    })
}

/// Configuration for a Best-of-3 match with between-games sideboarding.
#[derive(Clone, Debug)]
pub struct Bo3Config {
    /// Base match configuration for game 1 (seed is incremented per game).
    pub base_config: MatchConfig,
    /// Minimum main-deck size enforced during sideboarding.
    pub min_main_cards: u32,
    /// Number of game wins required to win the match (default `2`).
    pub wins_needed: u8,
}

/// Result of a Best-of-3 match.
#[derive(Clone, Debug)]
pub struct Bo3Outcome {
    /// Individual game outcomes in play order.
    pub games: Vec<MatchOutcome>,
    /// Match wins per seat.
    pub game_wins: BTreeMap<SeatId, u8>,
    /// Overall match winner, if any.
    pub match_winner: Option<SeatId>,
    /// Final sideboarded decks used in the last game.
    pub final_decks: Vec<DeckSpec>,
}

/// Runs a Best-of-3 series using a fresh Host and Bot factory per game,
/// optionally invoking `sideboard_fn` between games to transform decks via
/// [`build_deck_partition_prompt`] / [`apply_deck_partition_answer`].
///
/// # Errors
/// Returns [`RunnerError`] if any game or sideboard partition fails.
pub fn run_best_of_three<FH, FB, FS>(
    bo3: &Bo3Config,
    mut make_host: FH,
    mut make_bots: FB,
    mut sideboard_fn: FS,
) -> Result<Bo3Outcome, RunnerError>
where
    FH: FnMut() -> Result<Box<dyn HostDriver>, RunnerError>,
    FB: FnMut() -> Result<Vec<Box<dyn BotDriver>>, RunnerError>,
    FS: FnMut(SeatId, &DecisionPrompt, &DeckSpec) -> DecisionAnswer,
{
    let mut current_decks = bo3.base_config.decks.clone();
    let mut game_wins: BTreeMap<SeatId, u8> = BTreeMap::new();
    let mut games = Vec::new();
    let max_games = usize::from(bo3.wins_needed) * 2 + 1;

    for game_idx in 0..max_games {
        let mut cfg = bo3.base_config.clone();
        cfg.game_id = format!("{}-g{}", bo3.base_config.game_id, game_idx + 1);
        cfg.match_seed = bo3
            .base_config
            .match_seed
            .wrapping_add(u64::try_from(game_idx).unwrap_or(0));
        cfg.decks.clone_from(&current_decks);

        let mut host = make_host()?;
        let mut bots = make_bots()?;
        let outcome = MatchRunner::run_with_drivers::<_, std::io::Sink>(
            &cfg,
            host.as_mut(),
            &mut bots,
            None,
        )?;
        for &winner in &outcome.winners {
            *game_wins.entry(winner).or_insert(0) += 1;
        }
        games.push(outcome);

        if let Some((&winner, _)) = game_wins.iter().find(|&(_, &w)| w >= bo3.wins_needed) {
            return Ok(Bo3Outcome {
                games,
                game_wins,
                match_winner: Some(winner),
                final_decks: current_decks,
            });
        }

        // Between-games Bo3 sideboarding via `DeckPartition`.
        for (seat_idx, deck) in current_decks.iter_mut().enumerate() {
            let seat = SeatId(u8::try_from(seat_idx).unwrap_or(0));
            let prompt = build_deck_partition_prompt(
                u64::try_from(game_idx + 1).unwrap_or(1),
                seat,
                deck,
                bo3.min_main_cards,
                None,
            )?;
            let answer = sideboard_fn(seat, &prompt, deck);
            *deck = apply_deck_partition_answer(deck, &answer, bo3.min_main_cards, None)?;
        }
    }

    Ok(Bo3Outcome {
        games,
        game_wins,
        match_winner: None,
        final_decks: current_decks,
    })
}

fn combine_deck_pool(deck: &DeckSpec) -> Vec<DeckCardEntry> {
    let mut combined: BTreeMap<String, (CardRef, u32)> = BTreeMap::new();
    for entry in deck.main.iter().chain(deck.sideboard.iter()) {
        let slot = combined
            .entry(entry.card.full_name.clone())
            .or_insert_with(|| (entry.card.clone(), 0));
        slot.1 = slot.1.saturating_add(entry.count);
    }
    combined
        .into_values()
        .map(|(card, count)| DeckCardEntry { card, count })
        .collect()
}

#[cfg(test)]
mod tests {
    use magic_table_botkit::client::first_legal_answer;
    use std::collections::BTreeSet;

    use crate::mock_host::sample_deck_red_aggro;

    use super::*;

    #[test]
    fn deck_partition_validates_pool_conservation_and_allows_sideboard_swaps() {
        let original = sample_deck_red_aggro();
        let prompt =
            build_deck_partition_prompt(1, SeatId(0), &original, 20, None).expect("build prompt");
        let answer = first_legal_answer(&prompt, &BTreeSet::new());
        let kept = apply_deck_partition_answer(&original, &answer, 20, None)
            .expect("no-op partition succeeds");
        let orig_main: u32 = original.main.iter().map(|e| e.count).sum();
        let kept_main: u32 = kept.main.iter().map(|e| e.count).sum();
        assert_eq!(orig_main, kept_main);

        // Swap 2 Shocks out for 2 Mogg Fanatics from sideboard!
        let mut swapped_main = original.main.clone();
        for entry in &mut swapped_main {
            if entry.card.full_name == "Shock" {
                entry.count -= 2;
            }
        }
        swapped_main.push(original.sideboard[0].clone()); // 2 Mogg Fanatic
        let swap_answer = DecisionAnswer::Submit {
            interaction_id: prompt.interaction_id,
            payload: AnswerSpec::MatchControl {
                details: serde_json::json!({ "main": swapped_main }),
            },
        };
        let swapped = apply_deck_partition_answer(&original, &swap_answer, 20, None)
            .expect("legal swap succeeds");
        assert!(
            swapped
                .main
                .iter()
                .any(|e| e.card.full_name == "Mogg Fanatic" && e.count == 2)
        );
        assert!(
            swapped
                .sideboard
                .iter()
                .any(|e| e.card.full_name == "Shock" && e.count == 2)
        );
    }
}
