#![forbid(clippy::wildcard_enum_match_arm)]

//! Local match supervisor (`MatchRunner`) orchestrating a Host engine and 2+
//! Seated Bots over stdio NDJSON pipes or in-process drivers.

use std::collections::BTreeMap;
use std::io::Write;
use std::time::Instant;

use magic_table_proto::messages::{CardValidationEntry, ViewerProjectionBundle};
use magic_table_proto::{
    BotCapabilities, ClientToServerMessage, CombatDamageMode, DecisionAnswer, DecisionPrompt,
    DeckDisclosure, DeckSpec, DisclosedDeck, HostCapabilities, HostToRunnerMessage, ManaMode,
    PROTOCOL_MINOR, PROTOCOL_VERSION, RunnerToHostMessage, SeatId, ServerToClientMessage,
    TerminalClassification, TerminalReason, TimeControl,
};

use crate::archive::{ArchiveRecord, ArchiveWriter};
use crate::bot::{BotDriver, SubprocessBotDriver};
use crate::clock::ChessClock;
use crate::error::RunnerError;
use crate::host::{HostDriver, SubprocessHostDriver};
use crate::seed::{derive_bot_seed, derive_host_seed};

/// Command specification used to spawn a Host or Bot subprocess.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubprocessSpec {
    /// Executable path or command name.
    pub program: String,
    /// Command-line arguments.
    pub args: Vec<String>,
}

/// Complete match configuration for [`MatchRunner`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MatchConfig {
    /// Unique game identifier.
    pub game_id: String,
    /// Format identifier (e.g., `"freeform"`, `"standard"`, `"modern"`).
    pub format: String,
    /// Match-level seed used to derive distinct Host and per-seat Bot seeds.
    pub match_seed: u64,
    /// Starting life total for every seat (`20` Constructed, `40` Commander).
    pub starting_life: i32,
    /// Deck disclosure policy (`Open` or `Closed`).
    pub deck_disclosure: DeckDisclosure,
    /// Active mana payment mode.
    pub mana_mode: ManaMode,
    /// Active combat damage assignment mode.
    pub combat_damage_mode: CombatDamageMode,
    /// Chess clock configuration.
    pub time_control: TimeControl,
    /// Maximum illegal-action retries allowed per decision before forfeit (default `2`).
    pub max_retries_per_decision: u8,
    /// Per-seat deck specifications (`0..N`).
    pub decks: Vec<DeckSpec>,
    /// Whether to request and archive the public spectator projection stream.
    pub emit_public_view: bool,
    /// Safety step bound preventing infinite games in tests.
    pub max_steps: usize,
}

impl MatchConfig {
    /// Builds a sensible default 2+ seat local test configuration.
    #[must_use]
    pub fn local_default(game_id: impl Into<String>, decks: Vec<DeckSpec>) -> Self {
        Self {
            game_id: game_id.into(),
            format: "freeform".to_owned(),
            match_seed: 0x0000_0000_0000_0042,
            starting_life: 20,
            deck_disclosure: DeckDisclosure::Open,
            mana_mode: ManaMode::EngineAutopay,
            combat_damage_mode: CombatDamageMode::Manual,
            time_control: TimeControl {
                bank_ms: 30_000,
                increment_ms: 250,
                max_decision_ms: 5_000,
                network_grace_ms: 0,
                reconnect_grace_ms: 0,
            },
            max_retries_per_decision: 2,
            decks,
            emit_public_view: true,
            max_steps: 10_000,
        }
    }
}

