#![deny(clippy::wildcard_enum_match_arm)]

//! `table-runner` CLI binary for local stdio NDJSON match supervision and
//! built-in mock host / reference bot helpers.

use std::fs::{self, File};
use std::io::BufWriter;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};
use magic_table_botkit::{BotClient, FirstLegalBot};
use magic_table_catalog::{CardCatalog, parse_decklist};
use magic_table_proto::{CombatDamageMode, DeckDisclosure, ManaMode, TimeControl};
use magic_table_runner::{
    ArchiveWriter, MatchConfig, MatchRunner, MockHost, SubprocessSpec, sample_deck_blue_red,
    sample_deck_red_aggro,
};

#[derive(Parser)]
#[command(
    name = "table-runner",
    about = "Local stdio NDJSON match supervisor for magic-table/v1"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run a local match supervising a Host subprocess and 2+ Bot subprocesses.
    Run {
        /// Host command string (split on ASCII whitespace, e.g. "table-runner mock-host").
        #[arg(long)]
        host_cmd: String,
        /// Bot command strings (provide 2 or more).
        #[arg(long = "bot-cmd", required = true)]
        bot_cmds: Vec<String>,
        /// Optional decklist file paths (defaults to built-in sample decks if omitted).
        #[arg(long = "deck")]
        decks: Vec<PathBuf>,
        /// Game identifier.
        #[arg(long, default_value = "local-match-1")]
        game_id: String,
        /// Format identifier.
        #[arg(long, default_value = "freeform")]
        format: String,
        /// Deterministic match seed.
        #[arg(long, default_value_t = 42)]
        seed: u64,
        /// Starting life total.
        #[arg(long, default_value_t = 20)]
        starting_life: i32,
        /// Decklist disclosure policy.
        #[arg(long, value_enum, default_value_t = CliDisclosure::Open)]
        disclosure: CliDisclosure,
        /// Mana payment mode.
        #[arg(long, value_enum, default_value_t = CliManaMode::EngineAutopay)]
        mana_mode: CliManaMode,
        /// Per-seat bank in milliseconds.
        #[arg(long, default_value_t = 30_000)]
        bank_ms: u64,
        /// Per-decision Fischer increment in milliseconds.
        #[arg(long, default_value_t = 250)]
        increment_ms: u64,
        /// Single-decision cap in milliseconds.
        #[arg(long, default_value_t = 5_000)]
        max_decision_ms: u64,
        /// Maximum illegal-action retries per decision.
        #[arg(long, default_value_t = 2)]
        max_retries: u8,
        /// Optional NDJSON archival log output path.
        #[arg(long)]
        archive: Option<PathBuf>,
    },
    /// Run the built-in deterministic `MockHost` on stdin/stdout NDJSON.
    MockHost,
    /// Run the built-in Tier-0 `FirstLegalBot` on stdin/stdout NDJSON.
    MockBot {
        /// Display name announced in `hello`.
        #[arg(long, default_value = "first-legal-bot")]
        name: String,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum CliDisclosure {
    Open,
    Closed,
}

#[derive(Clone, Copy, ValueEnum)]
enum CliManaMode {
    EngineAutopay,
    InteractiveTap,
}

fn parse_cmd_spec(raw: &str) -> Result<SubprocessSpec, String> {
    let mut parts = raw.split_whitespace();
    let program = parts
        .next()
        .ok_or_else(|| "command string must not be empty".to_owned())?
        .to_owned();
    let args = parts.map(ToOwned::to_owned).collect();
    Ok(SubprocessSpec { program, args })
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("table-runner error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<(), Box<dyn std::error::Error>> {
    match cli.command {
        Command::MockHost => {
            let mut host = MockHost::new();
            host.serve_stdio()?;
            Ok(())
        }
        Command::MockBot { name } => {
            let mut client = BotClient::new(FirstLegalBot::new(name));
            let _ = client.run_stdio()?;
            Ok(())
        }
        Command::Run {
            host_cmd,
            bot_cmds,
            decks,
            game_id,
            format,
            seed,
            starting_life,
            disclosure,
            mana_mode,
            bank_ms,
            increment_ms,
            max_decision_ms,
            max_retries,
            archive,
        } => {
            let host_spec = parse_cmd_spec(&host_cmd)?;
            let bot_specs: Vec<SubprocessSpec> = bot_cmds
                .iter()
                .map(|raw| parse_cmd_spec(raw))
                .collect::<Result<_, _>>()?;

            let catalog = CardCatalog::builtin();
            let resolved_decks = if decks.is_empty() {
                (0..bot_specs.len())
                    .map(|idx| {
                        if idx % 2 == 0 {
                            sample_deck_red_aggro()
                        } else {
                            sample_deck_blue_red()
                        }
                    })
                    .collect()
            } else {
                let mut out = Vec::with_capacity(decks.len());
                for path in &decks {
                    let text = fs::read_to_string(path)?;
                    let parsed = parse_decklist(&text)?;
                    out.push(parsed.resolve(&catalog)?);
                }
                out
            };

            let config = MatchConfig {
                game_id,
                format,
                match_seed: seed,
                starting_life,
                deck_disclosure: match disclosure {
                    CliDisclosure::Open => DeckDisclosure::Open,
                    CliDisclosure::Closed => DeckDisclosure::Closed,
                },
                mana_mode: match mana_mode {
                    CliManaMode::EngineAutopay => ManaMode::EngineAutopay,
                    CliManaMode::InteractiveTap => ManaMode::InteractiveTap,
                },
                combat_damage_mode: CombatDamageMode::Manual,
                time_control: TimeControl {
                    bank_ms,
                    increment_ms,
                    max_decision_ms,
                    network_grace_ms: 0,
                    reconnect_grace_ms: 0,
                },
                max_retries_per_decision: max_retries,
                decks: resolved_decks,
                emit_public_view: true,
                max_steps: 10_000,
            };

            let outcome = if let Some(archive_path) = archive {
                let file = File::create(archive_path)?;
                let mut writer = ArchiveWriter::new(BufWriter::new(file));
                MatchRunner::run_subprocesses(&config, &host_spec, &bot_specs, Some(&mut writer))?
            } else {
                MatchRunner::run_subprocesses::<std::io::Sink>(
                    &config, &host_spec, &bot_specs, None,
                )?
            };

            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "game_id": outcome.game_id,
                    "winners": outcome.winners,
                    "classification": outcome.classification,
                    "total_steps": outcome.total_steps,
                    "total_retries": outcome.total_retries,
                    "final_clocks_ms": outcome.final_clocks_ms,
                }))?
            );
            Ok(())
        }
    }
}
