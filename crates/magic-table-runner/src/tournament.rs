#![forbid(clippy::wildcard_enum_match_arm)]

//! $N \times M$ Host × Guest Bot round-robin tournament runner reporting win
//! rates, ms/decision, retry rates, and technical forfeit rates
//! (`design/protocol.md` §5 Phase 1).

use std::collections::BTreeMap;

use magic_table_proto::{
    CombatDamageMode, DeckDisclosure, DeckSpec, ManaMode, SeatId, TerminalClassification,
    TimeControl,
};
use serde::{Deserialize, Serialize};

use crate::error::RunnerError;
use crate::runner::{MatchConfig, MatchRunner, SubprocessSpec};

/// Named Host subprocess participating in a tournament matrix.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NamedHostSpec {
    /// Human-readable host name (e.g., `"gaussian"`, `"phase"`, `"vizier"`).
    pub name: String,
    /// Command specification.
    pub spec: SubprocessSpec,
}

/// Named Bot subprocess participating in a tournament matrix.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NamedBotSpec {
    /// Human-readable bot name (e.g., `"gaussian-bot"`, `"phase-bot"`).
    pub name: String,
    /// Command specification.
    pub spec: SubprocessSpec,
}

/// Configuration for [`run_round_robin_tournament`].
#[derive(Clone, Debug)]
pub struct TournamentConfig {
    /// Participating Host engines.
    pub hosts: Vec<NamedHostSpec>,
    /// Participating Guest bots.
    pub bots: Vec<NamedBotSpec>,
    /// Pair of decks used for seat 0 and seat 1 (swapped every alternate game).
    pub decks: [DeckSpec; 2],
    /// Games per `(host, bot_a, bot_b)` ordered pairing (`>= 1`).
    pub games_per_pair: usize,
    /// Format identifier.
    pub format: String,
    /// Starting life total.
    pub starting_life: i32,
    /// Decklist disclosure mode.
    pub deck_disclosure: DeckDisclosure,
    /// Mana payment mode.
    pub mana_mode: ManaMode,
    /// Combat damage mode.
    pub combat_damage_mode: CombatDamageMode,
    /// Chess clock configuration.
    pub time_control: TimeControl,
    /// Maximum retries per decision before forfeit.
    pub max_retries_per_decision: u8,
    /// Base match seed incremented deterministically per game.
    pub base_seed: u64,
}

/// Aggregated statistics for one `(host, bot)` cell in the matrix.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct HostBotCellStats {
    /// Host engine name.
    pub host_name: String,
    /// Guest bot name.
    pub bot_name: String,
    /// Total completed games (excluding preflight-skipped unsupported decks).
    pub games_played: usize,
    /// Games won by this bot on this host.
    pub wins: usize,
    /// Games lost by this bot on this host.
    pub losses: usize,
    /// Drawn games.
    pub draws: usize,
    /// Games skipped at `validate_deck` preflight.
    pub skipped_unsupported: usize,
    /// Total decisions answered by this bot on this host.
    pub total_decisions: usize,
    /// Cumulative decision wall time in milliseconds.
    pub total_decision_ms: u64,
    /// Total rejected action retries by this bot on this host.
    pub total_retries: usize,
    /// Technical forfeits caused by this bot on this host.
    pub technical_forfeits: usize,
}