/// Final structured match result returned by [`MatchRunner`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MatchOutcome {
    /// Game identifier.
    pub game_id: String,
    /// Negotiated host capabilities.
    pub host_capabilities: HostCapabilities,
    /// Per-seat bot capabilities.
    pub bot_capabilities: BTreeMap<SeatId, BotCapabilities>,
    /// Winning seats (empty if draw or preflight skip).
    pub winners: Vec<SeatId>,
    /// Gameplay vs technical forfeit classification.
    pub classification: TerminalClassification,
    /// Total Host steps executed.
    pub total_steps: usize,
    /// Total illegal-action retries observed across all seats.
    pub total_retries: usize,
    /// Per-seat decision counts (excluding retries).
    pub seat_decisions: BTreeMap<SeatId, usize>,
    /// Per-seat cumulative decision wall time in milliseconds.
    pub seat_decision_ms: BTreeMap<SeatId, u64>,
    /// Per-seat rejected action retry counts.
    pub seat_retries: BTreeMap<SeatId, usize>,
    /// Final remaining chess clock banks in milliseconds.
    pub final_clocks_ms: BTreeMap<SeatId, u64>,
    /// Non-empty when `validate_deck` preflight rejected a deck prior to turn 1.
    pub unsupported_deck_cards: Vec<(SeatId, Vec<CardValidationEntry>)>,
}

struct OutstandingPrompt {
    prompt: DecisionPrompt,
    dispatched_at: Instant,
    retries_used: u8,
}

/// Local match supervisor implementing `magic-table/v1` handshake, deck
/// preflight, simultaneous prompts, chess clocks, non-mutating retries, and
/// archival hash-chain recording.
pub struct MatchRunner;

impl MatchRunner {
    /// Spawns a Host subprocess and `bot_specs.len()` Bot subprocesses over
    /// stdio NDJSON pipes and executes a complete match.
    ///
    /// # Errors
    /// Returns [`RunnerError`] on process spawn, capability mismatch, or
    /// protocol errors.
    pub fn run_subprocesses<W: Write>(
        config: &MatchConfig,
        host_spec: &SubprocessSpec,
        bot_specs: &[SubprocessSpec],
        archive: Option<&mut ArchiveWriter<W>>,
    ) -> Result<MatchOutcome, RunnerError> {
        let mut host = SubprocessHostDriver::spawn(&host_spec.program, &host_spec.args)?;
        let mut bots: Vec<Box<dyn BotDriver>> = Vec::with_capacity(bot_specs.len());
        for (idx, spec) in bot_specs.iter().enumerate() {
            let role = format!("bot[{idx}]");
            bots.push(Box::new(SubprocessBotDriver::spawn(
                &role,
                &spec.program,
                &spec.args,
            )?));
        }
        Self::run_with_drivers(config, &mut host, &mut bots, archive)
    }

