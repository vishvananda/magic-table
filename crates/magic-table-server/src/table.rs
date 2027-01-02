#![forbid(clippy::wildcard_enum_match_arm)]

//! Per-table serialized actor (`TableActor`) enforcing async/blocking Host
//! separation, constant-time seat authentication, reconnect grace timers,
//! chess clocks, and bounded spectator isolation (`design/spec.md` §4).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use magic_table_proto::messages::ViewerProjectionBundle;
use magic_table_proto::{
    BotCapabilities, CombatDamageMode, DecisionAnswer, DecisionPrompt, DeckDisclosure, DeckSpec,
    HostCapabilities, HostToRunnerMessage, ManaMode, ObservationMode, RejectionReasonCode,
    RunnerToHostMessage, SeatId, SeatRole, ServerToClientMessage, TableStatus,
    TerminalClassification, TerminalReason, TimeControl,
};
use magic_table_runner::runner::build_disclosed_decks;
use magic_table_runner::{ChessClock, HostDriver, derive_bot_seed, derive_host_seed};
use tokio::sync::{Semaphore, mpsc, oneshot};

use crate::api::TableInfoResponse;
use crate::replay::{ResumePlan, SeatCatchupBuffer};

/// Commands sent by HTTP/WebSocket tasks to a table's serialized actor.
pub enum TableCommand {
    /// Inspect public table metadata (`GET /v1/tables/{id}`).
    GetInfo {
        /// Response channel.
        reply: oneshot::Sender<TableInfoResponse>,
    },
    /// Authenticate and attach a remote player seat (`JoinTable`).
    JoinPlayer {
        /// Client-supplied seat token.
        seat_token: String,
        /// Negotiated bot capabilities.
        bot_capabilities: BotCapabilities,
        /// Requested observation delivery mode.
        preferred_observation_mode: ObservationMode,
        /// Outbound frame sender for this player's WebSocket writer.
        outbound: mpsc::Sender<ServerToClientMessage>,
        /// Reply carrying `(seat, conn_id)` or rejection reason.
        reply: oneshot::Sender<Result<(SeatId, u64), (RejectionReasonCode, String)>>,
    },
    /// Authenticate and reconnect an existing remote player seat (`ResumeTable`).
    ResumePlayer {
        /// Client-supplied seat token.
        seat_token: String,
        /// Last stream sequence processed by client.
        last_seq: u64,
        /// Last stream digest processed by client.
        last_digest: String,
        /// Outbound frame sender for the new WebSocket writer.
        outbound: mpsc::Sender<ServerToClientMessage>,
        /// Reply carrying `(seat, conn_id)` or rejection reason.
        reply: oneshot::Sender<Result<(SeatId, u64), (RejectionReasonCode, String)>>,
    },
    /// Authenticate and attach a read-only spectator (`JoinTable { role: Spectator }`).
    JoinSpectator {
        /// Client-supplied spectator token.
        spectator_token: String,
        /// Bounded outbound sender (capacity = `spectator_queue_cap`).
        outbound: mpsc::Sender<ServerToClientMessage>,
        /// Reply carrying spectator `conn_id` or rejection reason.
        reply: oneshot::Sender<Result<u64, (RejectionReasonCode, String)>>,
    },
    /// Submit a decision answer from an already-authenticated player seat.
    PlayerAnswer {
        /// Authenticated seat bound to this socket.
        seat: SeatId,
        /// Connection ID fencing stale sockets.
        conn_id: u64,
        /// Game identifier.
        game_id: String,
        /// Decision answer payload.
        answer: DecisionAnswer,
    },
    /// Handle an explicit `request_resync` from an authenticated seat.
    RequestResync {
        /// Authenticated seat (`None` for spectator).
        seat: Option<SeatId>,
        /// Connection ID.
        conn_id: u64,
    },
    /// Notify actor that a player WebSocket disconnected.
    PlayerDisconnected {
        /// Authenticated seat.
        seat: SeatId,
        /// Disconnected connection ID.
        conn_id: u64,
    },
    /// Notify actor that a spectator WebSocket disconnected.
    SpectatorDisconnected {
        /// Disconnected spectator ID.
        conn_id: u64,
    },
}

/// Clonable handle to a running [`TableActor`].
#[derive(Clone)]
pub struct TableHandle {
    tx: mpsc::Sender<TableCommand>,
}

impl TableHandle {
    /// Sends a command to the table actor.
    ///
    /// # Errors
    /// Returns an error if the underlying table actor task has already exited.
    pub async fn send(&self, cmd: TableCommand) -> Result<(), String> {
        self.tx
            .send(cmd)
            .await
            .map_err(|_| "table actor has terminated".to_owned())
    }
}