impl HostBotCellStats {
    /// Win rate in `[0.0, 1.0]` (`0.0` when `games_played == 0`).
    #[must_use]
    pub fn win_rate(&self) -> f64 {
        if self.games_played == 0 {
            return 0.0;
        }
        #[expect(
            clippy::cast_precision_loss,
            reason = "tournament game counts are well below 2^52"
        )]
        {
            (self.wins as f64) / (self.games_played as f64)
        }
    }

    /// Average decision latency in milliseconds.
    #[must_use]
    pub fn avg_ms_per_decision(&self) -> f64 {
        if self.total_decisions == 0 {
            return 0.0;
        }
        #[expect(
            clippy::cast_precision_loss,
            reason = "latency totals and counts are well below 2^52"
        )]
        {
            (self.total_decision_ms as f64) / (self.total_decisions as f64)
        }
    }

    /// Retry rate per decision (`total_retries / total_decisions`).
    #[must_use]
    pub fn retry_rate(&self) -> f64 {
        if self.total_decisions == 0 {
            return 0.0;
        }
        #[expect(
            clippy::cast_precision_loss,
            reason = "retry and decision counts are well below 2^52"
        )]
        {
            (self.total_retries as f64) / (self.total_decisions as f64)
        }
    }

    /// Technical forfeit rate per game (`technical_forfeits / games_played`).
    #[must_use]
    pub fn technical_forfeit_rate(&self) -> f64 {
        if self.games_played == 0 {
            return 0.0;
        }
        #[expect(
            clippy::cast_precision_loss,
            reason = "forfeit and game counts are well below 2^52"
        )]
        {
            (self.technical_forfeits as f64) / (self.games_played as f64)
        }
    }
}

/// Complete $N \times M$ Host × Bot tournament report.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TournamentReport {
    /// Host names in matrix row order.
    pub hosts: Vec<String>,
    /// Bot names in matrix column order.
    pub bots: Vec<String>,
    /// Per `(host, bot)` aggregated cell stats.
    pub cells: Vec<HostBotCellStats>,
    /// Total games played across the entire matrix.
    pub total_games: usize,
    /// Total games skipped due to unsupported cards at `validate_deck`.
    pub total_skipped: usize,
}

impl TournamentReport {
    /// Looks up the stats cell for `(host_name, bot_name)`.
    #[must_use]
    pub fn cell(&self, host_name: &str, bot_name: &str) -> Option<&HostBotCellStats> {
        self.cells
            .iter()
            .find(|c| c.host_name == host_name && c.bot_name == bot_name)
    }

    /// Formats the tournament matrix as a concise Markdown table.
    #[must_use]
    pub fn render_markdown_table(&self) -> String {
        use std::fmt::Write;
        let mut out = String::new();
        out.push_str("| Host | Bot | W-L-D | Win% | ms/dec | Retry% | Forfeit% |\n");
        out.push_str("|---|---|---:|---:|---:|---:|---:|\n");
        for cell in &self.cells {
            let _ = writeln!(
                out,
                "| {} | {} | {}-{}-{} | {:.1}% | {:.2} | {:.2}% | {:.2}% |",
                cell.host_name,
                cell.bot_name,
                cell.wins,
                cell.losses,
                cell.draws,
                cell.win_rate() * 100.0,
                cell.avg_ms_per_decision(),
                cell.retry_rate() * 100.0,
                cell.technical_forfeit_rate() * 100.0,
            );
        }
        out
    }
}