    /// Executes a complete match against abstract [`HostDriver`] and
    /// [`BotDriver`] implementations (subprocess or in-process).
    ///
    /// # Errors
    /// Returns [`RunnerError`] on configuration, capability, transport, or
    /// host protocol errors.
    pub fn run_with_drivers<H: HostDriver + ?Sized, W: Write>(
        config: &MatchConfig,
        host: &mut H,
        bots: &mut [Box<dyn BotDriver>],
        mut archive: Option<&mut ArchiveWriter<W>>,
    ) -> Result<MatchOutcome, RunnerError> {
        if bots.len() < 2 {
            return Err(RunnerError::InvalidConfig(
                "at least 2 bots are required".to_owned(),
            ));
        }
        if config.decks.len() != bots.len() {
            return Err(RunnerError::InvalidConfig(format!(
                "deck count ({}) must match bot count ({})",
                config.decks.len(),
                bots.len()
            )));
        }
        let num_seats = u8::try_from(bots.len())
            .map_err(|_| RunnerError::InvalidConfig("too many seats".to_owned()))?;

        // Step 1: Hello capability discovery (Host then Bots).
        let host_caps = handshake_host(host)?;
        validate_host_capabilities(&host_caps, config, num_seats)?;

        let mut bot_caps = BTreeMap::new();
        for (idx, bot) in bots.iter_mut().enumerate() {
            let seat = SeatId(u8::try_from(idx).unwrap_or(0));
            let caps = handshake_bot(bot.as_mut(), &host_caps)?;
            validate_bot_capabilities(seat, &caps, config, num_seats)?;
            bot_caps.insert(seat, caps);
        }

        // Step 2: `validate_deck` preflight gate.
        let mut unsupported_deck_cards = Vec::new();
        for (idx, deck) in config.decks.iter().enumerate() {
            let seat = SeatId(u8::try_from(idx).unwrap_or(0));
            let reply = host.request(RunnerToHostMessage::ValidateDeck {
                request_id: format!("val-{}-s{}", config.game_id, seat.0),
                format: config.format.clone(),
                deck: deck.clone(),
            })?;
            match reply {
                HostToRunnerMessage::ValidateDeckResult {
                    valid,
                    card_statuses,
                    ..
                } => {
                    if !valid {
                        unsupported_deck_cards.push((seat, card_statuses));
                    }
                }
                other @ (HostToRunnerMessage::HelloHostAck { .. }
                | HostToRunnerMessage::StepResult { .. }
                | HostToRunnerMessage::StepRejected { .. }
                | HostToRunnerMessage::GameClosed { .. }) => {
                    return Err(RunnerError::UnexpectedMessage(format!(
                        "expected validate_deck_result, got {other:?}"
                    )));
                }
            }
        }

        let mut clock = ChessClock::new(config.time_control, num_seats);
        if !unsupported_deck_cards.is_empty() {
            return Ok(MatchOutcome {
                game_id: config.game_id.clone(),
                host_capabilities: host_caps,
                bot_capabilities: bot_caps,
                winners: Vec::new(),
                classification: TerminalClassification::Gameplay {
                    reason: TerminalReason::Draw,
                },
                total_steps: 0,
                total_retries: 0,
                seat_decisions: BTreeMap::new(),
                seat_decision_ms: BTreeMap::new(),
                seat_retries: BTreeMap::new(),
                final_clocks_ms: clock.all_remaining_ms().clone(),
                unsupported_deck_cards,
            });
        }

        if let Some(writer) = archive.as_deref_mut() {
            writer.write_record(&ArchiveRecord::MatchHeader {
                game_id: config.game_id.clone(),
                format: config.format.clone(),
                num_seats,
                match_seed: config.match_seed,
                deck_disclosure: config.deck_disclosure,
                mana_mode: config.mana_mode,
                combat_damage_mode: config.combat_damage_mode,
                time_control: config.time_control,
                host_capabilities: Box::new(host_caps.clone()),
                bot_capabilities: bot_caps.clone(),
            })?;
        }

        // Step 3: `new_game` on Host + `game_start` to every Bot.
        let host_seed = derive_host_seed(config.match_seed);
        let initial_reply = host.request(RunnerToHostMessage::NewGame {
            game_id: config.game_id.clone(),
            format: config.format.clone(),
            host_seed,
            decks: config.decks.clone(),
            starting_life: config.starting_life,
            mana_mode: config.mana_mode,
            combat_damage_mode: config.combat_damage_mode,
            emit_public_view: config.emit_public_view,
        })?;

        for (idx, bot) in bots.iter_mut().enumerate() {
            let seat = SeatId(u8::try_from(idx).unwrap_or(0));
            let other_decks = build_disclosed_decks(seat, &config.decks, config.deck_disclosure);
            bot.send(&ServerToClientMessage::GameStart {
                game_id: config.game_id.clone(),
                format: config.format.clone(),
                seat: Some(seat),
                num_seats,
                bot_seed: derive_bot_seed(config.match_seed, seat),
                time_control: config.time_control,
                deck_disclosure: config.deck_disclosure,
                own_deck: Some(config.decks[idx].clone()),
                other_decks,
            })?;
        }

        let mut current_step = expect_step_result(initial_reply)?;
        let mut is_initial = true;
        let mut total_steps = 0usize;
        let mut total_retries = 0usize;
        let mut telemetry = SeatTelemetry::default();
        let mut outstanding: BTreeMap<SeatId, OutstandingPrompt> = BTreeMap::new();
        let mut forfeit_classification: Option<TerminalClassification> = None;

        loop {
            if let Some(writer) = archive.as_deref_mut() {
                archive_step_batches(
                    writer,
                    &config.game_id,
                    total_steps,
                    &current_step,
                    is_initial,
                )?;
            }

            if current_step.finished {
                let classification =
                    forfeit_classification.unwrap_or_else(|| TerminalClassification::Gameplay {
                        reason: current_step
                            .terminal_reason
                            .unwrap_or(TerminalReason::RulesOutcome),
                    });

                for (idx, bot) in bots.iter_mut().enumerate() {
                    let seat = SeatId(u8::try_from(idx).unwrap_or(0));
                    if let Some(bundle) = current_step.seat_views.get(&seat) {
                        let _ = bot.send(&ServerToClientMessage::GameOver {
                            game_id: config.game_id.clone(),
                            cursor: bundle.cursor.clone(),
                            events: bundle.events.clone(),
                            winners: current_step.winners.clone(),
                            classification: classification.clone(),
                        });
                    }
                }
                let _ = host.request(RunnerToHostMessage::CloseGame {
                    game_id: config.game_id.clone(),
                });

                if let Some(writer) = archive.as_deref_mut() {
                    writer.write_record(&ArchiveRecord::MatchSummary {
                        game_id: config.game_id.clone(),
                        winners: current_step.winners.clone(),
                        classification: classification.clone(),
                        total_steps,
                        total_retries,
                        final_clocks_ms: clock.all_remaining_ms().clone(),
                    })?;
                }

                return Ok(MatchOutcome {
                    game_id: config.game_id.clone(),
                    host_capabilities: host_caps,
                    bot_capabilities: bot_caps,
                    winners: current_step.winners,
                    classification,
                    total_steps,
                    total_retries,
                    seat_decisions: telemetry.decisions,
                    seat_decision_ms: telemetry.decision_ms,
                    seat_retries: telemetry.retries,
                    final_clocks_ms: clock.all_remaining_ms().clone(),
                    unsupported_deck_cards,
                });
            }

            if total_steps >= config.max_steps {
                let _ = host.request(RunnerToHostMessage::CloseGame {
                    game_id: config.game_id.clone(),
                });
                return Err(RunnerError::StepLimitExceeded {
                    max_steps: config.max_steps,
                });
            }

            // Deliver updates & newly opened prompts to all non-silent seats.
            for (idx, bot) in bots.iter_mut().enumerate() {
                let seat = SeatId(u8::try_from(idx).unwrap_or(0));
                if current_step.silent_seats.contains(&seat) {
                    continue;
                }
                let bundle = current_step
                    .seat_views
                    .get(&seat)
                    .ok_or(RunnerError::MissingSeatProjection { seat })?;

                let active_prompt = current_step
                    .prompts
                    .iter()
                    .find(|prompt| prompt.controller_seat == seat);

                if let Some(prompt) = active_prompt {
                    let already_sent = outstanding
                        .get(&seat)
                        .is_some_and(|entry| entry.prompt.interaction_id == prompt.interaction_id);
                    if already_sent {
                        if is_initial || !bundle.events.is_empty() {
                            bot.send(&ServerToClientMessage::ObserveUpdate {
                                game_id: config.game_id.clone(),
                                cursor: bundle.cursor.clone(),
                                events: bundle.events.clone(),
                                observation: is_initial
                                    .then(|| Box::new(bundle.observation.clone())),
                            })?;
                        }
                    } else {
                        bot.send(&ServerToClientMessage::Choose {
                            game_id: config.game_id.clone(),
                            clock: clock.snapshot(seat),
                            cursor: bundle.cursor.clone(),
                            events: bundle.events.clone(),
                            observation: Some(Box::new(bundle.observation.clone())),
                            prompt: Box::new(prompt.clone()),
                        })?;
                        outstanding.insert(
                            seat,
                            OutstandingPrompt {
                                prompt: prompt.clone(),
                                dispatched_at: Instant::now(),
                                retries_used: 0,
                            },
                        );
                    }
                } else if is_initial || !bundle.events.is_empty() {
                    bot.send(&ServerToClientMessage::ObserveUpdate {
                        game_id: config.game_id.clone(),
                        cursor: bundle.cursor.clone(),
                        events: bundle.events.clone(),
                        observation: is_initial.then(|| Box::new(bundle.observation.clone())),
                    })?;
                }
            }
            is_initial = false;

            let Some(&next_seat) = outstanding.keys().next() else {
                return Err(RunnerError::UnexpectedMessage(
                    "host returned finished=false with zero open prompts".to_owned(),
                ));
            };

            // Collect decision (with bounded non-mutating retry loop).
            let step_outcome = collect_seat_step(
                config,
                host,
                bots[usize::from(next_seat.0)].as_mut(),
                next_seat,
                &mut outstanding,
                &mut clock,
                total_steps,
                &mut total_retries,
                &mut telemetry,
                archive.as_deref_mut(),
            )?;

            total_steps += 1;
            if let Some(forfeit) = step_outcome.forfeit {
                forfeit_classification = Some(forfeit);
            }
            current_step = step_outcome.next_step;
        }
    }
}

