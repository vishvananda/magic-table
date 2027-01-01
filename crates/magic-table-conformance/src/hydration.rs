#![forbid(clippy::wildcard_enum_match_arm)]

//! Gate 4: Hydration Fidelity Gate (`R-OBS-1`, `design/protocol.md` §5 Phase 2).
//!
//! Replays captured or live wire [`SeatObservation`]s through a [`StateHydrator`]
//! and structurally diffs the re-projected observation against the authoritative
//! wire snapshot across life, counters, zone sizes, mana pools, stack items,
//! LKI objects, global effects, and every permanent's derived P/T, types,
//! keywords, modifiers, attachments, tapped/damage, and combat state.

use magic_table_proto::{PermanentView, PlayerView, SeatObservation, StackItemView};
use serde::{Deserialize, Serialize};

use crate::report::{GateResult, GateStatus};

/// One field-level divergence detected between a wire [`SeatObservation`] and
/// a hydrated + re-projected observation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HydrationDiff {
    /// Structured JSON-like field path (e.g., `"players[0].battlefield[2].derived.power"`).
    pub path: String,
    /// Expected wire value.
    pub expected: String,
    /// Actual re-projected value.
    pub actual: String,
}

/// Trait implemented by any Tier-1 bot's snapshot hydrator under test.
pub trait StateHydrator {
    /// Hydrates `obs` into the bot's internal state model and re-projects it
    /// back into a [`SeatObservation`] for fidelity comparison.
    ///
    /// # Errors
    /// Returns an error string if hydration failed.
    fn hydrate_and_reproject(&mut self, obs: &SeatObservation) -> Result<SeatObservation, String>;
}

/// Reference lossless hydrator verifying JSON roundtrip + canonical field
/// preservation (used as a baseline and for self-testing Gate 4).
#[derive(Clone, Copy, Debug, Default)]
pub struct CanonicalSnapshotHydrator;

impl StateHydrator for CanonicalSnapshotHydrator {
    fn hydrate_and_reproject(&mut self, obs: &SeatObservation) -> Result<SeatObservation, String> {
        let encoded = serde_json::to_vec(obs).map_err(|e| e.to_string())?;
        serde_json::from_slice(&encoded).map_err(|e| e.to_string())
    }
}

/// Structurally diffs `wire` against `reprojected` across all strategic and
/// derived rules fields required for Tier-1 search fidelity (`R-OBS-1`).
#[must_use]
pub fn check_observation_fidelity(
    wire: &SeatObservation,
    reprojected: &SeatObservation,
) -> Vec<HydrationDiff> {
    let mut diffs = Vec::new();
    cmp_field(&mut diffs, "viewer", &wire.viewer, &reprojected.viewer);
    cmp_field(&mut diffs, "turn", &wire.turn, &reprojected.turn);
    cmp_field(
        &mut diffs,
        "active_seat",
        &wire.active_seat,
        &reprojected.active_seat,
    );
    cmp_field(
        &mut diffs,
        "priority_seat",
        &wire.priority_seat,
        &reprojected.priority_seat,
    );
    cmp_field(&mut diffs, "phase", &wire.phase, &reprojected.phase);
    cmp_field(&mut diffs, "step", &wire.step, &reprojected.step);
    cmp_field(
        &mut diffs,
        "day_night",
        &wire.day_night,
        &reprojected.day_night,
    );
    cmp_field(
        &mut diffs,
        "players.len",
        &wire.players.len(),
        &reprojected.players.len(),
    );

    for (idx, (wp, rp)) in wire
        .players
        .iter()
        .zip(reprojected.players.iter())
        .enumerate()
    {
        diff_player(&mut diffs, idx, wp, rp);
    }

    cmp_field(
        &mut diffs,
        "stack.len",
        &wire.stack.len(),
        &reprojected.stack.len(),
    );
    for (idx, (ws, rs)) in wire.stack.iter().zip(reprojected.stack.iter()).enumerate() {
        diff_stack_item(&mut diffs, idx, ws, rs);
    }

    cmp_field(
        &mut diffs,
        "lki_objects",
        &wire.lki_objects,
        &reprojected.lki_objects,
    );
    cmp_field(
        &mut diffs,
        "global_effects",
        &wire.global_effects,
        &reprojected.global_effects,
    );

    diffs
}

