#![deny(clippy::wildcard_enum_match_arm)]

//! `table-conformance` CLI executing the Phase 2 conformance gates against any
//! `magic-table/v1` Host engine subprocess (or built-in `MockHost`).

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use magic_table_botkit::client::first_legal_answer;
use magic_table_catalog::{CardCatalog, parse_decklist};
use magic_table_conformance::{
    CanonicalSnapshotHydrator, ConformanceReport, Cr4007Config, Cr6012iConfig, HiddenTwinConfig,
    run_cr400_7_gate, run_cr601_2i_gate, run_hidden_twin_gate, run_hydration_fidelity_gate,
};
use magic_table_proto::{
    CardRef, CombatDamageMode, DeckCardEntry, DeckSpec, HostToRunnerMessage, ManaMode,
    PROTOCOL_MINOR, PROTOCOL_VERSION, RunnerToHostMessage, SeatObservation,
};
use magic_table_runner::{
    HostDriver, InProcessHostDriver, MockHost, RunnerError, SubprocessHostDriver, SubprocessSpec,
    sample_deck_mechanics_torture,
};

#[derive(Parser)]
#[command(
    name = "table-conformance",
    about = "Automated conformance & anti-leak gate runner for magic-table/v1 hosts"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run all 4 conformance gates against an external Host command (or built-in `MockHost`).
    Check {
        /// Host command string (split on ASCII whitespace). Uses built-in `MockHost` if omitted.
        #[arg(long)]
        host_cmd: Option<String>,
        /// Number of hidden-twin permutations to run (normative default: 50).
        #[arg(long, default_value_t = 50)]
        permutations: usize,
        /// Format identifier.
        #[arg(long, default_value = "freeform")]
        format: String,
        /// Require Gate 3 (`Cancel` rollback) to observe at least one `can_cancel=true` prompt.
        #[arg(long, default_value_t = false)]
        require_cancel: bool,
        /// Require Gate 2 to observe departed-source `lki_objects`.
        #[arg(long, default_value_t = false)]
        require_lki: bool,
        /// Require Gate 2 to observe `face_down=true` redaction.
        #[arg(long, default_value_t = false)]
        require_facedown: bool,
        /// Optional decklist file used for Gates 2-4 against external hosts.
        #[arg(long)]
        deck: Option<PathBuf>,
        /// Emit full JSON report.
        #[arg(long)]
        json: bool,
    },
}