struct StepResultFields {
    seat_views: BTreeMap<SeatId, ViewerProjectionBundle>,
    public_view: Option<Box<ViewerProjectionBundle>>,
    prompts: Vec<DecisionPrompt>,
    silent_seats: Vec<SeatId>,
    finished: bool,
    winners: Vec<SeatId>,
    terminal_reason: Option<TerminalReason>,
}

#[derive(Default)]
struct SeatTelemetry {
    decisions: BTreeMap<SeatId, usize>,
    decision_ms: BTreeMap<SeatId, u64>,
    retries: BTreeMap<SeatId, usize>,
}

struct CollectedStep {
    next_step: StepResultFields,
    forfeit: Option<TerminalClassification>,
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal helper threads runner state cleanly without wrapping every mutable borrow"
)]
fn collect_seat_step<H: HostDriver + ?Sized, W: Write>(
    config: &MatchConfig,
    host: &mut H,
    bot: &mut dyn BotDriver,
    seat: SeatId,
    outstanding: &mut BTreeMap<SeatId, OutstandingPrompt>,
    clock: &mut ChessClock,
    step_index: usize,
    total_retries: &mut usize,
    telemetry: &mut SeatTelemetry,
    mut archive: Option<&mut ArchiveWriter<W>>,
) -> Result<CollectedStep, RunnerError> {
    loop {
        let Ok(answer) = receive_bot_answer(bot, &config.game_id) else {
            outstanding.remove(&seat);
            let reply = host.request(RunnerToHostMessage::ForceForfeit {
                game_id: config.game_id.clone(),
                seat,
                cause: "process_crash".to_owned(),
            })?;
            return Ok(CollectedStep {
                next_step: expect_step_result(reply)?,
                forfeit: Some(TerminalClassification::TechnicalForfeit {
                    offending_seat: seat,
                    cause: "process_crash".to_owned(),
                }),
            });
        };

        let elapsed_ms = outstanding.get(&seat).map_or(0, |entry| {
            u64::try_from(entry.dispatched_at.elapsed().as_millis()).unwrap_or(u64::MAX)
        });
        let decision_seq = outstanding
            .get(&seat)
            .map_or(0, |entry| entry.prompt.decision_seq);

        let reply = host.request(RunnerToHostMessage::Step {
            game_id: config.game_id.clone(),
            actor_seat: seat,
            answer: answer.clone(),
        })?;

        match reply {
            HostToRunnerMessage::StepResult {
                seat_views,
                public_view,
                prompts,
                silent_seats,
                finished,
                winners,
                terminal_reason,
                ..
            } => {
                if let Some(writer) = archive.as_deref_mut() {
                    writer.write_record(&ArchiveRecord::ActionAttempt {
                        game_id: config.game_id.clone(),
                        step_index,
                        seat,
                        decision_seq,
                        elapsed_ms,
                        answer,
                        rejected: None,
                    })?;
                }
                *telemetry.decisions.entry(seat).or_insert(0) += 1;
                *telemetry.decision_ms.entry(seat).or_insert(0) += elapsed_ms;
                outstanding.remove(&seat);

                if clock.charge_decision(seat, elapsed_ms, true).is_err() && !finished {
                    let forfeit_reply = host.request(RunnerToHostMessage::ForceForfeit {
                        game_id: config.game_id.clone(),
                        seat,
                        cause: "timeout".to_owned(),
                    })?;
                    return Ok(CollectedStep {
                        next_step: expect_step_result(forfeit_reply)?,
                        forfeit: Some(TerminalClassification::TechnicalForfeit {
                            offending_seat: seat,
                            cause: "timeout".to_owned(),
                        }),
                    });
                }

                return Ok(CollectedStep {
                    next_step: StepResultFields {
                        seat_views,
                        public_view,
                        prompts,
                        silent_seats,
                        finished,
                        winners,
                        terminal_reason,
                    },
                    forfeit: None,
                });
            }
            HostToRunnerMessage::StepRejected {
                decision_seq: rej_seq,
                reason_code,
                detail,
                ..
            } => {
                *total_retries += 1;
                *telemetry.retries.entry(seat).or_insert(0) += 1;
                *telemetry.decision_ms.entry(seat).or_insert(0) += elapsed_ms;
                if let Some(writer) = archive.as_deref_mut() {
                    writer.write_record(&ArchiveRecord::ActionAttempt {
                        game_id: config.game_id.clone(),
                        step_index,
                        seat,
                        decision_seq: rej_seq,
                        elapsed_ms,
                        answer,
                        rejected: Some(reason_code),
                    })?;
                }

                if clock.charge_decision(seat, elapsed_ms, false).is_err() {
                    *telemetry.decisions.entry(seat).or_insert(0) += 1;
                    *telemetry.decision_ms.entry(seat).or_insert(0) += elapsed_ms;
                    outstanding.remove(&seat);
                    let forfeit_reply = host.request(RunnerToHostMessage::ForceForfeit {
                        game_id: config.game_id.clone(),
                        seat,
                        cause: "timeout".to_owned(),
                    })?;
                    return Ok(CollectedStep {
                        next_step: expect_step_result(forfeit_reply)?,
                        forfeit: Some(TerminalClassification::TechnicalForfeit {
                            offending_seat: seat,
                            cause: "timeout".to_owned(),
                        }),
                    });
                }

                let Some(entry) = outstanding.get_mut(&seat) else {
                    return Err(RunnerError::UnexpectedMessage(
                        "received StepRejected for non-outstanding seat".to_owned(),
                    ));
                };
                entry.retries_used = entry.retries_used.saturating_add(1);
                if entry.retries_used > config.max_retries_per_decision {
                    *telemetry.decisions.entry(seat).or_insert(0) += 1;
                    *telemetry.decision_ms.entry(seat).or_insert(0) += elapsed_ms;
                    outstanding.remove(&seat);
                    let forfeit_reply = host.request(RunnerToHostMessage::ForceForfeit {
                        game_id: config.game_id.clone(),
                        seat,
                        cause: "illegal_action_limit".to_owned(),
                    })?;
                    return Ok(CollectedStep {
                        next_step: expect_step_result(forfeit_reply)?,
                        forfeit: Some(TerminalClassification::TechnicalForfeit {
                            offending_seat: seat,
                            cause: "illegal_action_limit".to_owned(),
                        }),
                    });
                }

                let retries_left = config.max_retries_per_decision - entry.retries_used;
                let prompt_clone = entry.prompt.clone();
                entry.dispatched_at = Instant::now();
                bot.send(&ServerToClientMessage::ActionRejected {
                    game_id: config.game_id.clone(),
                    decision_seq: rej_seq,
                    reason_code,
                    detail,
                    retries_left,
                    prompt: Box::new(prompt_clone),
                })?;
            }
            other @ (HostToRunnerMessage::HelloHostAck { .. }
            | HostToRunnerMessage::ValidateDeckResult { .. }
            | HostToRunnerMessage::GameClosed { .. }) => {
                return Err(RunnerError::UnexpectedMessage(format!(
                    "expected step_result or step_rejected, got {other:?}"
                )));
            }
        }
    }
}