fn diff_player(diffs: &mut Vec<HydrationDiff>, idx: usize, w: &PlayerView, r: &PlayerView) {
    let prefix = format!("players[{idx}]");
    cmp_field(diffs, &format!("{prefix}.seat"), &w.seat, &r.seat);
    cmp_field(diffs, &format!("{prefix}.status"), &w.status, &r.status);
    cmp_field(
        diffs,
        &format!("{prefix}.controlled_by"),
        &w.controlled_by,
        &r.controlled_by,
    );
    cmp_field(diffs, &format!("{prefix}.life"), &w.life, &r.life);
    cmp_field(
        diffs,
        &format!("{prefix}.starting_life"),
        &w.starting_life,
        &r.starting_life,
    );
    cmp_field(
        diffs,
        &format!("{prefix}.counters"),
        &w.counters,
        &r.counters,
    );
    cmp_field(
        diffs,
        &format!("{prefix}.designations"),
        &w.designations,
        &r.designations,
    );
    cmp_field(
        diffs,
        &format!("{prefix}.mana_pool"),
        &w.mana_pool,
        &r.mana_pool,
    );
    cmp_field(
        diffs,
        &format!("{prefix}.hand_count"),
        &w.hand_count,
        &r.hand_count,
    );
    cmp_field(
        diffs,
        &format!("{prefix}.library_count"),
        &w.library_count,
        &r.library_count,
    );
    cmp_field(
        diffs,
        &format!("{prefix}.graveyard.len"),
        &w.graveyard.len(),
        &r.graveyard.len(),
    );
    cmp_field(
        diffs,
        &format!("{prefix}.exile.len"),
        &w.exile.len(),
        &r.exile.len(),
    );
    cmp_field(
        diffs,
        &format!("{prefix}.command.len"),
        &w.command.len(),
        &r.command.len(),
    );
    cmp_field(
        diffs,
        &format!("{prefix}.turn_history"),
        &w.turn_history,
        &r.turn_history,
    );
    cmp_field(
        diffs,
        &format!("{prefix}.battlefield.len"),
        &w.battlefield.len(),
        &r.battlefield.len(),
    );

    for (pidx, (wb, rb)) in w.battlefield.iter().zip(r.battlefield.iter()).enumerate() {
        diff_permanent(diffs, &format!("{prefix}.battlefield[{pidx}]"), wb, rb);
    }
}

fn diff_permanent(
    diffs: &mut Vec<HydrationDiff>,
    prefix: &str,
    w: &PermanentView,
    r: &PermanentView,
) {
    cmp_field(diffs, &format!("{prefix}.card"), &w.card, &r.card);
    cmp_field(
        diffs,
        &format!("{prefix}.controller"),
        &w.controller,
        &r.controller,
    );
    cmp_field(
        diffs,
        &format!("{prefix}.derived.power"),
        &w.derived.power,
        &r.derived.power,
    );
    cmp_field(
        diffs,
        &format!("{prefix}.derived.toughness"),
        &w.derived.toughness,
        &r.derived.toughness,
    );
    cmp_field(
        diffs,
        &format!("{prefix}.derived.types"),
        &w.derived.types,
        &r.derived.types,
    );
    cmp_field(
        diffs,
        &format!("{prefix}.derived.subtypes"),
        &w.derived.subtypes,
        &r.derived.subtypes,
    );
    cmp_field(
        diffs,
        &format!("{prefix}.derived.colors"),
        &w.derived.colors,
        &r.derived.colors,
    );
    cmp_field(
        diffs,
        &format!("{prefix}.derived.keywords"),
        &w.derived.keywords,
        &r.derived.keywords,
    );
    cmp_field(
        diffs,
        &format!("{prefix}.counters"),
        &w.counters,
        &r.counters,
    );
    cmp_field(
        diffs,
        &format!("{prefix}.modifiers_summary"),
        &w.modifiers_summary,
        &r.modifiers_summary,
    );
    cmp_field(diffs, &format!("{prefix}.tapped"), &w.tapped, &r.tapped);
    cmp_field(
        diffs,
        &format!("{prefix}.summoning_sick"),
        &w.summoning_sick,
        &r.summoning_sick,
    );
    cmp_field(
        diffs,
        &format!("{prefix}.face_down"),
        &w.face_down,
        &r.face_down,
    );
    cmp_field(
        diffs,
        &format!("{prefix}.damage_marked"),
        &w.damage_marked,
        &r.damage_marked,
    );
    cmp_field(
        diffs,
        &format!("{prefix}.attached_to"),
        &w.attached_to,
        &r.attached_to,
    );
    cmp_field(
        diffs,
        &format!("{prefix}.attacking"),
        &w.attacking,
        &r.attacking,
    );
    cmp_field(
        diffs,
        &format!("{prefix}.became_blocked"),
        &w.became_blocked,
        &r.became_blocked,
    );
    cmp_field(
        diffs,
        &format!("{prefix}.blocked_by.len"),
        &w.blocked_by.len(),
        &r.blocked_by.len(),
    );
    cmp_field(
        diffs,
        &format!("{prefix}.blocking.len"),
        &w.blocking.len(),
        &r.blocking.len(),
    );
}

