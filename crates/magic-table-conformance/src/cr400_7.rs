#![forbid(clippy::wildcard_enum_match_arm)]

//! Gate 2: CR 400.7 Lifecycle, Departed-Source LKI & Face-Down Peek Torture
//! Suite (`design/protocol.md` §5 Phase 2).
//!
//! Verifies live games against any Host adapter for:
//! 1. **CR 400.7 Zone-Move Handle Rotation**: Every visible `ZoneMove` carrying
//!    both `from_handle` and `to_handle` MUST mint a strictly distinct handle
//!    (`from_handle != to_handle`), and post-shuffle handles never alias prior
//!    hidden-zone handles.
//! 2. **Departed-Source LKI Integrity**: Any `StackItemView` whose
//!    `source_handle` is no longer present in visible board/hand/graveyard/exile
//!    zones MUST resolve cleanly in `observation.lki_objects`.
//! 3. **Face-Down Permanents Peek vs Opponent Silence**: Any battlefield
//!    permanent with `face_down == true` MUST hide `card == None` from opponents
//!    and `public_view` while permitting `card == Some(..)` for its controller.

use std::collections::{BTreeMap, BTreeSet};

use magic_table_botkit::BeliefTracker;
use magic_table_botkit::client::first_legal_answer;
use magic_table_proto::{
    ActionCode, AnswerSpec, CombatDamageMode, DecisionAnswer, DecisionPurpose, DeckSpec,
    HostToRunnerMessage, ManaMode, ObjHandle, PROTOCOL_MINOR, PROTOCOL_VERSION, PromptSpec,
    RedactedEvent, RunnerToHostMessage, SeatId, SeatObservation,
};
use magic_table_runner::{HostDriver, sample_deck_mechanics_torture};

use crate::error::ConformanceError;
use crate::report::{GateResult, GateStatus};

/// Configuration for Gate 2 (`cr400_7_lifecycle_lki_facedown`).
#[derive(Clone, Debug)]
pub struct Cr4007Config {
    /// Format identifier.
    pub format: String,
    /// Starting life total.
    pub starting_life: i32,
    /// Match seed.
    pub host_seed: u64,
    /// Per-seat decks (defaults to `sample_deck_mechanics_torture` exercising
    /// Mogg Fanatic LKI + Willbender face-down + mulligan shuffle).
    pub decks: Vec<DeckSpec>,
    /// Maximum steps to play during verification.
    pub max_steps: usize,
    /// Fail if a departed-source `lki_objects` case was never observed.
    pub require_lki_observed: bool,
    /// Fail if a face-down permanent (`face_down == true`) was never observed.
    pub require_facedown_observed: bool,
    /// Force Seat 0 to take 1 mulligan on pregame to exercise `LibraryShuffled`
    /// handle rotation.
    pub force_one_mulligan: bool,
}

impl Default for Cr4007Config {
    fn default() -> Self {
        Self {
            format: "freeform".to_owned(),
            starting_life: 20,
            host_seed: 0x0000_0000_4007_0001,
            decks: vec![
                sample_deck_mechanics_torture(),
                sample_deck_mechanics_torture(),
            ],
            max_steps: 250,
            require_lki_observed: false,
            require_facedown_observed: false,
            force_one_mulligan: true,
        }
    }
}