fn receive_bot_answer(
    bot: &mut dyn BotDriver,
    expected_game_id: &str,
) -> Result<DecisionAnswer, RunnerError> {
    loop {
        match bot.recv()? {
            ClientToServerMessage::Answer { game_id, answer } => {
                if game_id != expected_game_id {
                    return Err(RunnerError::UnexpectedMessage(format!(
                        "answer referenced wrong game_id '{game_id}'"
                    )));
                }
                return Ok(answer);
            }
            ClientToServerMessage::Ping { nonce } => {
                bot.send(&ServerToClientMessage::Pong { nonce })?;
            }
            other @ (ClientToServerMessage::Hello { .. }
            | ClientToServerMessage::JoinTable { .. }
            | ClientToServerMessage::ResumeTable { .. }
            | ClientToServerMessage::RequestResync { .. }) => {
                return Err(RunnerError::UnexpectedMessage(format!(
                    "expected answer from local bot, got {other:?}"
                )));
            }
        }
    }
}

fn handshake_host<H: HostDriver + ?Sized>(host: &mut H) -> Result<HostCapabilities, RunnerError> {
    let reply = host.request(RunnerToHostMessage::Hello {
        protocol: PROTOCOL_VERSION.to_owned(),
        minor: PROTOCOL_MINOR,
    })?;
    match reply {
        HostToRunnerMessage::HelloHostAck {
            protocol,
            minor: _,
            capabilities,
        } => {
            if protocol != PROTOCOL_VERSION {
                return Err(RunnerError::CapabilityMismatch(format!(
                    "host protocol '{protocol}' != '{PROTOCOL_VERSION}'"
                )));
            }
            Ok(capabilities)
        }
        other @ (HostToRunnerMessage::ValidateDeckResult { .. }
        | HostToRunnerMessage::StepResult { .. }
        | HostToRunnerMessage::StepRejected { .. }
        | HostToRunnerMessage::GameClosed { .. }) => Err(RunnerError::UnexpectedMessage(format!(
            "expected hello_host_ack, got {other:?}"
        ))),
    }
}

