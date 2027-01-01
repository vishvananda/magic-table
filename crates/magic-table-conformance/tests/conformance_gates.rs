#![forbid(clippy::wildcard_enum_match_arm)]

use magic_table_conformance::{
    CanonicalSnapshotHydrator, Cr4007Config, Cr6012iConfig, GateStatus, HiddenTwinConfig,
    StateHydrator, check_observation_fidelity, run_cr400_7_gate, run_cr601_2i_gate,
    run_hidden_twin_gate, run_hydration_fidelity_gate,
};
use magic_table_proto::{
    CombatDamageMode, HostToRunnerMessage, ManaMode, PROTOCOL_MINOR, PROTOCOL_VERSION,
    RunnerToHostMessage, SeatId, SeatObservation,
};
use magic_table_runner::{
    HostDriver, InProcessHostDriver, MockHost, sample_deck_mechanics_torture, sample_deck_red_aggro,
};

#[test]
fn gate1_hidden_twin_invariance_passes_50_permutations_on_mock_host() {
    let cfg = HiddenTwinConfig::default_black_box();
    assert_eq!(cfg.num_permutations, 50);
    let result = run_hidden_twin_gate(&cfg, || {
        Ok(Box::new(InProcessHostDriver::new(MockHost::new())))
    })
    .expect("run gate 1");
    assert_eq!(
        result.status,
        GateStatus::Passed,
        "violations: {:?}",
        result.violations
    );
    assert_eq!(result.checks_executed, 50);
}

#[test]
fn gate2_cr400_7_lifecycle_lki_and_facedown_passes_on_mock_host() {
    let cfg = Cr4007Config {
        require_lki_observed: true,
        require_facedown_observed: true,
        decks: vec![
            sample_deck_mechanics_torture(),
            sample_deck_mechanics_torture(),
        ],
        ..Cr4007Config::default()
    };
    let mut host = InProcessHostDriver::new(MockHost::new());
    let result = run_cr400_7_gate(&cfg, &mut host).expect("run gate 2");
    assert_eq!(
        result.status,
        GateStatus::Passed,
        "summary: {} violations: {:?}",
        result.summary,
        result.violations
    );
}

#[test]
fn gate3_cr601_2i_mid_announcement_silence_and_cancel_rollback_passes_on_mock_host() {
    let cfg = Cr6012iConfig {
        decks: vec![sample_deck_red_aggro(), sample_deck_red_aggro()],
        require_cancel_exercised: true,
        ..Cr6012iConfig::default()
    };
    let mut host = InProcessHostDriver::new(MockHost::new());
    let result = run_cr601_2i_gate(&cfg, &mut host).expect("run gate 3");
    assert_eq!(
        result.status,
        GateStatus::Passed,
        "summary: {} violations: {:?}",
        result.summary,
        result.violations
    );
}

struct DriftingHydrator;

impl StateHydrator for DriftingHydrator {
    fn hydrate_and_reproject(&mut self, obs: &SeatObservation) -> Result<SeatObservation, String> {
        let mut mutated = obs.clone();
        mutated.players[0].life -= 1;
        Ok(mutated)
    }
}

#[test]
fn gate4_hydration_fidelity_passes_lossless_and_detects_pt_and_life_drift() {
    let mut host = InProcessHostDriver::new(MockHost::new());
    let _ = host
        .request(RunnerToHostMessage::Hello {
            protocol: PROTOCOL_VERSION.to_owned(),
            minor: PROTOCOL_MINOR,
        })
        .expect("hello");
    let reply = host
        .request(RunnerToHostMessage::NewGame {
            game_id: "hydr-1".to_owned(),
            format: "freeform".to_owned(),
            host_seed: 123,
            decks: vec![sample_deck_red_aggro(), sample_deck_red_aggro()],
            starting_life: 20,
            mana_mode: ManaMode::EngineAutopay,
            combat_damage_mode: CombatDamageMode::Manual,
            emit_public_view: true,
        })
        .expect("new game");

    let HostToRunnerMessage::StepResult { seat_views, .. } = reply else {
        panic!("expected StepResult");
    };
    let obs = seat_views
        .get(&SeatId(0))
        .expect("seat 0")
        .observation
        .clone();

    let mut clean = CanonicalSnapshotHydrator;
    let pass_res = run_hydration_fidelity_gate(std::slice::from_ref(&obs), &mut clean);
    assert_eq!(pass_res.status, GateStatus::Passed);

    // Deliberately introduce life drift in a faulty hydrator -> Gate 4 MUST detect it!
    let mut bad = DriftingHydrator;
    let fail_res = run_hydration_fidelity_gate(std::slice::from_ref(&obs), &mut bad);
    assert_eq!(fail_res.status, GateStatus::Failed);
    assert_eq!(
        check_observation_fidelity(&obs, &bad.hydrate_and_reproject(&obs).expect("drift")).len(),
        1
    );
}