fn parse_cmd_spec(raw: &str) -> Result<SubprocessSpec, String> {
    let mut parts = raw.split_whitespace();
    let program = parts
        .next()
        .ok_or_else(|| "host_cmd must not be empty".to_owned())?
        .to_owned();
    let args = parts.map(ToOwned::to_owned).collect();
    Ok(SubprocessSpec { program, args })
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(passed) => {
            if passed {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Err(err) => {
            eprintln!("table-conformance error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<bool, Box<dyn std::error::Error>> {
    match cli.command {
        Command::Check {
            host_cmd,
            permutations,
            format,
            require_cancel,
            require_lki,
            require_facedown,
            deck,
            json,
        } => {
            let spec = host_cmd.as_deref().map(parse_cmd_spec).transpose()?;
            let external_deck = match deck {
                Some(path) => {
                    let catalog = CardCatalog::builtin();
                    let text = fs::read_to_string(&path)?;
                    Some(parse_decklist(&text)?.resolve_lenient(&catalog).0)
                }
                None => spec.as_ref().map(|_| default_real_constructed_deck()),
            };
            let make_host = || -> Result<Box<dyn HostDriver>, RunnerError> {
                match &spec {
                    Some(s) => Ok(Box::new(SubprocessHostDriver::spawn(&s.program, &s.args)?)),
                    None => Ok(Box::new(InProcessHostDriver::new(MockHost::new()))),
                }
            };

            let mut probe = make_host()?;
            let engine_name = match probe.request(RunnerToHostMessage::Hello {
                protocol: PROTOCOL_VERSION.to_owned(),
                minor: PROTOCOL_MINOR,
            })? {
                HostToRunnerMessage::HelloHostAck { capabilities, .. } => capabilities.engine_name,
                other @ (HostToRunnerMessage::ValidateDeckResult { .. }
                | HostToRunnerMessage::StepResult { .. }
                | HostToRunnerMessage::StepRejected { .. }
                | HostToRunnerMessage::GameClosed { .. }) => {
                    return Err(format!("unexpected hello reply: {other:?}").into());
                }
            };

            let mut twin_cfg = HiddenTwinConfig::default_black_box();
            twin_cfg.num_permutations = permutations;
            twin_cfg.format.clone_from(&format);
            let gate1 = run_hidden_twin_gate(&twin_cfg, make_host)?;

            let mut cr4007_host = make_host()?;
            let mut cr4007_cfg = Cr4007Config::default();
            cr4007_cfg.format.clone_from(&format);
            cr4007_cfg.require_lki_observed = require_lki;
            cr4007_cfg.require_facedown_observed = require_facedown;
            if let Some(ext) = &external_deck {
                cr4007_cfg.decks = vec![ext.clone(), ext.clone()];
            }
            let gate2 = run_cr400_7_gate(&cr4007_cfg, cr4007_host.as_mut())?;

            let mut cr601_host = make_host()?;
            let mut cr601_cfg = Cr6012iConfig::default();
            cr601_cfg.format.clone_from(&format);
            cr601_cfg.require_cancel_exercised = require_cancel;
            if let Some(ext) = &external_deck {
                cr601_cfg.decks = vec![ext.clone(), ext.clone()];
            }
            let gate3 = run_cr601_2i_gate(&cr601_cfg, cr601_host.as_mut())?;

            // Collect live observations from the host for Gate 4 (`R-OBS-1`) fidelity verification.
            let mut snap_host = make_host()?;
            let snapshots = capture_live_observations(
                snap_host.as_mut(),
                &format,
                if let Some(ext) = &external_deck {
                    vec![ext.clone(), ext.clone()]
                } else {
                    vec![
                        sample_deck_mechanics_torture(),
                        sample_deck_mechanics_torture(),
                    ]
                },
                20,
            )?;
            let mut hydrator = CanonicalSnapshotHydrator;
            let gate4 = run_hydration_fidelity_gate(&snapshots, &mut hydrator);

            let report = ConformanceReport {
                engine_name,
                gates: vec![gate1, gate2, gate3, gate4],
            };
            let all_passed = report.all_passed();
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!(
                    "=== magic-table conformance report ({}) ===",
                    report.engine_name
                );
                for gate in &report.gates {
                    println!(
                        "[{:?}] {} ({} checks): {}",
                        gate.status, gate.gate_name, gate.checks_executed, gate.summary
                    );
                    for violation in &gate.violations {
                        println!("  - VIOLATION: {violation}");
                    }
                }
            }
            Ok(all_passed)
        }
    }
}

fn capture_live_observations(
    host: &mut dyn HostDriver,
    format: &str,
    decks: Vec<magic_table_proto::DeckSpec>,
    max_steps: usize,
) -> Result<Vec<SeatObservation>, RunnerError> {
    let _ = host.request(RunnerToHostMessage::Hello {
        protocol: PROTOCOL_VERSION.to_owned(),
        minor: PROTOCOL_MINOR,
    })?;
    let game_id = "conf-hydration-capture".to_owned();
    let mut reply = host.request(RunnerToHostMessage::NewGame {
        game_id: game_id.clone(),
        format: format.to_owned(),
        host_seed: 0x0000_0000_0000_0401,
        decks,
        starting_life: 20,
        mana_mode: ManaMode::EngineAutopay,
        combat_damage_mode: CombatDamageMode::Manual,
        emit_public_view: true,
    })?;

    let mut out = Vec::new();
    for _ in 0..max_steps {
        let HostToRunnerMessage::StepResult {
            seat_views,
            public_view,
            prompts,
            finished,
            ..
        } = reply
        else {
            break;
        };
        for bundle in seat_views.values() {
            out.push(bundle.observation.clone());
        }
        if let Some(pub_bundle) = public_view {
            out.push(pub_bundle.observation);
        }
        if finished {
            break;
        }
        let Some(prompt) = prompts.first() else {
            break;
        };
        let answer = first_legal_answer(prompt, &BTreeSet::new());
        reply = host.request(RunnerToHostMessage::Step {
            game_id: game_id.clone(),
            actor_seat: prompt.controller_seat,
            answer,
        })?;
    }
    let _ = host.request(RunnerToHostMessage::CloseGame { game_id });
    Ok(out)
}

fn default_real_constructed_deck() -> DeckSpec {
    let catalog = CardCatalog::builtin();
    let resolve = |name: &str| {
        catalog
            .resolve_card_ref(name)
            .unwrap_or_else(|| CardRef::normal(name, None))
    };
    DeckSpec {
        main: vec![
            DeckCardEntry {
                card: resolve("Mountain"),
                count: 24,
            },
            DeckCardEntry {
                card: resolve("Forest"),
                count: 16,
            },
            DeckCardEntry {
                card: resolve("Lightning Bolt"),
                count: 4,
            },
            DeckCardEntry {
                card: resolve("Grizzly Bears"),
                count: 4,
            },
            DeckCardEntry {
                card: resolve("Giant Growth"),
                count: 4,
            },
            DeckCardEntry {
                card: resolve("Llanowar Elves"),
                count: 4,
            },
            DeckCardEntry {
                card: resolve("Boggart Brute"),
                count: 4,
            },
        ],
        sideboard: Vec::new(),
        commanders: Vec::new(),
        companion: None,
    }
}