fn handshake_bot(
    bot: &mut dyn BotDriver,
    host_caps: &HostCapabilities,
) -> Result<BotCapabilities, RunnerError> {
    let msg = bot.recv()?;
    match msg {
        ClientToServerMessage::Hello {
            protocol,
            minor: _,
            capabilities,
        } => {
            if protocol != PROTOCOL_VERSION {
                return Err(RunnerError::CapabilityMismatch(format!(
                    "bot protocol '{protocol}' != '{PROTOCOL_VERSION}'"
                )));
            }
            bot.send(&ServerToClientMessage::HelloAck {
                protocol: PROTOCOL_VERSION.to_owned(),
                minor: PROTOCOL_MINOR,
                host_capabilities: host_caps.clone(),
            })?;
            Ok(capabilities)
        }
        other @ (ClientToServerMessage::JoinTable { .. }
        | ClientToServerMessage::ResumeTable { .. }
        | ClientToServerMessage::RequestResync { .. }
        | ClientToServerMessage::Answer { .. }
        | ClientToServerMessage::Ping { .. }) => Err(RunnerError::UnexpectedMessage(format!(
            "expected hello from bot, got {other:?}"
        ))),
    }
}

fn validate_host_capabilities(
    caps: &HostCapabilities,
    config: &MatchConfig,
    num_seats: u8,
) -> Result<(), RunnerError> {
    if num_seats < caps.min_seats || num_seats > caps.max_seats {
        return Err(RunnerError::CapabilityMismatch(format!(
            "host '{}' supports {}..={} seats, requested {num_seats}",
            caps.engine_name, caps.min_seats, caps.max_seats
        )));
    }
    if !caps.supported_formats.is_empty() && !caps.supported_formats.contains(&config.format) {
        return Err(RunnerError::CapabilityMismatch(format!(
            "host '{}' does not support format '{}'",
            caps.engine_name, config.format
        )));
    }
    if !caps.deck_disclosures.contains(&config.deck_disclosure) {
        return Err(RunnerError::CapabilityMismatch(format!(
            "host '{}' does not support deck disclosure {:?}",
            caps.engine_name, config.deck_disclosure
        )));
    }
    if !caps.mana_modes.contains(&config.mana_mode) {
        return Err(RunnerError::CapabilityMismatch(format!(
            "host '{}' does not support mana mode {:?}",
            caps.engine_name, config.mana_mode
        )));
    }
    Ok(())
}