/// Runs a full $N \times M$ Host × Guest Bot round-robin tournament over stdio
/// NDJSON subprocesses.
///
/// For each Host, plays every pair `(bot_i, bot_j)` (including mirrors when
/// `bots.len() == 1` or all ordered pairs `i != j`, plus mirror if only 1 bot)
/// for `games_per_pair` games, alternating seat decks across games.
///
/// # Errors
/// Returns [`RunnerError`] if configuration is empty or a host/bot fails to launch.
pub fn run_round_robin_tournament(
    config: &TournamentConfig,
) -> Result<TournamentReport, RunnerError> {
    if config.hosts.is_empty() || config.bots.is_empty() {
        return Err(RunnerError::InvalidConfig(
            "tournament requires at least 1 host and 1 bot".to_owned(),
        ));
    }

    let mut cell_map: BTreeMap<(String, String), HostBotCellStats> = BTreeMap::new();
    for host in &config.hosts {
        for bot in &config.bots {
            cell_map.insert(
                (host.name.clone(), bot.name.clone()),
                HostBotCellStats {
                    host_name: host.name.clone(),
                    bot_name: bot.name.clone(),
                    ..HostBotCellStats::default()
                },
            );
        }
    }

    let mut pairs: Vec<(usize, usize)> = Vec::new();
    if config.bots.len() == 1 {
        pairs.push((0, 0));
    } else {
        for i in 0..config.bots.len() {
            for j in 0..config.bots.len() {
                if i != j {
                    pairs.push((i, j));
                }
            }
        }
    }

    let mut total_games = 0usize;
    let mut total_skipped = 0usize;
    let mut game_seq: u64 = 0;

    for host in &config.hosts {
        for &(idx_a, idx_b) in &pairs {
            for round in 0..config.games_per_pair.max(1) {
                game_seq += 1;
                let bot_a = &config.bots[idx_a];
                let bot_b = &config.bots[idx_b];
                let decks = if round % 2 == 0 {
                    vec![config.decks[0].clone(), config.decks[1].clone()]
                } else {
                    vec![config.decks[1].clone(), config.decks[0].clone()]
                };

                let match_cfg = MatchConfig {
                    game_id: format!(
                        "t-{}-{}-vs-{}-g{game_seq}",
                        host.name, bot_a.name, bot_b.name
                    ),
                    format: config.format.clone(),
                    match_seed: config.base_seed.wrapping_add(game_seq),
                    starting_life: config.starting_life,
                    deck_disclosure: config.deck_disclosure,
                    mana_mode: config.mana_mode,
                    combat_damage_mode: config.combat_damage_mode,
                    time_control: config.time_control,
                    max_retries_per_decision: config.max_retries_per_decision,
                    decks,
                    emit_public_view: false,
                    max_steps: 10_000,
                };

                let outcome = MatchRunner::run_subprocesses::<std::io::Sink>(
                    &match_cfg,
                    &host.spec,
                    &[bot_a.spec.clone(), bot_b.spec.clone()],
                    None,
                )?;

                if !outcome.unsupported_deck_cards.is_empty() {
                    total_skipped += 1;
                    if let Some(cell) = cell_map.get_mut(&(host.name.clone(), bot_a.name.clone())) {
                        cell.skipped_unsupported += 1;
                    }
                    if idx_a != idx_b
                        && let Some(cell) =
                            cell_map.get_mut(&(host.name.clone(), bot_b.name.clone()))
                    {
                        cell.skipped_unsupported += 1;
                    }
                    continue;
                }

                total_games += 1;
                let seat_bots = [(SeatId(0), &bot_a.name), (SeatId(1), &bot_b.name)];
                for (seat, bot_name) in seat_bots {
                    if let Some(cell) = cell_map.get_mut(&(host.name.clone(), bot_name.clone())) {
                        cell.games_played += 1;
                        if outcome.winners.is_empty() {
                            cell.draws += 1;
                        } else if outcome.winners.contains(&seat) {
                            cell.wins += 1;
                        } else {
                            cell.losses += 1;
                        }
                        cell.total_decisions +=
                            outcome.seat_decisions.get(&seat).copied().unwrap_or(0);
                        cell.total_decision_ms +=
                            outcome.seat_decision_ms.get(&seat).copied().unwrap_or(0);
                        cell.total_retries += outcome.seat_retries.get(&seat).copied().unwrap_or(0);
                        if matches!(
                            outcome.classification,
                            TerminalClassification::TechnicalForfeit { offending_seat, .. }
                                if offending_seat == seat
                        ) {
                            cell.technical_forfeits += 1;
                        }
                    }
                }
            }
        }
    }

    let mut cells = Vec::with_capacity(cell_map.len());
    for host in &config.hosts {
        for bot in &config.bots {
            if let Some(cell) = cell_map.remove(&(host.name.clone(), bot.name.clone())) {
                cells.push(cell);
            }
        }
    }

    Ok(TournamentReport {
        hosts: config.hosts.iter().map(|h| h.name.clone()).collect(),
        bots: config.bots.iter().map(|b| b.name.clone()).collect(),
        cells,
        total_games,
        total_skipped,
    })
}
