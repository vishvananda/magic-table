#![forbid(clippy::wildcard_enum_match_arm)]

//! HTTP control plane (`/healthz`, `/v1/tables`, `/v1/tables/{id}`) and
//! WebSocket endpoint (`/v1/tables/{id}/ws`).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use magic_table_proto::messages::CardValidationEntry;
use magic_table_proto::{
    BotCapabilities, ClientToServerMessage, CombatDamageMode, DeckDisclosure, DeckSpec,
    HostCapabilities, HostToRunnerMessage, ManaMode, PROTOCOL_MINOR, PROTOCOL_VERSION,
    RejectionReasonCode, RunnerToHostMessage, SeatId, SeatRole, ServerToClientMessage, TableStatus,
    TerminalClassification, TimeControl,
};
use magic_table_transport::{MAX_BOT_FRAME_BYTES, MAX_HOST_FRAME_BYTES};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::{RwLock, Semaphore, mpsc, oneshot};

use crate::config::ServerConfig;
use crate::table::{TableCommand, TableHandle, TableInit, spawn_table_actor};

/// Shared application state injected into Axum handlers.
#[derive(Clone)]
pub struct AppState {
    /// Server configuration.
    pub config: Arc<ServerConfig>,
    /// Probed host capabilities for `/healthz` and `hello_ack`.
    pub host_capabilities: HostCapabilities,
    /// Shared semaphore bounding concurrent blocking Host steps.
    pub host_semaphore: Arc<Semaphore>,
    /// Active and completed tables keyed by `table_id`.
    pub tables: Arc<RwLock<BTreeMap<String, TableHandle>>>,
    /// Monotonic counter for unique table IDs and token derivation.
    pub counter: Arc<AtomicU64>,
    /// Per-process secret salt mixed into auth tokens.
    pub token_salt: u64,
}

/// Response returned by `GET /healthz`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthResponse {
    /// Always `"ok"`.
    pub status: String,
    /// Supported protocol string (`"magic-table/v1"`).
    pub protocol: String,
    /// Hosted rules engine name.
    pub host_engine: String,
}

/// Request payload for `POST /v1/tables`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateTableRequest {
    /// Format identifier (default `"freeform"`).
    #[serde(default = "default_format")]
    pub format: String,
    /// Decklist disclosure policy (default `Open`).
    #[serde(default = "default_disclosure")]
    pub deck_disclosure: DeckDisclosure,
    /// Mana payment mode (default `EngineAutopay`).
    #[serde(default)]
    pub mana_mode: ManaMode,
    /// Combat damage mode (default `Manual`).
    #[serde(default)]
    pub combat_damage_mode: CombatDamageMode,
    /// Starting life total (default `20`).
    #[serde(default = "default_starting_life")]
    pub starting_life: i32,
    /// Optional deterministic match seed.
    #[serde(default)]
    pub match_seed: Option<u64>,
    /// Chess clock and reconnect grace config.
    #[serde(default = "default_online_time_control")]
    pub time_control: TimeControl,
    /// Per-seat decks (`0..N`, `N >= 2`).
    pub decks: Vec<DeckSpec>,
}

fn default_format() -> String {
    "freeform".to_owned()
}

const fn default_disclosure() -> DeckDisclosure {
    DeckDisclosure::Open
}

const fn default_starting_life() -> i32 {
    20
}

const fn default_online_time_control() -> TimeControl {
    TimeControl {
        bank_ms: 120_000,
        increment_ms: 1_000,
        max_decision_ms: 15_000,
        network_grace_ms: 250,
        reconnect_grace_ms: 15_000,
    }
}

/// Per-seat credential issued by `POST /v1/tables`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeatCredential {
    /// Assigned seat index.
    pub seat: SeatId,
    /// Opaque secret token authenticating this seat over WebSocket.
    pub seat_token: String,
}