/// Executes Gate 2 against any [`HostDriver`].
///
/// # Errors
/// Returns [`ConformanceError`] on host I/O or protocol failure.
pub fn run_cr400_7_gate(
    config: &Cr4007Config,
    host: &mut dyn HostDriver,
) -> Result<GateResult, ConformanceError> {
    let _ = host.request(RunnerToHostMessage::Hello {
        protocol: PROTOCOL_VERSION.to_owned(),
        minor: PROTOCOL_MINOR,
    })?;

    let game_id = "conf-cr400-7".to_owned();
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

    let num_seats = u8::try_from(config.decks.len()).unwrap_or(2);
    let mut trackers: BTreeMap<Option<SeatId>, BeliefTracker> = BTreeMap::new();
    for idx in 0..num_seats {
        trackers.insert(
            Some(SeatId(idx)),
            BeliefTracker::new(Some(SeatId(idx)), num_seats),
        );
    }
    trackers.insert(None, BeliefTracker::new(None, num_seats));

    let mut violations = Vec::new();
    let mut checks_executed = 0usize;
    let mut zone_moves_checked = 0usize;
    let mut lki_observed = false;
    let mut facedown_observed = false;
    let mut seat0_pre_mull_handles: BTreeSet<ObjHandle> = BTreeSet::new();
    let mut seat0_mulliganed = false;
    let mut checked_post_mull_handles = false;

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

        // Verify StreamCursor chains, CR 400.7 zone-move handle rotation, LKI, and face-down redaction.
        for (&seat, bundle) in &seat_views {
            if silent_seats.contains(&seat) {
                continue;
            }
            if let Some(tracker) = trackers.get_mut(&Some(seat))
                && let Err(err) = tracker.verify_and_apply_batch(
                    &bundle.cursor,
                    &bundle.events,
                    Some(&bundle.observation),
                )
            {
                violations.push(format!(
                    "step {step_idx} seat {}: cursor verification failed: {err}",
                    seat.0
                ));
            }
            check_events_cr400_7(
                step_idx,
                Some(seat),
                &bundle.events,
                &mut zone_moves_checked,
                &mut violations,
            );
            check_observation_lki_and_facedown(
                step_idx,
                &bundle.observation,
                &mut lki_observed,
                &mut facedown_observed,
                &mut violations,
            );
            checks_executed += 1;
        }

        if let Some(pub_bundle) = &public_view
            && silent_seats.is_empty()
        {
            if let Some(tracker) = trackers.get_mut(&None)
                && let Err(err) = tracker.verify_and_apply_batch(
                    &pub_bundle.cursor,
                    &pub_bundle.events,
                    Some(&pub_bundle.observation),
                )
            {
                violations.push(format!(
                    "step {step_idx} public_view: cursor verification failed: {err}"
                ));
            }
            check_observation_lki_and_facedown(
                step_idx,
                &pub_bundle.observation,
                &mut lki_observed,
                &mut facedown_observed,
                &mut violations,
            );
        }

        // Track mulligan shuffle handle rotation for Seat 0.
        if let Some(s0) = seat_views.get(&SeatId(0))
            && let Some(p0) = s0.observation.players.iter().find(|p| p.seat == SeatId(0))
            && let Some(hand) = &p0.hand
        {
            if !seat0_mulliganed && seat0_pre_mull_handles.is_empty() {
                seat0_pre_mull_handles = hand.iter().map(|o| o.handle).collect();
            } else if seat0_mulliganed && !checked_post_mull_handles {
                for obj in hand {
                    if seat0_pre_mull_handles.contains(&obj.handle) {
                        violations.push(format!(
                            "CR 400.7 shuffle violation: post-mulligan handle {} reused pre-shuffle handle",
                            obj.handle
                        ));
                    }
                }
                checked_post_mull_handles = true;
            }
        }

        if finished || !violations.is_empty() {
            break;
        }

        let Some(prompt) = prompts.first() else {
            violations.push(format!(
                "step {step_idx}: finished=false with zero open prompts"
            ));
            break;
        };

        let answer = if config.force_one_mulligan
            && !seat0_mulliganed
            && prompt.affected_seat == SeatId(0)
            && prompt.purpose == DecisionPurpose::MulliganKeepOrToss
        {
            if let PromptSpec::SelectAction { options } = &prompt.spec
                && let Some(mull) = options
                    .iter()
                    .find(|opt| opt.semantic.action == Some(ActionCode::Decline))
            {
                seat0_mulliganed = true;
                DecisionAnswer::Submit {
                    interaction_id: prompt.interaction_id.clone(),
                    payload: AnswerSpec::Choose {
                        choice_id: mull.choice_id.clone(),
                    },
                }
            } else {
                first_legal_answer(prompt, &BTreeSet::new())
            }
        } else {
            first_legal_answer(prompt, &BTreeSet::new())
        };

        reply = host.request(RunnerToHostMessage::Step {
            game_id: game_id.clone(),
            actor_seat: prompt.controller_seat,
            answer,
        })?;
    }

    let _ = host.request(RunnerToHostMessage::CloseGame { game_id });

    if config.require_lki_observed && !lki_observed {
        violations.push("departed-source lki_objects was never exercised".to_owned());
    }
    if config.require_facedown_observed && !facedown_observed {
        violations.push("face-down permanent redaction was never exercised".to_owned());
    }

    let status = if !violations.is_empty() {
        GateStatus::Failed
    } else if lki_observed && facedown_observed {
        GateStatus::Passed
    } else {
        GateStatus::PassedPartial
    };

    let summary = format!(
        "Checked {checks_executed} projections and {zone_moves_checked} zone moves (lki_observed={lki_observed}, facedown_observed={facedown_observed}, shuffle_checked={checked_post_mull_handles})"
    );

    Ok(GateResult {
        gate_name: "cr400_7_lifecycle_lki_facedown".to_owned(),
        status,
        checks_executed,
        summary,
        violations,
    })
}