fn diff_stack_item(
    diffs: &mut Vec<HydrationDiff>,
    idx: usize,
    w: &StackItemView,
    r: &StackItemView,
) {
    let prefix = format!("stack[{idx}]");
    cmp_field(diffs, &format!("{prefix}.kind"), &w.kind, &r.kind);
    cmp_field(
        diffs,
        &format!("{prefix}.controller"),
        &w.controller,
        &r.controller,
    );
    cmp_field(diffs, &format!("{prefix}.card"), &w.card, &r.card);
    cmp_field(
        diffs,
        &format!("{prefix}.modes_chosen"),
        &w.modes_chosen,
        &r.modes_chosen,
    );
    cmp_field(diffs, &format!("{prefix}.x_value"), &w.x_value, &r.x_value);
    cmp_field(diffs, &format!("{prefix}.targets"), &w.targets, &r.targets);
    cmp_field(
        diffs,
        &format!("{prefix}.divisions"),
        &w.divisions,
        &r.divisions,
    );
}

fn cmp_field<T: PartialEq + std::fmt::Debug>(
    diffs: &mut Vec<HydrationDiff>,
    path: &str,
    expected: &T,
    actual: &T,
) {
    if expected != actual {
        diffs.push(HydrationDiff {
            path: path.to_owned(),
            expected: format!("{expected:?}"),
            actual: format!("{actual:?}"),
        });
    }
}

/// Executes Gate 4 (`hydration_fidelity_r_obs_1`) over a slice of captured
/// [`SeatObservation`] snapshots using `hydrator`.
#[must_use]
pub fn run_hydration_fidelity_gate<H: StateHydrator>(
    observations: &[SeatObservation],
    hydrator: &mut H,
) -> GateResult {
    let mut violations = Vec::new();
    let mut checks_executed = 0usize;

    for (idx, obs) in observations.iter().enumerate() {
        checks_executed += 1;
        match hydrator.hydrate_and_reproject(obs) {
            Ok(reprojected) => {
                let diffs = check_observation_fidelity(obs, &reprojected);
                for diff in diffs {
                    violations.push(format!(
                        "snapshot[{idx}] {}: expected {}, got {}",
                        diff.path, diff.expected, diff.actual
                    ));
                }
            }
            Err(err) => {
                violations.push(format!("snapshot[{idx}] hydration failed: {err}"));
            }
        }
    }

    let status = if violations.is_empty() {
        GateStatus::Passed
    } else {
        GateStatus::Failed
    };
    let summary = if violations.is_empty() {
        format!("Verified {checks_executed} snapshots with 0 R-OBS-1 fidelity diffs")
    } else {
        format!(
            "Hydration fidelity FAILED with {} diff(s) across {checks_executed} snapshots",
            violations.len()
        )
    };

    GateResult {
        gate_name: "hydration_fidelity_r_obs_1".to_owned(),
        status,
        checks_executed,
        summary,
        violations,
    }
}