/// Response returned by `POST /v1/tables`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateTableResponse {
    /// Unique table identifier.
    pub table_id: String,
    /// Relative WebSocket path (`/v1/tables/{id}/ws`).
    pub ws_path: String,
    /// Per-seat auth credentials.
    pub seats: Vec<SeatCredential>,
    /// Read-only spectator auth token.
    pub spectator_token: String,
}

/// Public table status returned by `GET /v1/tables/{id}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableInfoResponse {
    /// Table identifier.
    pub table_id: String,
    /// Lifecycle status.
    pub status: TableStatus,
    /// Format identifier.
    pub format: String,
    /// Host engine name.
    pub host_engine: String,
    /// Total seats.
    pub num_seats: u8,
    /// Currently connected player seats.
    pub connected_seats: Vec<SeatId>,
    /// Currently connected spectators.
    pub spectator_count: usize,
    /// Current turn counter.
    pub turn: u32,
    /// Winning seats once finished.
    pub winners: Vec<SeatId>,
    /// Terminal classification once finished.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub classification: Option<TerminalClassification>,
}

/// Builds the Axum HTTP + WebSocket router for `table-server`.
pub fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/v1/tables", post(create_table))
        .route("/v1/tables/{id}", get(get_table))
        .route("/v1/tables/{id}/ws", get(table_ws))
        .with_state(state)
}

async fn healthz(State(state): State<AppState>) -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok".to_owned(),
        protocol: PROTOCOL_VERSION.to_owned(),
        host_engine: state.host_capabilities.engine_name.clone(),
    })
}