/// Parameters required to spawn a [`TableActor`].
pub struct TableInit {
    /// Unique table/game identifier.
    pub table_id: String,
    /// Format identifier.
    pub format: String,
    /// Match seed.
    pub match_seed: u64,
    /// Starting life total.
    pub starting_life: i32,
    /// Decklist disclosure policy.
    pub deck_disclosure: DeckDisclosure,
    /// Negotiated mana payment mode.
    pub mana_mode: ManaMode,
    /// Negotiated combat damage mode.
    pub combat_damage_mode: CombatDamageMode,
    /// Chess clock and reconnect grace config.
    pub time_control: TimeControl,
    /// Per-seat decks (`0..N`).
    pub decks: Vec<DeckSpec>,
    /// Server-issued per-seat authentication tokens (`0..N`).
    pub seat_tokens: BTreeMap<SeatId, String>,
    /// Server-issued spectator authentication token.
    pub spectator_token: String,
    /// Pre-validated Host engine driver owned exclusively by this table.
    pub host: Box<dyn HostDriver>,
    /// Host capabilities.
    pub host_capabilities: HostCapabilities,
    /// Shared semaphore capping concurrent blocking Host steps across tables.
    pub host_semaphore: Arc<Semaphore>,
    /// Bounded catchup event ceiling per seat.
    pub catchup_max_events: usize,
    /// Bounded catchup byte ceiling per seat.
    pub catchup_max_bytes: usize,
    /// Max retries per decision before technical forfeit.
    pub max_retries_per_decision: u8,
}

struct PlayerConnection {
    conn_id: u64,
    outbound: mpsc::Sender<ServerToClientMessage>,
}

struct SpectatorConnection {
    conn_id: u64,
    outbound: mpsc::Sender<ServerToClientMessage>,
}

struct OutstandingSeatPrompt {
    prompt: DecisionPrompt,
    dispatched_at: Instant,
    retries_used: u8,
}

/// Spawns a dedicated serialized actor task for one hosted table and returns
/// its [`TableHandle`].
#[must_use]
pub fn spawn_table_actor(init: TableInit) -> TableHandle {
    let (tx, rx) = mpsc::channel(256);
    let actor = TableActor::new(init, rx);
    tokio::spawn(actor.run());
    TableHandle { tx }
}

struct TableActor {
    table_id: String,
    format: String,
    match_seed: u64,
    starting_life: i32,
    deck_disclosure: DeckDisclosure,
    mana_mode: ManaMode,
    combat_damage_mode: CombatDamageMode,
    time_control: TimeControl,
    decks: Vec<DeckSpec>,
    seat_tokens: BTreeMap<SeatId, String>,
    spectator_token: String,
    host: Option<Box<dyn HostDriver>>,
    host_capabilities: HostCapabilities,
    host_semaphore: Arc<Semaphore>,
    max_retries_per_decision: u8,

    rx: mpsc::Receiver<TableCommand>,
    next_conn_id: u64,
    status: TableStatus,
    current_turn: u32,
    joined_once: BTreeMap<SeatId, bool>,
    players: BTreeMap<SeatId, PlayerConnection>,
    // Key by seat so the negotiated mode survives a transport disconnect.
    live_views: BTreeSet<SeatId>,
    spectators: Vec<SpectatorConnection>,
    catchup: BTreeMap<SeatId, SeatCatchupBuffer>,
    public_catchup: SeatCatchupBuffer,
    clock: ChessClock,
    outstanding: BTreeMap<SeatId, OutstandingSeatPrompt>,
    disconnect_deadlines: BTreeMap<SeatId, Instant>,
    winners: Vec<SeatId>,
    classification: Option<TerminalClassification>,
    forfeit_override: Option<TerminalClassification>,
}

impl TableActor {
    fn new(init: TableInit, rx: mpsc::Receiver<TableCommand>) -> Self {
        let num_seats = u8::try_from(init.decks.len()).unwrap_or(2);
        let mut catchup = BTreeMap::new();
        let mut joined_once = BTreeMap::new();
        for idx in 0..num_seats {
            let seat = SeatId(idx);
            catchup.insert(
                seat,
                SeatCatchupBuffer::new(init.catchup_max_events, init.catchup_max_bytes),
            );
            joined_once.insert(seat, false);
        }
        let public_catchup =
            SeatCatchupBuffer::new(init.catchup_max_events, init.catchup_max_bytes);
        let clock = ChessClock::new(init.time_control, num_seats);

        Self {
            table_id: init.table_id,
            format: init.format,
            match_seed: init.match_seed,
            starting_life: init.starting_life,
            deck_disclosure: init.deck_disclosure,
            mana_mode: init.mana_mode,
            combat_damage_mode: init.combat_damage_mode,
            time_control: init.time_control,
            decks: init.decks,
            seat_tokens: init.seat_tokens,
            spectator_token: init.spectator_token,
            host: Some(init.host),
            host_capabilities: init.host_capabilities,
            host_semaphore: init.host_semaphore,
            max_retries_per_decision: init.max_retries_per_decision,
            rx,
            next_conn_id: 1,
            status: TableStatus::WaitingForPlayers,
            current_turn: 0,
            joined_once,
            players: BTreeMap::new(),
            live_views: BTreeSet::new(),
            spectators: Vec::new(),
            catchup,
            public_catchup,
            clock,
            outstanding: BTreeMap::new(),
            disconnect_deadlines: BTreeMap::new(),
            winners: Vec::new(),
            classification: None,
            forfeit_override: None,
        }
    }

