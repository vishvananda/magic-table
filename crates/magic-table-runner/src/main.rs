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
    ArchiveWriter, MatchConfig, MatchRunner, MockHost, NamedBotSpec, NamedHostSpec, SubprocessSpec,
    TournamentConfig, run_round_robin_tournament, sample_deck_blue_red, sample_deck_red_aggro,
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
    /// Run an N x M Host x Bot round-robin tournament matrix over stdio NDJSON.
    Tournament {
        /// Named host commands in `name=cmd args...` format.
        #[arg(long = "host", required = true)]
        hosts: Vec<String>,
        /// Named bot commands in `name=cmd args...` format.
        #[arg(long = "bot", required = true)]
        bots: Vec<String>,
        /// Optional pair of decklist files (defaults to built-in sample decks).
        #[arg(long = "deck")]
        decks: Vec<PathBuf>,
        /// Games per ordered `(bot_a, bot_b)` pairing on each host.
        #[arg(long, default_value_t = 2)]
        games_per_pair: usize,
        /// Format identifier.
        #[arg(long, default_value = "freeform")]
        format: String,
        /// Starting life total.
        #[arg(long, default_value_t = 20)]
        starting_life: i32,
        /// Decklist disclosure policy.
        #[arg(long, value_enum, default_value_t = CliDisclosure::Open)]
        disclosure: CliDisclosure,
        /// Mana payment mode.
        #[arg(long, value_enum, default_value_t = CliManaMode::EngineAutopay)]
        mana_mode: CliManaMode,
        /// Base deterministic seed.
        #[arg(long, default_value_t = 100)]
        seed: u64,
        /// Emit machine-readable JSON instead of a Markdown table.
        #[arg(long)]
        json: bool,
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

fn parse_named_cmd(raw: &str) -> Result<(String, SubprocessSpec), String> {
    let (name, cmd) = raw
        .split_once('=')
        .ok_or_else(|| format!("expected 'name=command args...', got '{raw}'"))?;
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("participant name must not be empty".to_owned());
    }
    Ok((trimmed.to_owned(), parse_cmd_spec(cmd)?))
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
                    out.push(parsed.resolve_lenient(&catalog).0);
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
        Command::Tournament {
            hosts,
            bots,
            decks,
            games_per_pair,
            format,
            starting_life,
            disclosure,
            mana_mode,
            seed,
            json,
        } => {
            let host_specs: Vec<NamedHostSpec> = hosts
                .iter()
                .map(|raw| {
                    let (name, spec) = parse_named_cmd(raw)?;
                    Ok::<_, String>(NamedHostSpec { name, spec })
                })
                .collect::<Result<_, _>>()?;
            let bot_specs: Vec<NamedBotSpec> = bots
                .iter()
                .map(|raw| {
                    let (name, spec) = parse_named_cmd(raw)?;
                    Ok::<_, String>(NamedBotSpec { name, spec })
                })
                .collect::<Result<_, _>>()?;

            let catalog = CardCatalog::builtin();
            let deck_pair = if decks.is_empty() {
                [sample_deck_red_aggro(), sample_deck_blue_red()]
            } else if decks.len() == 1 {
                let d0 = parse_decklist(&fs::read_to_string(&decks[0])?)?
                    .resolve_lenient(&catalog)
                    .0;
                [d0.clone(), d0]
            } else {
                let d0 = parse_decklist(&fs::read_to_string(&decks[0])?)?
                    .resolve_lenient(&catalog)
                    .0;
                let d1 = parse_decklist(&fs::read_to_string(&decks[1])?)?
                    .resolve_lenient(&catalog)
                    .0;
                [d0, d1]
            };

            let cfg = TournamentConfig {
                hosts: host_specs,
                bots: bot_specs,
                decks: deck_pair,
                games_per_pair,
                format,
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
                    bank_ms: 60_000,
                    increment_ms: 500,
                    max_decision_ms: 10_000,
                    network_grace_ms: 0,
                    reconnect_grace_ms: 0,
                },
                max_retries_per_decision: 2,
                base_seed: seed,
            };

            let report = run_round_robin_tournament(&cfg)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print!("{}", report.render_markdown_table());
            }
            Ok(())
        }
    }
}