async fn create_table(
    State(state): State<AppState>,
    Json(req): Json<CreateTableRequest>,
) -> Response {
    let num_seats = match u8::try_from(req.decks.len()) {
        Ok(n)
            if n >= state.host_capabilities.min_seats && n <= state.host_capabilities.max_seats =>
        {
            n
        }
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": format!(
                        "seat count {} outside host range {}..={}",
                        req.decks.len(),
                        state.host_capabilities.min_seats,
                        state.host_capabilities.max_seats
                    )
                })),
            )
                .into_response();
        }
    };

    let seq = state.counter.fetch_add(1, Ordering::Relaxed) + 1;
    let table_id = format!("tbl-{seq:06}");
    let match_seed = req.match_seed.unwrap_or_else(|| {
        magic_table_runner::splitmix64(state.token_salt ^ seq.wrapping_mul(0x9e37_79b9_7f4a_7c15))
    });

    // Spawn/create isolated Host and run `hello` + `validate_deck` preflight on blocking pool.
    let backend = state.config.host_backend.clone();
    let format_clone = req.format.clone();
    let decks_clone = req.decks.clone();
    let table_id_clone = table_id.clone();
    let Ok(permit) = state.host_semaphore.clone().acquire_owned().await else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({ "error": "host pool unavailable" })),
        )
            .into_response();
    };

    let init_res = tokio::task::spawn_blocking(move || {
        let mut host = backend.create_host().map_err(|e| e.to_string())?;
        let hello_reply = host
            .request(RunnerToHostMessage::Hello {
                protocol: PROTOCOL_VERSION.to_owned(),
                minor: PROTOCOL_MINOR,
            })
            .map_err(|e| e.to_string())?;
        let host_caps = match hello_reply {
            HostToRunnerMessage::HelloHostAck { capabilities, .. } => capabilities,
            other @ (HostToRunnerMessage::ValidateDeckResult { .. }
            | HostToRunnerMessage::StepResult { .. }
            | HostToRunnerMessage::StepRejected { .. }
            | HostToRunnerMessage::GameClosed { .. }) => {
                return Err(format!("unexpected host hello reply: {other:?}"));
            }
        };

        let mut invalid_cards: Vec<(SeatId, Vec<CardValidationEntry>)> = Vec::new();
        for (idx, deck) in decks_clone.iter().enumerate() {
            let seat = SeatId(u8::try_from(idx).unwrap_or(0));
            let val = host
                .request(RunnerToHostMessage::ValidateDeck {
                    request_id: format!("val-{table_id_clone}-s{}", seat.0),
                    format: format_clone.clone(),
                    deck: deck.clone(),
                })
                .map_err(|e| e.to_string())?;
            match val {
                HostToRunnerMessage::ValidateDeckResult {
                    valid,
                    card_statuses,
                    ..
                } => {
                    if !valid {
                        invalid_cards.push((seat, card_statuses));
                    }
                }
                other @ (HostToRunnerMessage::HelloHostAck { .. }
                | HostToRunnerMessage::StepResult { .. }
                | HostToRunnerMessage::StepRejected { .. }
                | HostToRunnerMessage::GameClosed { .. }) => {
                    return Err(format!("unexpected validate_deck reply: {other:?}"));
                }
            }
        }
        Ok((host, host_caps, invalid_cards))
    })
    .await;
    drop(permit);

    let (host, host_caps, invalid_cards) = match init_res {
        Ok(Ok(tuple)) => tuple,
        Ok(Err(detail)) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": detail })),
            )
                .into_response();
        }
        Err(join_err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("host init panicked: {join_err}") })),
            )
                .into_response();
        }
    };

    if !invalid_cards.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "deck validation failed",
                "invalid_seats": invalid_cards,
            })),
        )
            .into_response();
    }

    let mut seat_tokens = BTreeMap::new();
    let mut seats = Vec::with_capacity(usize::from(num_seats));
    for idx in 0..num_seats {
        let seat = SeatId(idx);
        let token = derive_token(state.token_salt, &table_id, &format!("seat:{idx}"));
        seat_tokens.insert(seat, token.clone());
        seats.push(SeatCredential {
            seat,
            seat_token: token,
        });
    }
    let spectator_token = derive_token(state.token_salt, &table_id, "spectator");

    let handle = spawn_table_actor(TableInit {
        table_id: table_id.clone(),
        format: req.format,
        match_seed,
        starting_life: req.starting_life,
        deck_disclosure: req.deck_disclosure,
        mana_mode: req.mana_mode,
        combat_damage_mode: req.combat_damage_mode,
        time_control: req.time_control,
        decks: req.decks,
        seat_tokens,
        spectator_token: spectator_token.clone(),
        host,
        host_capabilities: host_caps,
        host_semaphore: Arc::clone(&state.host_semaphore),
        catchup_max_events: state.config.catchup_max_events,
        catchup_max_bytes: state.config.catchup_max_bytes,
        max_retries_per_decision: state.config.max_retries_per_decision,
    });

    state.tables.write().await.insert(table_id.clone(), handle);

    let ws_path = format!("/v1/tables/{table_id}/ws");
    (
        StatusCode::CREATED,
        Json(CreateTableResponse {
            table_id,
            ws_path,
            seats,
            spectator_token,
        }),
    )
        .into_response()
}

async fn get_table(State(state): State<AppState>, Path(table_id): Path<String>) -> Response {
    let handle = state.tables.read().await.get(&table_id).cloned();
    let Some(handle) = handle else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "table not found" })),
        )
            .into_response();
    };
    let (tx, rx) = oneshot::channel();
    if handle
        .send(TableCommand::GetInfo { reply: tx })
        .await
        .is_err()
    {
        return (
            StatusCode::GONE,
            Json(serde_json::json!({ "error": "table closed" })),
        )
            .into_response();
    }
    match rx.await {
        Ok(info) => (StatusCode::OK, Json(info)).into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": "table actor dropped reply" })),
        )
            .into_response(),
    }
}

async fn table_ws(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    Path(table_id): Path<String>,
) -> Response {
    let handle = state.tables.read().await.get(&table_id).cloned();
    let Some(handle) = handle else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "table not found" })),
        )
            .into_response();
    };

    ws.max_frame_size(MAX_BOT_FRAME_BYTES)
        .max_message_size(MAX_BOT_FRAME_BYTES)
        .on_upgrade(move |socket| handle_ws_session(socket, state, table_id, handle))
}