fn validate_bot_capabilities(
    seat: SeatId,
    caps: &BotCapabilities,
    config: &MatchConfig,
    num_seats: u8,
) -> Result<(), RunnerError> {
    if num_seats > caps.max_seats {
        return Err(RunnerError::CapabilityMismatch(format!(
            "bot seat {} ('{}') supports at most {} seats, requested {num_seats}",
            seat.0, caps.bot_name, caps.max_seats
        )));
    }
    if caps.requires_open_decklist && config.deck_disclosure == DeckDisclosure::Closed {
        return Err(RunnerError::CapabilityMismatch(format!(
            "bot seat {} ('{}') requires Open deck disclosure",
            seat.0, caps.bot_name
        )));
    }
    Ok(())
}

/// Builds the per-seat `other_decks` map honoring [`DeckDisclosure`].
#[must_use]
pub fn build_disclosed_decks(
    viewer: SeatId,
    decks: &[DeckSpec],
    disclosure: DeckDisclosure,
) -> BTreeMap<SeatId, DisclosedDeck> {
    let mut out = BTreeMap::new();
    for (idx, deck) in decks.iter().enumerate() {
        let seat = SeatId(u8::try_from(idx).unwrap_or(0));
        if seat == viewer {
            continue;
        }
        let disclosed = match disclosure {
            DeckDisclosure::Open => DisclosedDeck::Exact { deck: deck.clone() },
            DeckDisclosure::Closed => DisclosedDeck::CountsOnly {
                main_count: deck.main.iter().map(|e| e.count).sum(),
                sideboard_count: deck.sideboard.iter().map(|e| e.count).sum(),
                commanders: deck.commanders.clone(),
            },
        };
        out.insert(seat, disclosed);
    }
    out
}