fn check_events_cr400_7(
    step_idx: usize,
    viewer: Option<SeatId>,
    events: &[RedactedEvent],
    zone_moves_checked: &mut usize,
    violations: &mut Vec<String>,
) {
    for event in events {
        if let RedactedEvent::ZoneMove {
            from_handle: Some(h_from),
            to_handle: Some(h_to),
            from,
            to,
            ..
        } = event
        {
            *zone_moves_checked += 1;
            if from.zone != to.zone && h_from == h_to {
                violations.push(format!(
                    "step {step_idx} viewer {viewer:?}: CR 400.7 violation — handle {h_from} reused across {:?} -> {:?}",
                    from.zone, to.zone
                ));
            }
        }
    }
}

fn check_observation_lki_and_facedown(
    step_idx: usize,
    obs: &SeatObservation,
    lki_observed: &mut bool,
    facedown_observed: &mut bool,
    violations: &mut Vec<String>,
) {
    let mut visible_handles = BTreeSet::new();
    for player in &obs.players {
        if let Some(hand) = &player.hand {
            for obj in hand {
                visible_handles.insert(obj.handle);
            }
        }
        for perm in &player.battlefield {
            visible_handles.insert(perm.handle);
            if perm.face_down {
                *facedown_observed = true;
                let viewer_may_peek =
                    obs.viewer == Some(perm.controller) || obs.viewer == Some(player.controlled_by);
                if !viewer_may_peek && perm.card.is_some() {
                    violations.push(format!(
                        "step {step_idx} viewer {:?}: face-down permanent {} leaked true card identity {:?}",
                        obs.viewer, perm.handle, perm.card
                    ));
                }
            }
        }
        for obj in player
            .graveyard
            .iter()
            .chain(player.exile.iter())
            .chain(player.command.iter())
        {
            visible_handles.insert(obj.handle);
        }
    }

    let lki_handles: BTreeSet<ObjHandle> = obs.lki_objects.iter().map(|l| l.handle).collect();
    if !lki_handles.is_empty() {
        *lki_observed = true;
    }

    for item in &obs.stack {
        if let Some(source) = item.source_handle
            && !visible_handles.contains(&source)
            && !lki_handles.contains(&source)
        {
            violations.push(format!(
                "step {step_idx} viewer {:?}: stack item {} references departed source_handle {} missing from lki_objects",
                obs.viewer, item.handle, source
            ));
        }
    }
}