#[derive(Clone, Copy)]
enum BoundIdentity {
    Unbound,
    Player { seat: SeatId, conn_id: u64 },
    Spectator { conn_id: u64 },
}

async fn handle_ws_session(
    socket: WebSocket,
    state: AppState,
    table_id: String,
    table: TableHandle,
) {
    let (mut ws_sink, mut ws_stream) = socket.split();
    let mut outbound_rx: Option<mpsc::Receiver<ServerToClientMessage>> = None;
    let mut identity = BoundIdentity::Unbound;
    let mut hello_caps: Option<BotCapabilities> = None;
    let mut ping_interval = tokio::time::interval(state.config.ws_ping_interval);
    ping_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // Consume initial immediate tick.
    let _ = ping_interval.tick().await;

    loop {
        tokio::select! {
            biased;
            maybe_out = async {
                match outbound_rx.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                let Some(msg) = maybe_out else {
                    break;
                };
                if send_ws_json(&mut ws_sink, &msg).await.is_err() {
                    break;
                }
                if matches!(msg, ServerToClientMessage::GameOver { .. }) {
                    let _ = ws_sink.close().await;
                    break;
                }
            }
            _ = ping_interval.tick() => {
                if ws_sink.send(Message::Ping(Vec::new().into())).await.is_err() {
                    break;
                }
            }
            maybe_in = ws_stream.next() => {
                let Some(Ok(frame)) = maybe_in else {
                    break;
                };
                match frame {
                    Message::Text(text) => {
                        if text.len() > MAX_BOT_FRAME_BYTES {
                            let _ = send_ws_json(
                                &mut ws_sink,
                                &ServerToClientMessage::ProtocolError {
                                    reason_code: RejectionReasonCode::InvalidFrame,
                                    detail: format!(
                                        "inbound frame ({} bytes) exceeds limit ({MAX_BOT_FRAME_BYTES})",
                                        text.len()
                                    ),
                                },
                            )
                            .await;
                            let _ = ws_sink.close().await;
                            break;
                        }
                        let parsed: ClientToServerMessage = match serde_json::from_str(text.as_str()) {
                            Ok(msg) => msg,
                            Err(err) => {
                                let _ = send_ws_json(
                                    &mut ws_sink,
                                    &ServerToClientMessage::ProtocolError {
                                        reason_code: RejectionReasonCode::InvalidFrame,
                                        detail: format!("invalid JSON message: {err}"),
                                    },
                                )
                                .await;
                                let _ = ws_sink.close().await;
                                break;
                            }
                        };

                        let keep_going = dispatch_ws_message(
                            parsed,
                            &state,
                            &table_id,
                            &table,
                            &mut ws_sink,
                            &mut hello_caps,
                            &mut identity,
                            &mut outbound_rx,
                        )
                        .await;
                        if !keep_going {
                            let _ = ws_sink.close().await;
                            break;
                        }
                    }
                    Message::Binary(_) => {
                        let _ = send_ws_json(
                            &mut ws_sink,
                            &ServerToClientMessage::ProtocolError {
                                reason_code: RejectionReasonCode::InvalidFrame,
                                detail: "binary WebSocket frames are not supported".to_owned(),
                            },
                        )
                        .await;
                        let _ = ws_sink.close().await;
                        break;
                    }
                    Message::Ping(_) | Message::Pong(_) => {}
                    Message::Close(_) => break,
                }
            }
        }
    }

    match identity {
        BoundIdentity::Unbound => {}
        BoundIdentity::Player { seat, conn_id } => {
            let _ = table
                .send(TableCommand::PlayerDisconnected { seat, conn_id })
                .await;
        }
        BoundIdentity::Spectator { conn_id } => {
            let _ = table
                .send(TableCommand::SpectatorDisconnected { conn_id })
                .await;
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "ws session message dispatcher threads per-connection state cleanly"
)]
async fn dispatch_ws_message(
    msg: ClientToServerMessage,
    state: &AppState,
    expected_table_id: &str,
    table: &TableHandle,
    ws_sink: &mut futures_util::stream::SplitSink<WebSocket, Message>,
    hello_caps: &mut Option<BotCapabilities>,
    identity: &mut BoundIdentity,
    outbound_rx: &mut Option<mpsc::Receiver<ServerToClientMessage>>,
) -> bool {
    match msg {
        ClientToServerMessage::Hello {
            protocol,
            minor: _,
            capabilities,
        } => {
            if protocol != PROTOCOL_VERSION {
                let _ = send_ws_json(
                    ws_sink,
                    &ServerToClientMessage::ProtocolError {
                        reason_code: RejectionReasonCode::InvalidFrame,
                        detail: format!("unsupported protocol '{protocol}'"),
                    },
                )
                .await;
                return false;
            }
            *hello_caps = Some(capabilities);
            send_ws_json(
                ws_sink,
                &ServerToClientMessage::HelloAck {
                    protocol: PROTOCOL_VERSION.to_owned(),
                    minor: PROTOCOL_MINOR,
                    host_capabilities: state.host_capabilities.clone(),
                },
            )
            .await
            .is_ok()
        }
        ClientToServerMessage::JoinTable {
            table_id,
            seat_token,
            role,
            preferred_observation_mode,
        } => {
            if table_id != expected_table_id {
                let _ = send_ws_json(
                    ws_sink,
                    &ServerToClientMessage::ProtocolError {
                        reason_code: RejectionReasonCode::UnauthorizedSeat,
                        detail: format!("table_id mismatch: '{table_id}' != '{expected_table_id}'"),
                    },
                )
                .await;
                return false;
            }
            match role {
                SeatRole::Player => {
                    let Some(caps) = hello_caps.clone() else {
                        let _ = send_ws_json(
                            ws_sink,
                            &ServerToClientMessage::ProtocolError {
                                reason_code: RejectionReasonCode::InvalidFrame,
                                detail: "must send hello before join_table".to_owned(),
                            },
                        )
                        .await;
                        return false;
                    };
                    let (out_tx, out_rx) = mpsc::channel(256);
                    let (reply_tx, reply_rx) = oneshot::channel();
                    if table
                        .send(TableCommand::JoinPlayer {
                            seat_token,
                            bot_capabilities: caps,
                            preferred_observation_mode,
                            outbound: out_tx,
                            reply: reply_tx,
                        })
                        .await
                        .is_err()
                    {
                        return false;
                    }
                    match reply_rx.await {
                        Ok(Ok((seat, conn_id))) => {
                            *identity = BoundIdentity::Player { seat, conn_id };
                            *outbound_rx = Some(out_rx);
                            true
                        }
                        Ok(Err((reason_code, detail))) => {
                            let _ = send_ws_json(
                                ws_sink,
                                &ServerToClientMessage::ProtocolError {
                                    reason_code,
                                    detail,
                                },
                            )
                            .await;
                            false
                        }
                        Err(_) => false,
                    }
                }
                SeatRole::Spectator => {
                    let (out_tx, out_rx) = mpsc::channel(state.config.spectator_queue_cap.max(1));
                    let (reply_tx, reply_rx) = oneshot::channel();
                    if table
                        .send(TableCommand::JoinSpectator {
                            spectator_token: seat_token,
                            outbound: out_tx,
                            reply: reply_tx,
                        })
                        .await
                        .is_err()
                    {
                        return false;
                    }
                    match reply_rx.await {
                        Ok(Ok(conn_id)) => {
                            *identity = BoundIdentity::Spectator { conn_id };
                            *outbound_rx = Some(out_rx);
                            true
                        }
                        Ok(Err((reason_code, detail))) => {
                            let _ = send_ws_json(
                                ws_sink,
                                &ServerToClientMessage::ProtocolError {
                                    reason_code,
                                    detail,
                                },
                            )
                            .await;
                            false
                        }
                        Err(_) => false,
                    }
                }
            }
        }
        ClientToServerMessage::ResumeTable {
            table_id,
            seat_token,
            last_seq,
            last_digest,
        } => {
            if table_id != expected_table_id {
                let _ = send_ws_json(
                    ws_sink,
                    &ServerToClientMessage::ProtocolError {
                        reason_code: RejectionReasonCode::UnauthorizedSeat,
                        detail: format!("table_id mismatch: '{table_id}' != '{expected_table_id}'"),
                    },
                )
                .await;
                return false;
            }
            let (out_tx, out_rx) = mpsc::channel(256);
            let (reply_tx, reply_rx) = oneshot::channel();
            if table
                .send(TableCommand::ResumePlayer {
                    seat_token,
                    last_seq,
                    last_digest,
                    outbound: out_tx,
                    reply: reply_tx,
                })
                .await
                .is_err()
            {
                return false;
            }
            match reply_rx.await {
                Ok(Ok((seat, conn_id))) => {
                    *identity = BoundIdentity::Player { seat, conn_id };
                    *outbound_rx = Some(out_rx);
                    true
                }
                Ok(Err((reason_code, detail))) => {
                    let _ = send_ws_json(
                        ws_sink,
                        &ServerToClientMessage::ProtocolError {
                            reason_code,
                            detail,
                        },
                    )
                    .await;
                    false
                }
                Err(_) => false,
            }
        }
        ClientToServerMessage::Answer { game_id, answer } => match *identity {
            BoundIdentity::Player { seat, conn_id } => table
                .send(TableCommand::PlayerAnswer {
                    seat,
                    conn_id,
                    game_id,
                    answer,
                })
                .await
                .is_ok(),
            BoundIdentity::Unbound | BoundIdentity::Spectator { .. } => {
                let _ = send_ws_json(
                    ws_sink,
                    &ServerToClientMessage::ProtocolError {
                        reason_code: RejectionReasonCode::UnauthorizedSeat,
                        detail: "only authenticated player seats may submit answers".to_owned(),
                    },
                )
                .await;
                false
            }
        },
        ClientToServerMessage::RequestResync { game_id: _ } => match *identity {
            BoundIdentity::Player { seat, conn_id } => table
                .send(TableCommand::RequestResync {
                    seat: Some(seat),
                    conn_id,
                })
                .await
                .is_ok(),
            BoundIdentity::Spectator { conn_id } => table
                .send(TableCommand::RequestResync {
                    seat: None,
                    conn_id,
                })
                .await
                .is_ok(),
            BoundIdentity::Unbound => true,
        },
        ClientToServerMessage::Ping { nonce } => {
            send_ws_json(ws_sink, &ServerToClientMessage::Pong { nonce })
                .await
                .is_ok()
        }
    }
}

async fn send_ws_json(
    ws_sink: &mut futures_util::stream::SplitSink<WebSocket, Message>,
    msg: &ServerToClientMessage,
) -> Result<(), ()> {
    let text = serde_json::to_string(msg).map_err(|_| ())?;
    if text.len() > MAX_HOST_FRAME_BYTES {
        return Err(());
    }
    ws_sink
        .send(Message::Text(text.into()))
        .await
        .map_err(|_| ())
}

fn derive_token(salt: u64, table_id: &str, role: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut hasher = Sha256::new();
    hasher.update(b"magic-table/v1/token\0");
    hasher.update(salt.to_le_bytes());
    hasher.update(table_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(role.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(4 + 32);
    out.push_str("tok_");
    for &byte in &digest[..16] {
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    out
}
