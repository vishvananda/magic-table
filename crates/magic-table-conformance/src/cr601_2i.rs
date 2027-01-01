#![forbid(clippy::wildcard_enum_match_arm)]

//! Gate 3: CR 601.2i Mid-Announcement Silence & `Cancel` Rollback Suite
//! (`design/protocol.md` §2.3 & §5 Phase 2).
//!
//! Drives a Host until an uncommitted CR 601.2 staged prompt (`can_cancel == true`,
//! `in_flight.is_some()`) is posed, then asserts:
//! 1. While uncommitted, opponents receive ZERO `RedactedEvent`s, ZERO
//!    `StreamCursor` sequence/digest change, and `in_flight == None`.
//! 2. Submitting `DecisionAnswer::Cancel` rolls back cleanly to `Priority`
//!    (`in_flight == None`) with ZERO opponent events/cursor bump and identical
//!    acting-seat public board state and legal candidate actions.

use std::collections::{BTreeMap, BTreeSet};

use magic_table_botkit::client::first_legal_answer;
use magic_table_proto::{
    CombatDamageMode, DecisionAnswer, DecisionPurpose, DeckSpec, HostToRunnerMessage, ManaMode,
    PROTOCOL_MINOR, PROTOCOL_VERSION, PromptSpec, RunnerToHostMessage, SeatId, StreamCursor,
};
use magic_table_runner::{HostDriver, sample_deck_red_aggro};

use crate::error::ConformanceError;
use crate::report::{GateResult, GateStatus};

/// Configuration for Gate 3 (`cr601_2i_silence_and_cancel_rollback`).
#[derive(Clone, Debug)]
pub struct Cr6012iConfig {
    /// Format identifier.
    pub format: String,
    /// Starting life total.
    pub starting_life: i32,
    /// Deterministic host seed.
    pub host_seed: u64,
    /// Decks containing at least one targeted/staged spell (e.g., `Lightning Bolt`).
    pub decks: Vec<DeckSpec>,
    /// Maximum steps to search for a `can_cancel == true` staged prompt.
    pub max_steps: usize,
    /// Fail if no `can_cancel == true` prompt was encountered within `max_steps`.
    pub require_cancel_exercised: bool,
}

impl Default for Cr6012iConfig {
    fn default() -> Self {
        Self {
            format: "freeform".to_owned(),
            starting_life: 20,
            host_seed: 0x0000_0000_6012_0001,
            decks: vec![sample_deck_red_aggro(), sample_deck_red_aggro()],
            max_steps: 200,
            require_cancel_exercised: true,
        }
    }
}