    async fn run(mut self) {
        let mut tick = tokio::time::interval(Duration::from_millis(50));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                maybe_cmd = self.rx.recv() => {
                    let Some(cmd) = maybe_cmd else {
                        break;
                    };
                    self.handle_command(cmd).await;
                }
                _ = tick.tick(), if self.status == TableStatus::InProgress => {
                    self.check_deadlines().await;
                }
            }
        }

        if let Some(host) = self.host.take() {
            let game_id = self.table_id.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let mut h = host;
                let _ = h.request(RunnerToHostMessage::CloseGame { game_id });
            })
            .await;
        }
    }

    fn observation_mode(&self, seat: SeatId) -> ObservationMode {
        if self.live_views.contains(&seat) {
            ObservationMode::FullOnChange
        } else {
            ObservationMode::FullEveryDecision
        }
    }

    fn alloc_conn_id(&mut self) -> u64 {
        let id = self.next_conn_id;
        self.next_conn_id += 1;
        id
    }

    fn authenticate_seat(&self, supplied: &str) -> Option<SeatId> {
        for (&seat, expected) in &self.seat_tokens {
            if constant_time_eq(supplied.as_bytes(), expected.as_bytes()) {
                return Some(seat);
            }
        }
        None
    }

    async fn run_host_blocking(
        &mut self,
        msg: RunnerToHostMessage,
    ) -> Result<HostToRunnerMessage, String> {
        let permit = self
            .host_semaphore
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| "host semaphore closed".to_owned())?;
        let mut host = self
            .host
            .take()
            .ok_or_else(|| "host driver unavailable".to_owned())?;

        let result = tokio::task::spawn_blocking(move || {
            let reply = host.request(msg);
            (host, reply)
        })
        .await;
        drop(permit);

        match result {
            Ok((returned_host, reply)) => {
                self.host = Some(returned_host);
                reply.map_err(|err| err.to_string())
            }
            Err(join_err) => Err(format!("blocking host step panicked: {join_err}")),
        }
    }

    async fn handle_command(&mut self, cmd: TableCommand) {
        match cmd {
            TableCommand::GetInfo { reply } => {
                let _ = reply.send(self.info_snapshot());
            }
            TableCommand::JoinPlayer {
                seat_token,
                bot_capabilities,
                preferred_observation_mode,
                outbound,
                reply,
            } => {
                let Some(seat) = self.authenticate_seat(&seat_token) else {
                    let _ = reply.send(Err((
                        RejectionReasonCode::UnauthorizedSeat,
                        "invalid seat token".to_owned(),
                    )));
                    return;
                };
                let num_seats = u8::try_from(self.decks.len()).unwrap_or(2);
                if num_seats > bot_capabilities.max_seats {
                    let _ = reply.send(Err((
                        RejectionReasonCode::ConstraintUnsatisfied,
                        format!(
                            "bot supports at most {} seats, table has {num_seats}",
                            bot_capabilities.max_seats
                        ),
                    )));
                    return;
                }
                if bot_capabilities.requires_open_decklist
                    && self.deck_disclosure == DeckDisclosure::Closed
                {
                    let _ = reply.send(Err((
                        RejectionReasonCode::ConstraintUnsatisfied,
                        "bot requires Open deck disclosure".to_owned(),
                    )));
                    return;
                }
                if self.status != TableStatus::WaitingForPlayers {
                    let _ = reply.send(Err((
                        RejectionReasonCode::ConstraintUnsatisfied,
                        "table already started; use resume_table to reconnect".to_owned(),
                    )));
                    return;
                }

                match preferred_observation_mode {
                    ObservationMode::FullOnChange => {
                        self.live_views.insert(seat);
                    }
                    ObservationMode::FullEveryDecision | ObservationMode::DeltaWithPeriodicFull => {
                        self.live_views.remove(&seat);
                    }
                }
                let conn_id = self.alloc_conn_id();
                let _ = outbound.try_send(ServerToClientMessage::TableJoined {
                    table_id: self.table_id.clone(),
                    seat: Some(seat),
                    role: SeatRole::Player,
                    status: self.status,
                    mana_mode: self.mana_mode,
                    observation_mode: self.observation_mode(seat),
                });

                self.players
                    .insert(seat, PlayerConnection { conn_id, outbound });
                self.joined_once.insert(seat, true);
                self.disconnect_deadlines.remove(&seat);
                let _ = reply.send(Ok((seat, conn_id)));

                if self.joined_once.values().all(|&joined| joined) {
                    self.start_match().await;
                }
            }
            TableCommand::ResumePlayer {
                seat_token,
                last_seq,
                last_digest,
                outbound,
                reply,
            } => {
                let Some(seat) = self.authenticate_seat(&seat_token) else {
                    let _ = reply.send(Err((
                        RejectionReasonCode::UnauthorizedSeat,
                        "invalid seat token".to_owned(),
                    )));
                    return;
                };
                if self.status == TableStatus::Finished {
                    let _ = reply.send(Err((
                        RejectionReasonCode::ConstraintUnsatisfied,
                        "table has already finished".to_owned(),
                    )));
                    return;
                }

                let plan = self.catchup.get(&seat).map_or(
                    ResumePlan::CursorMismatch {
                        detail: "unknown seat catchup buffer".to_owned(),
                    },
                    |buf| buf.plan_resume(last_seq, &last_digest),
                );

                match plan {
                    ResumePlan::CursorMismatch { detail } => {
                        let _ = reply.send(Err((RejectionReasonCode::CursorMismatch, detail)));
                    }
                    ResumePlan::Replay {
                        batches,
                        active_prompt,
                        latest_observation,
                        current_cursor,
                    } => {
                        let conn_id = self.alloc_conn_id();
                        self.players.insert(
                            seat,
                            PlayerConnection {
                                conn_id,
                                outbound: outbound.clone(),
                            },
                        );
                        self.disconnect_deadlines.remove(&seat);
                        let _ = reply.send(Ok((seat, conn_id)));

                        let _ = outbound
                            .send(ServerToClientMessage::TableJoined {
                                table_id: self.table_id.clone(),
                                seat: Some(seat),
                                role: SeatRole::Player,
                                status: self.status,
                                mana_mode: self.mana_mode,
                                observation_mode: self.observation_mode(seat),
                            })
                            .await;

                        for batch in batches {
                            let _ = outbound
                                .send(ServerToClientMessage::ObserveUpdate {
                                    game_id: self.table_id.clone(),
                                    cursor: batch.cursor,
                                    events: batch.events,
                                    observation: None,
                                })
                                .await;
                        }

                        // Event replay alone cannot reconstruct an idle player's board.
                        if self.live_views.contains(&seat)
                            && active_prompt.is_none()
                            && let Some(cursor) = current_cursor.as_ref()
                        {
                            let mut anchor = cursor.clone();
                            anchor.prev_seq = anchor.seq;
                            let _ = outbound
                                .send(ServerToClientMessage::ObserveUpdate {
                                    game_id: self.table_id.clone(),
                                    cursor: anchor,
                                    events: Vec::new(),
                                    observation: latest_observation.map(Box::new),
                                })
                                .await;
                        } else if let (Some(prompt), Some(cursor)) = (active_prompt, current_cursor)
                        {
                            // Re-deliver unchanged active prompt with 0 events so BeliefTracker
                            // keeps cursor continuity cleanly.
                            let redeliver_cursor = magic_table_proto::StreamCursor {
                                viewer: cursor.viewer,
                                prev_seq: cursor.seq,
                                seq: cursor.seq,
                                digest: cursor.digest,
                            };
                            if let Some(entry) = self.outstanding.get_mut(&seat) {
                                entry.dispatched_at = Instant::now();
                            }
                            let _ = outbound
                                .send(ServerToClientMessage::Choose {
                                    game_id: self.table_id.clone(),
                                    clock: self.clock.snapshot(seat),
                                    cursor: redeliver_cursor,
                                    events: Vec::new(),
                                    observation: latest_observation.map(Box::new),
                                    prompt: Box::new(prompt),
                                })
                                .await;
                        }
                    }
                    ResumePlan::FullResync {
                        cursor,
                        observation,
                        active_prompt,
                    } => {
                        let conn_id = self.alloc_conn_id();
                        self.players.insert(
                            seat,
                            PlayerConnection {
                                conn_id,
                                outbound: outbound.clone(),
                            },
                        );
                        self.disconnect_deadlines.remove(&seat);
                        let _ = reply.send(Ok((seat, conn_id)));

                        let _ = outbound
                            .send(ServerToClientMessage::TableJoined {
                                table_id: self.table_id.clone(),
                                seat: Some(seat),
                                role: SeatRole::Player,
                                status: self.status,
                                mana_mode: self.mana_mode,
                                observation_mode: self.observation_mode(seat),
                            })
                            .await;

                        let resync_cursor = magic_table_proto::StreamCursor {
                            viewer: cursor.viewer,
                            prev_seq: cursor.seq,
                            seq: cursor.seq,
                            digest: cursor.digest,
                        };
                        let _ = outbound
                            .send(ServerToClientMessage::ObserveUpdate {
                                game_id: self.table_id.clone(),
                                cursor: resync_cursor.clone(),
                                events: Vec::new(),
                                observation: Some(Box::new(observation.clone())),
                            })
                            .await;

                        if let Some(prompt) = active_prompt {
                            if let Some(entry) = self.outstanding.get_mut(&seat) {
                                entry.dispatched_at = Instant::now();
                            }
                            let _ = outbound
                                .send(ServerToClientMessage::Choose {
                                    game_id: self.table_id.clone(),
                                    clock: self.clock.snapshot(seat),
                                    cursor: resync_cursor,
                                    events: Vec::new(),
                                    observation: Some(Box::new(observation)),
                                    prompt: Box::new(prompt),
                                })
                                .await;
                        }
                    }
                }
            }
            TableCommand::JoinSpectator {
                spectator_token,
                outbound,
                reply,
            } => {
                if !constant_time_eq(spectator_token.as_bytes(), self.spectator_token.as_bytes()) {
                    let _ = reply.send(Err((
                        RejectionReasonCode::UnauthorizedSeat,
                        "invalid spectator token".to_owned(),
                    )));
                    return;
                }
                let conn_id = self.alloc_conn_id();
                let _ = outbound.try_send(ServerToClientMessage::TableJoined {
                    table_id: self.table_id.clone(),
                    seat: None,
                    role: SeatRole::Spectator,
                    status: self.status,
                    mana_mode: self.mana_mode,
                    observation_mode: ObservationMode::FullEveryDecision,
                });

                if let (Some(cursor), Some(obs)) = (
                    self.public_catchup.latest_cursor().cloned(),
                    self.public_catchup.latest_observation().cloned(),
                ) {
                    let resync_cursor = magic_table_proto::StreamCursor {
                        viewer: None,
                        prev_seq: cursor.seq,
                        seq: cursor.seq,
                        digest: cursor.digest,
                    };
                    let _ = outbound.try_send(ServerToClientMessage::ObserveUpdate {
                        game_id: self.table_id.clone(),
                        cursor: resync_cursor,
                        events: Vec::new(),
                        observation: Some(Box::new(obs)),
                    });
                }

                self.spectators
                    .push(SpectatorConnection { conn_id, outbound });
                let _ = reply.send(Ok(conn_id));
            }
            TableCommand::PlayerAnswer {
                seat,
                conn_id,
                game_id,
                answer,
            } => {
                if self.status != TableStatus::InProgress {
                    return;
                }
                if self
                    .players
                    .get(&seat)
                    .is_none_or(|conn| conn.conn_id != conn_id)
                {
                    return;
                }
                if game_id != self.table_id {
                    self.send_to_player(
                        seat,
                        ServerToClientMessage::ProtocolError {
                            reason_code: RejectionReasonCode::StaleInteractionId,
                            detail: format!("unknown game_id '{game_id}'"),
                        },
                    );
                    return;
                }
                self.handle_player_answer(seat, answer).await;
            }
            TableCommand::RequestResync { seat, conn_id } => {
                if let Some(seat_id) = seat {
                    if self
                        .players
                        .get(&seat_id)
                        .is_some_and(|conn| conn.conn_id == conn_id)
                        && let Some(buf) = self.catchup.get(&seat_id)
                        && let (Some(cursor), Some(obs)) = (
                            buf.latest_cursor().cloned(),
                            buf.latest_observation().cloned(),
                        )
                    {
                        let resync_cursor = magic_table_proto::StreamCursor {
                            viewer: cursor.viewer,
                            prev_seq: cursor.seq,
                            seq: cursor.seq,
                            digest: cursor.digest,
                        };
                        self.send_to_player(
                            seat_id,
                            ServerToClientMessage::ObserveUpdate {
                                game_id: self.table_id.clone(),
                                cursor: resync_cursor,
                                events: Vec::new(),
                                observation: Some(Box::new(obs)),
                            },
                        );
                    }
                } else if let Some(spec) = self.spectators.iter().find(|s| s.conn_id == conn_id)
                    && let (Some(cursor), Some(obs)) = (
                        self.public_catchup.latest_cursor().cloned(),
                        self.public_catchup.latest_observation().cloned(),
                    )
                {
                    let resync_cursor = magic_table_proto::StreamCursor {
                        viewer: None,
                        prev_seq: cursor.seq,
                        seq: cursor.seq,
                        digest: cursor.digest,
                    };
                    let _ = spec
                        .outbound
                        .try_send(ServerToClientMessage::ObserveUpdate {
                            game_id: self.table_id.clone(),
                            cursor: resync_cursor,
                            events: Vec::new(),
                            observation: Some(Box::new(obs)),
                        });
                }
            }
            TableCommand::PlayerDisconnected { seat, conn_id } => {
                let is_current = self
                    .players
                    .get(&seat)
                    .is_some_and(|conn| conn.conn_id == conn_id);
                if !is_current {
                    return;
                }
                self.players.remove(&seat);
                if self.status == TableStatus::InProgress {
                    let grace = Duration::from_millis(self.time_control.reconnect_grace_ms);
                    if grace.is_zero() {
                        self.force_forfeit_seat(seat, "disconnect_timeout").await;
                    } else {
                        self.disconnect_deadlines
                            .insert(seat, Instant::now() + grace);
                    }
                }
            }
            TableCommand::SpectatorDisconnected { conn_id } => {
                self.spectators.retain(|spec| spec.conn_id != conn_id);
            }
        }
    }

    async fn start_match(&mut self) {
        self.status = TableStatus::InProgress;
        let num_seats = u8::try_from(self.decks.len()).unwrap_or(2);
        let host_seed = derive_host_seed(self.match_seed);

        let Ok(reply) = self
            .run_host_blocking(RunnerToHostMessage::NewGame {
                game_id: self.table_id.clone(),
                format: self.format.clone(),
                host_seed,
                decks: self.decks.clone(),
                starting_life: self.starting_life,
                mana_mode: self.mana_mode,
                combat_damage_mode: self.combat_damage_mode,
                emit_public_view: true,
            })
            .await
        else {
            self.status = TableStatus::Finished;
            return;
        };

        // Deliver `GameStart` to every player seat and connected spectator.
        for idx in 0..num_seats {
            let seat = SeatId(idx);
            let other_decks = build_disclosed_decks(seat, &self.decks, self.deck_disclosure);
            self.send_to_player(
                seat,
                ServerToClientMessage::GameStart {
                    game_id: self.table_id.clone(),
                    format: self.format.clone(),
                    seat: Some(seat),
                    num_seats,
                    bot_seed: derive_bot_seed(self.match_seed, seat),
                    time_control: self.time_control,
                    deck_disclosure: self.deck_disclosure,
                    own_deck: Some(self.decks[usize::from(idx)].clone()),
                    other_decks,
                },
            );
        }

        self.broadcast_spectators(&ServerToClientMessage::GameStart {
            game_id: self.table_id.clone(),
            format: self.format.clone(),
            seat: None,
            num_seats,
            bot_seed: 0,
            time_control: self.time_control,
            deck_disclosure: self.deck_disclosure,
            own_deck: None,
            other_decks: BTreeMap::new(),
        });

        self.apply_host_reply(reply, true, None).await;
    }

    async fn handle_player_answer(&mut self, seat: SeatId, answer: DecisionAnswer) {
        let elapsed_ms = self.outstanding.get(&seat).map_or(0, |entry| {
            u64::try_from(entry.dispatched_at.elapsed().as_millis()).unwrap_or(u64::MAX)
        });

        let Ok(reply) = self
            .run_host_blocking(RunnerToHostMessage::Step {
                game_id: self.table_id.clone(),
                actor_seat: seat,
                answer,
            })
            .await
        else {
            return;
        };

        match reply {
            HostToRunnerMessage::StepResult { .. } => {
                self.outstanding.remove(&seat);
                if let Some(buf) = self.catchup.get_mut(&seat) {
                    buf.set_active_prompt(None);
                }
                let is_finished = matches!(
                    reply,
                    HostToRunnerMessage::StepResult { finished: true, .. }
                );
                if !is_finished && self.clock.charge_decision(seat, elapsed_ms, true).is_err() {
                    self.force_forfeit_seat(seat, "timeout").await;
                    return;
                }
                self.apply_host_reply(reply, false, Some(seat)).await;
            }
            HostToRunnerMessage::StepRejected {
                decision_seq,
                reason_code,
                detail,
                ..
            } => {
                if self.clock.charge_decision(seat, elapsed_ms, false).is_err() {
                    self.force_forfeit_seat(seat, "timeout").await;
                    return;
                }
                let Some(entry) = self.outstanding.get_mut(&seat) else {
                    self.send_to_player(
                        seat,
                        ServerToClientMessage::ProtocolError {
                            reason_code,
                            detail,
                        },
                    );
                    return;
                };
                entry.retries_used = entry.retries_used.saturating_add(1);
                if entry.retries_used > self.max_retries_per_decision {
                    self.force_forfeit_seat(seat, "illegal_action_limit").await;
                    return;
                }
                let retries_left = self.max_retries_per_decision - entry.retries_used;
                let prompt = entry.prompt.clone();
                entry.dispatched_at = Instant::now();
                self.send_to_player(
                    seat,
                    ServerToClientMessage::ActionRejected {
                        game_id: self.table_id.clone(),
                        decision_seq,
                        reason_code,
                        detail,
                        retries_left,
                        prompt: Box::new(prompt),
                    },
                );
            }
            HostToRunnerMessage::HelloHostAck { .. }
            | HostToRunnerMessage::ValidateDeckResult { .. }
            | HostToRunnerMessage::GameClosed { .. } => {}
        }
    }

    async fn apply_host_reply(
        &mut self,
        msg: HostToRunnerMessage,
        is_initial: bool,
        answered: Option<SeatId>,
    ) {
        let HostToRunnerMessage::StepResult {
            seat_views,
            public_view,
            prompts,
            silent_seats,
            finished,
            winners,
            terminal_reason,
            ..
        } = msg
        else {
            return;
        };

        if let Some(first_bundle) = seat_views.values().next() {
            self.current_turn = first_bundle.observation.turn;
        }

        let mut changed = BTreeSet::new();
        // Update bounded catchup ring buffers with ONLY already-redacted data.
        for (&seat, bundle) in &seat_views {
            if silent_seats.contains(&seat) {
                continue;
            }
            if let Some(buf) = self.catchup.get_mut(&seat) {
                // Compare only redacted observations, before replacing the last one.
                // An accepted answer also releases a waiting UI on an eventless pass.
                if self.live_views.contains(&seat)
                    && (answered == Some(seat)
                        || buf.latest_observation() != Some(&bundle.observation))
                {
                    changed.insert(seat);
                }
                buf.record_step(
                    bundle.cursor.clone(),
                    bundle.events.clone(),
                    bundle.observation.clone(),
                    is_initial,
                );
            }
        }
        if let Some(pub_bundle) = &public_view
            && silent_seats.is_empty()
        {
            self.public_catchup.record_step(
                pub_bundle.cursor.clone(),
                pub_bundle.events.clone(),
                pub_bundle.observation.clone(),
                is_initial,
            );
        }

        if finished {
            let classification =
                self.forfeit_override
                    .take()
                    .unwrap_or_else(|| TerminalClassification::Gameplay {
                        reason: terminal_reason.unwrap_or(TerminalReason::RulesOutcome),
                    });
            self.status = TableStatus::Finished;
            self.winners.clone_from(&winners);
            self.classification = Some(classification.clone());
            self.outstanding.clear();
            self.disconnect_deadlines.clear();

            for (&seat, bundle) in &seat_views {
                if let Some(buf) = self.catchup.get_mut(&seat) {
                    buf.set_active_prompt(None);
                }
                // Deliver the terminal view without changing the GameOver wire shape
                // or applying the final events twice. Other clients retain their frames.
                let mut cursor = bundle.cursor.clone();
                let events = if self.live_views.contains(&seat) && !silent_seats.contains(&seat) {
                    self.send_update(seat, bundle, true);
                    cursor.prev_seq = cursor.seq;
                    Vec::new()
                } else {
                    bundle.events.clone()
                };
                self.send_to_player(
                    seat,
                    ServerToClientMessage::GameOver {
                        game_id: self.table_id.clone(),
                        cursor,
                        events,
                        winners: winners.clone(),
                        classification: classification.clone(),
                    },
                );
            }
            if let Some(pub_bundle) = &public_view {
                self.broadcast_spectators(&ServerToClientMessage::GameOver {
                    game_id: self.table_id.clone(),
                    cursor: pub_bundle.cursor.clone(),
                    events: pub_bundle.events.clone(),
                    winners: winners.clone(),
                    classification,
                });
            }
            let _ = self
                .run_host_blocking(RunnerToHostMessage::CloseGame {
                    game_id: self.table_id.clone(),
                })
                .await;
            return;
        }

        // Fan out per-seat updates and new prompts.
        for (&seat, bundle) in &seat_views {
            if silent_seats.contains(&seat) {
                continue;
            }
            let active_prompt = prompts.iter().find(|prompt| prompt.controller_seat == seat);

            if let Some(prompt) = active_prompt {
                if self
                    .outstanding
                    .get(&seat)
                    .is_none_or(|entry| entry.prompt.interaction_id != prompt.interaction_id)
                {
                    if let Some(buf) = self.catchup.get_mut(&seat) {
                        buf.set_active_prompt(Some(prompt.clone()));
                    }
                    self.outstanding.insert(
                        seat,
                        OutstandingSeatPrompt {
                            prompt: prompt.clone(),
                            dispatched_at: Instant::now(),
                            retries_used: 0,
                        },
                    );
                    self.send_to_player(
                        seat,
                        ServerToClientMessage::Choose {
                            game_id: self.table_id.clone(),
                            clock: self.clock.snapshot(seat),
                            cursor: bundle.cursor.clone(),
                            events: bundle.events.clone(),
                            observation: Some(Box::new(bundle.observation.clone())),
                            prompt: Box::new(prompt.clone()),
                        },
                    );
                    continue;
                }
            } else if let Some(buf) = self.catchup.get_mut(&seat) {
                buf.set_active_prompt(None);
            }
            if is_initial || !bundle.events.is_empty() || changed.contains(&seat) {
                self.send_update(seat, bundle, is_initial || self.live_views.contains(&seat));
            }
        }

        // Fan out public view to spectators without ever blocking players.
        if let Some(pub_bundle) = public_view
            && silent_seats.is_empty()
            && (is_initial || !pub_bundle.events.is_empty())
        {
            self.fanout_public_bundle(&pub_bundle, is_initial);
        }
    }

    fn send_update(&mut self, seat: SeatId, bundle: &ViewerProjectionBundle, include_obs: bool) {
        self.send_to_player(
            seat,
            ServerToClientMessage::ObserveUpdate {
                game_id: self.table_id.clone(),
                cursor: bundle.cursor.clone(),
                events: bundle.events.clone(),
                observation: include_obs.then(|| Box::new(bundle.observation.clone())),
            },
        );
    }

    fn fanout_public_bundle(&mut self, bundle: &ViewerProjectionBundle, include_obs: bool) {
        let msg = ServerToClientMessage::ObserveUpdate {
            game_id: self.table_id.clone(),
            cursor: bundle.cursor.clone(),
            events: bundle.events.clone(),
            observation: include_obs.then(|| Box::new(bundle.observation.clone())),
        };
        self.broadcast_spectators(&msg);
    }

    fn send_to_player(&mut self, seat: SeatId, msg: ServerToClientMessage) {
        if let Some(conn) = self.players.get(&seat)
            && conn.outbound.try_send(msg).is_err()
        {
            // Closing the writer forces cursor recovery instead of losing a prompt.
            self.players.remove(&seat);
            if self.status == TableStatus::InProgress {
                self.disconnect_deadlines.entry(seat).or_insert_with(|| {
                    Instant::now() + Duration::from_millis(self.time_control.reconnect_grace_ms)
                });
            }
        }
    }

    /// Bounded non-blocking spectator fanout (`design/spec.md` §4.3): drops
    /// stalled spectators (`TrySendError::Full`) instead of applying
    /// backpressure to active seats.
    fn broadcast_spectators(&mut self, msg: &ServerToClientMessage) {
        self.spectators
            .retain(|spec| spec.outbound.try_send(msg.clone()).is_ok());
    }

    async fn check_deadlines(&mut self) {
        let now = Instant::now();

        // Check reconnect grace expirations first.
        let expired_disconnect = self
            .disconnect_deadlines
            .iter()
            .find(|&(_, &deadline)| now >= deadline)
            .map(|(&seat, _)| seat);
        if let Some(seat) = expired_disconnect {
            self.disconnect_deadlines.remove(&seat);
            self.force_forfeit_seat(seat, "disconnect_timeout").await;
            return;
        }

        // Check active decision clock timeouts for currently connected seats.
        let expired_clock = self.outstanding.iter().find_map(|(&seat, entry)| {
            if self.disconnect_deadlines.contains_key(&seat) {
                return None;
            }
            let elapsed_ms =
                u64::try_from(entry.dispatched_at.elapsed().as_millis()).unwrap_or(u64::MAX);
            let billable = elapsed_ms.saturating_sub(self.time_control.network_grace_ms);
            let bank = self.clock.remaining_bank_ms(seat);
            (billable > self.time_control.max_decision_ms || billable > bank).then_some(seat)
        });
        if let Some(seat) = expired_clock {
            self.force_forfeit_seat(seat, "timeout").await;
        }
    }

    async fn force_forfeit_seat(&mut self, seat: SeatId, cause: &str) {
        self.forfeit_override = Some(TerminalClassification::TechnicalForfeit {
            offending_seat: seat,
            cause: cause.to_owned(),
        });
        if let Ok(reply) = self
            .run_host_blocking(RunnerToHostMessage::ForceForfeit {
                game_id: self.table_id.clone(),
                seat,
                cause: cause.to_owned(),
            })
            .await
        {
            self.apply_host_reply(reply, false, None).await;
        }
    }

    fn info_snapshot(&self) -> TableInfoResponse {
        TableInfoResponse {
            table_id: self.table_id.clone(),
            status: self.status,
            format: self.format.clone(),
            host_engine: self.host_capabilities.engine_name.clone(),
            num_seats: u8::try_from(self.decks.len()).unwrap_or(0),
            connected_seats: self.players.keys().copied().collect(),
            spectator_count: self.spectators.len(),
            turn: self.current_turn,
            winners: self.winners.clone(),
            classification: self.classification.clone(),
        }
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}