fn expect_step_result(msg: HostToRunnerMessage) -> Result<StepResultFields, RunnerError> {
    match msg {
        HostToRunnerMessage::StepResult {
            seat_views,
            public_view,
            prompts,
            silent_seats,
            finished,
            winners,
            terminal_reason,
            ..
        } => Ok(StepResultFields {
            seat_views,
            public_view,
            prompts,
            silent_seats,
            finished,
            winners,
            terminal_reason,
        }),
        other @ (HostToRunnerMessage::HelloHostAck { .. }
        | HostToRunnerMessage::ValidateDeckResult { .. }
        | HostToRunnerMessage::StepRejected { .. }
        | HostToRunnerMessage::GameClosed { .. }) => Err(RunnerError::UnexpectedMessage(format!(
            "expected step_result, got {other:?}"
        ))),
    }
}

fn archive_step_batches<W: Write>(
    writer: &mut ArchiveWriter<W>,
    game_id: &str,
    step_index: usize,
    step: &StepResultFields,
    is_initial: bool,
) -> Result<(), RunnerError> {
    for (&seat, bundle) in &step.seat_views {
        if step.silent_seats.contains(&seat) {
            continue;
        }
        if is_initial || !bundle.events.is_empty() {
            writer.write_record(&ArchiveRecord::StreamBatch {
                game_id: game_id.to_owned(),
                step_index,
                cursor: bundle.cursor.clone(),
                events: bundle.events.clone(),
            })?;
        }
    }
    if let Some(public_bundle) = &step.public_view
        && step.silent_seats.is_empty()
        && (is_initial || !public_bundle.events.is_empty())
    {
        writer.write_record(&ArchiveRecord::StreamBatch {
            game_id: game_id.to_owned(),
            step_index,
            cursor: public_bundle.cursor.clone(),
            events: public_bundle.events.clone(),
        })?;
    }
    Ok(())
}