/// Executes Gate 3 against any [`HostDriver`].
///
/// # Errors
/// Returns [`ConformanceError`] on host I/O or protocol failure.
pub fn run_cr601_2i_gate(
    config: &Cr6012iConfig,
    host: &mut dyn HostDriver,
) -> Result<GateResult, ConformanceError> {
    let _ = host.request(RunnerToHostMessage::Hello {
        protocol: PROTOCOL_VERSION.to_owned(),
        minor: PROTOCOL_MINOR,
    })?;

    let game_id = "conf-cr601-2i".to_owned();
    let mut reply = host.request(RunnerToHostMessage::NewGame {
        game_id: game_id.clone(),
        format: config.format.clone(),
        host_seed: config.host_seed,
        decks: config.decks.clone(),
        starting_life: config.starting_life,
        mana_mode: ManaMode::EngineAutopay,
        combat_damage_mode: CombatDamageMode::Manual,
        emit_public_view: true,
    })?;

    let mut violations = Vec::new();
    let mut checks_executed = 0usize;
    let mut cancel_exercised = false;

    let mut pre_announce_cursors: BTreeMap<SeatId, StreamCursor> = BTreeMap::new();
    let mut pre_announce_public_cursor: Option<StreamCursor> = None;
    let mut pre_announce_actor_board: Option<(SeatId, Vec<u8>, usize)> = None;
    let mut awaiting_post_cancel_check: Option<SeatId> = None;

    for step_idx in 0..config.max_steps {
        let HostToRunnerMessage::StepResult {
            seat_views,
            public_view,
            prompts,
            silent_seats,
            finished,
            ..
        } = reply
        else {
            violations.push(format!("step {step_idx}: unexpected host reply {reply:?}"));
            break;
        };

        if let Some(actor) = awaiting_post_cancel_check.take() {
            checks_executed += 1;
            // Verify opponents STILL have identical cursor & 0 events after Cancel!
            for (&seat, bundle) in &seat_views {
                if seat == actor {
                    continue;
                }
                if !bundle.events.is_empty() {
                    violations.push(format!(
                        "Cancel rollback leaked {} event(s) to opponent seat {}",
                        bundle.events.len(),
                        seat.0
                    ));
                }
                if let Some(before) = pre_announce_cursors.get(&seat)
                    && (bundle.cursor.seq != before.seq || bundle.cursor.digest != before.digest)
                {
                    violations.push(format!(
                        "Cancel rollback mutated opponent seat {} cursor ({} -> {})",
                        seat.0, before.seq, bundle.cursor.seq
                    ));
                }
            }
            if let (Some(pub_before), Some(pub_now)) = (&pre_announce_public_cursor, &public_view)
                && (!pub_now.events.is_empty()
                    || pub_now.cursor.seq != pub_before.seq
                    || pub_now.cursor.digest != pub_before.digest)
            {
                violations
                    .push("Cancel rollback leaked events or cursor bump to public_view".to_owned());
            }

            // Verify actor returned to Priority with `in_flight == None` and identical board & option count.
            if let Some(actor_bundle) = seat_views.get(&actor) {
                if actor_bundle.observation.in_flight.is_some() {
                    violations.push(
                        "Cancel rollback left observation.in_flight populated for actor".to_owned(),
                    );
                }
                if let Some((prev_actor, prev_board, prev_option_count)) = &pre_announce_actor_board
                    && *prev_actor == actor
                {
                    let now_board = serde_json::to_vec(&actor_bundle.observation)?;
                    if &now_board != prev_board {
                        violations.push(
                            "Cancel rollback altered actor's SeatObservation compared to pre-announcement Priority"
                                .to_owned(),
                        );
                    }
                    if let Some(p) = prompts.iter().find(|pr| pr.controller_seat == actor)
                        && let PromptSpec::SelectAction { options } = &p.spec
                        && options.len() != *prev_option_count
                    {
                        violations.push(format!(
                            "Cancel rollback altered Priority option count (before={prev_option_count}, after={})",
                            options.len()
                        ));
                    }
                }
            }
            cancel_exercised = true;
            break;
        }

        if finished {
            break;
        }

        let Some(prompt) = prompts.first() else {
            violations.push(format!(
                "step {step_idx}: finished=false with zero open prompts"
            ));
            break;
        };

        let actor = prompt.controller_seat;
        if prompt.can_cancel && !cancel_exercised {
            checks_executed += 1;
            // Verify opponent silence & in_flight redaction during uncommitted announcement!
            for (&seat, bundle) in &seat_views {
                if seat == actor {
                    continue;
                }
                if bundle.observation.in_flight.is_some() {
                    violations.push(format!(
                        "Mid-announcement in_flight leaked to opponent seat {}",
                        seat.0
                    ));
                }
                if !silent_seats.contains(&seat) && !bundle.events.is_empty() {
                    violations.push(format!(
                        "Mid-announcement emitted {} event(s) to opponent seat {}",
                        bundle.events.len(),
                        seat.0
                    ));
                }
                if let Some(before) = pre_announce_cursors.get(&seat)
                    && (bundle.cursor.seq != before.seq || bundle.cursor.digest != before.digest)
                {
                    violations.push(format!(
                        "Mid-announcement bumped opponent seat {} cursor ({} -> {})",
                        seat.0, before.seq, bundle.cursor.seq
                    ));
                }
            }
            if let Some(pub_bundle) = &public_view
                && pub_bundle.observation.in_flight.is_some()
            {
                violations.push("Mid-announcement in_flight leaked to public_view".to_owned());
            }

            awaiting_post_cancel_check = Some(actor);
            reply = host.request(RunnerToHostMessage::Step {
                game_id: game_id.clone(),
                actor_seat: actor,
                answer: DecisionAnswer::Cancel {
                    interaction_id: prompt.interaction_id.clone(),
                },
            })?;
            continue;
        }

        // Snapshot pre-announcement state whenever a seat is at Priority.
        if prompt.purpose == DecisionPurpose::Priority {
            pre_announce_cursors.clear();
            for (&seat, bundle) in &seat_views {
                pre_announce_cursors.insert(seat, bundle.cursor.clone());
            }
            pre_announce_public_cursor = public_view.as_ref().map(|b| b.cursor.clone());
            if let Some(actor_bundle) = seat_views.get(&actor)
                && let PromptSpec::SelectAction { options } = &prompt.spec
            {
                let board_bytes = serde_json::to_vec(&actor_bundle.observation)?;
                pre_announce_actor_board = Some((actor, board_bytes, options.len()));
            }
        }

        let answer = first_legal_answer(prompt, &BTreeSet::new());
        reply = host.request(RunnerToHostMessage::Step {
            game_id: game_id.clone(),
            actor_seat: actor,
            answer,
        })?;
    }

    let _ = host.request(RunnerToHostMessage::CloseGame { game_id });

    if config.require_cancel_exercised && !cancel_exercised {
        violations
            .push("no can_cancel=true staged prompt was encountered within max_steps".to_owned());
    }

    let status = if !violations.is_empty() {
        GateStatus::Failed
    } else if cancel_exercised {
        GateStatus::Passed
    } else {
        GateStatus::PassedPartial
    };

    let summary = if violations.is_empty() {
        format!(
            "CR 601.2i mid-announcement silence and Cancel rollback verified (exercised={cancel_exercised}, checks={checks_executed})"
        )
    } else {
        format!("CR 601.2i gate FAILED: {}", violations[0])
    };

    Ok(GateResult {
        gate_name: "cr601_2i_silence_and_cancel_rollback".to_owned(),
        status,
        checks_executed,
        summary,
        violations,
    })
}
