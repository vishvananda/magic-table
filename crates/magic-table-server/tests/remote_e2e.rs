#![forbid(clippy::wildcard_enum_match_arm)]

use std::net::SocketAddr;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use magic_table_botkit::{BotClient, BotHandler, ChooseContext, FirstLegalBot, RemoteJoinConfig};
use magic_table_proto::{
    BotCapabilities, BotTier, ClientToServerMessage, CombatDamageMode, DecisionAnswer,
    DeckDisclosure, ManaMode, ObservationMode, PROTOCOL_MINOR, PROTOCOL_VERSION, RedactedEvent,
    RejectionReasonCode, SeatId, SeatObservation, SeatRole, ServerToClientMessage, StreamCursor,
    TableStatus, TerminalClassification, TerminalReason, TimeControl,
};
use magic_table_runner::{sample_deck_blue_red, sample_deck_commander, sample_deck_red_aggro};
use magic_table_server::{
    CreateTableRequest, CreateTableResponse, HealthResponse, ServerConfig, TableInfoResponse,
    TableServer,
};
use magic_table_transport::{
    AsyncTransport, MAX_BOT_FRAME_BYTES, WebSocketConfig, WebSocketTransport,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;

async fn http_json(
    addr: SocketAddr,
    method: &str,
    path: &str,
    body: Option<&str>,
) -> (u16, String) {
    let mut stream = TcpStream::connect(addr).await.expect("connect tcp");
    let body_bytes = body.unwrap_or("");
    let req = if body.is_some() {
        format!(
            "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body_bytes}",
            body_bytes.len()
        )
    } else {
        format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n")
    };
    stream.write_all(req.as_bytes()).await.expect("write req");
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.expect("read resp");
    let text = String::from_utf8(raw).expect("utf8 http response");
    let (head, resp_body) = text.split_once("\r\n\r\n").expect("http header/body split");
    let status_line = head.lines().next().expect("status line");
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .expect("status code")
        .parse()
        .expect("parse status");
    (status, resp_body.to_owned())
}

fn test_create_req(starting_life: i32, reconnect_grace_ms: u64) -> CreateTableRequest {
    CreateTableRequest {
        format: "freeform".to_owned(),
        deck_disclosure: DeckDisclosure::Open,
        mana_mode: ManaMode::EngineAutopay,
        combat_damage_mode: CombatDamageMode::Manual,
        starting_life,
        match_seed: Some(777),
        time_control: TimeControl {
            bank_ms: 60_000,
            increment_ms: 500,
            max_decision_ms: 10_000,
            network_grace_ms: 100,
            reconnect_grace_ms,
        },
        decks: vec![sample_deck_red_aggro(), sample_deck_blue_red()],
    }
}

struct SpectatorChecker {
    saw_no_private_hands: Arc<AtomicBool>,
}

impl BotHandler for SpectatorChecker {
    fn capabilities(&self) -> BotCapabilities {
        BotCapabilities {
            bot_name: "spectator".to_owned(),
            engine_family: "test".to_owned(),
            bot_tier: BotTier::Tier0RedactedPolicy,
            requires_open_decklist: false,
            max_seats: 8,
            preferred_mana_mode: ManaMode::EngineAutopay,
        }
    }

    fn choose(&mut self, _ctx: &ChooseContext<'_>) -> DecisionAnswer {
        unreachable!("spectator must never receive choose prompts")
    }

    fn on_observe_update(
        &mut self,
        cursor: &StreamCursor,
        _events: &[RedactedEvent],
        observation: Option<&SeatObservation>,
    ) {
        assert_eq!(cursor.viewer, None, "spectator stream viewer must be None");
        if let Some(obs) = observation {
            for player in &obs.players {
                assert!(
                    player.hand.is_none(),
                    "spectator MUST never see private hands"
                );
            }
            self.saw_no_private_hands.store(true, Ordering::SeqCst);
        }
    }
}

#[tokio::test]
async fn remote_websocket_end_to_end_match_with_two_bots_and_spectator() {
    let server = TableServer::start(ServerConfig::localhost_mock())
        .await
        .expect("start server");
    let addr = server.local_addr();

    // 1. Verify GET /healthz
    let (status, body) = http_json(addr, "GET", "/healthz", None).await;
    assert_eq!(status, 200);
    let health: HealthResponse = serde_json::from_str(&body).expect("parse healthz");
    assert_eq!(health.status, "ok");
    assert_eq!(health.protocol, PROTOCOL_VERSION);

    // 2. Create table via POST /v1/tables
    let create_req = test_create_req(10, 15_000);
    let (status, body) = http_json(
        addr,
        "POST",
        "/v1/tables",
        Some(&serde_json::to_string(&create_req).expect("serialize req")),
    )
    .await;
    assert_eq!(status, 201, "create table response: {body}");
    let created: CreateTableResponse = serde_json::from_str(&body).expect("parse created");
    assert_eq!(created.seats.len(), 2);

    // 3. Inspect table via GET /v1/tables/{id}
    let (status, body) = http_json(
        addr,
        "GET",
        &format!("/v1/tables/{}", created.table_id),
        None,
    )
    .await;
    assert_eq!(status, 200);
    let info: TableInfoResponse = serde_json::from_str(&body).expect("parse info");
    assert_eq!(info.status, TableStatus::WaitingForPlayers);

    // 4. Connect spectator + 2 remote BotClient instances over WebSocket.
    let ws_url = server.ws_url(&created.table_id);
    let spec_checked = Arc::new(AtomicBool::new(false));
    let spec_url = ws_url.clone();
    let spec_table = created.table_id.clone();
    let spec_token = created.spectator_token.clone();
    let spec_flag = Arc::clone(&spec_checked);
    let spec_task = tokio::spawn(async move {
        let mut spec_client = BotClient::new(SpectatorChecker {
            saw_no_private_hands: spec_flag,
        });
        let over = spec_client
            .connect_and_run(
                &spec_url,
                RemoteJoinConfig {
                    table_id: spec_table,
                    seat_token: spec_token,
                    role: SeatRole::Spectator,
                    preferred_observation_mode: ObservationMode::FullEveryDecision,
                },
            )
            .await
            .expect("spectator run");
        (over, spec_client.observe_updates_received())
    });

    // Give spectator a moment to connect before players start match so it receives turn 0 too.
    tokio::time::sleep(Duration::from_millis(40)).await;

    let b0_url = ws_url.clone();
    let b0_table = created.table_id.clone();
    let b0_token = created.seats[0].seat_token.clone();
    let bot0_task = tokio::spawn(async move {
        let mut client = BotClient::new(FirstLegalBot::new("ws-bot-0"));
        client
            .connect_and_run(
                &b0_url,
                RemoteJoinConfig {
                    table_id: b0_table,
                    seat_token: b0_token,
                    role: SeatRole::Player,
                    preferred_observation_mode: ObservationMode::FullEveryDecision,
                },
            )
            .await
            .expect("bot 0 match")
    });

    let b1_url = ws_url.clone();
    let b1_table = created.table_id.clone();
    let b1_token = created.seats[1].seat_token.clone();
    let bot1_task = tokio::spawn(async move {
        let mut client = BotClient::new(FirstLegalBot::new("ws-bot-1"));
        client
            .connect_and_run(
                &b1_url,
                RemoteJoinConfig {
                    table_id: b1_table,
                    seat_token: b1_token,
                    role: SeatRole::Player,
                    preferred_observation_mode: ObservationMode::FullEveryDecision,
                },
            )
            .await
            .expect("bot 1 match")
    });

    let over0 = bot0_task.await.expect("join bot0").expect("bot0 game over");
    let over1 = bot1_task.await.expect("join bot1").expect("bot1 game over");
    let (spec_over, spec_updates) = spec_task.await.expect("join spectator");
    let spec_over = spec_over.expect("spectator game over");

    assert_eq!(over0.winners.len(), 1);
    assert_eq!(over0.winners, over1.winners);
    assert_eq!(over0.winners, spec_over.winners);
    assert_eq!(
        over0.classification,
        TerminalClassification::Gameplay {
            reason: TerminalReason::RulesOutcome
        }
    );
    assert!(spec_updates >= 2, "spectator must receive live updates");
    assert!(spec_checked.load(Ordering::SeqCst));

    // Verify table status transitioned to Finished.
    let (status, body) = http_json(
        addr,
        "GET",
        &format!("/v1/tables/{}", created.table_id),
        None,
    )
    .await;
    assert_eq!(status, 200);
    let final_info: TableInfoResponse = serde_json::from_str(&body).expect("parse final info");
    assert_eq!(final_info.status, TableStatus::Finished);
    assert_eq!(final_info.winners, over0.winners);

    server.shutdown().await;
}

#[tokio::test]
async fn remote_disconnect_and_stream_cursor_reconnect_completes_losslessly() {
    let server = TableServer::start(ServerConfig::localhost_mock())
        .await
        .expect("start server");
    let addr = server.local_addr();
    let create_req = test_create_req(12, 10_000);
    let (status, body) = http_json(
        addr,
        "POST",
        "/v1/tables",
        Some(&serde_json::to_string(&create_req).expect("serialize")),
    )
    .await;
    assert_eq!(status, 201);
    let created: CreateTableResponse = serde_json::from_str(&body).expect("parse created");
    let ws_url = server.ws_url(&created.table_id);

    // Seat 1 runs uninterrupted.
    let b1_url = ws_url.clone();
    let b1_table = created.table_id.clone();
    let b1_token = created.seats[1].seat_token.clone();
    let bot1_task = tokio::spawn(async move {
        let mut client = BotClient::new(FirstLegalBot::new("ws-bot-1-steady"));
        client
            .connect_and_run(
                &b1_url,
                RemoteJoinConfig {
                    table_id: b1_table,
                    seat_token: b1_token,
                    role: SeatRole::Player,
                    preferred_observation_mode: ObservationMode::FullEveryDecision,
                },
            )
            .await
            .expect("bot 1 match")
    });

    // Seat 0 intentionally disconnects after 2 decisions, pauses briefly, then reconnects via resume_table!
    let mut bot0 = BotClient::new(FirstLegalBot::new("ws-bot-0-reconnect"));
    bot0.set_stop_after_decisions(Some(2));
    let first_leg = bot0
        .connect_and_run(
            &ws_url,
            RemoteJoinConfig {
                table_id: created.table_id.clone(),
                seat_token: created.seats[0].seat_token.clone(),
                role: SeatRole::Player,
                preferred_observation_mode: ObservationMode::FullEveryDecision,
            },
        )
        .await
        .expect("first leg before simulated disconnect");
    assert!(
        first_leg.is_none(),
        "bot 0 should stop mid-match before game over"
    );
    let cursor_at_drop = bot0
        .last_cursor()
        .cloned()
        .expect("bot 0 must have verified cursor before drop");

    // Simulate transient network outage while Seat 1 keeps playing on its turn!
    tokio::time::sleep(Duration::from_millis(80)).await;

    // Now resume from `cursor_at_drop` and verify seamless StreamCursor hash-chain catchup to GameOver!
    bot0.set_stop_after_decisions(None);
    let over0 = bot0
        .resume_and_run(&ws_url, &created.table_id, &created.seats[0].seat_token)
        .await
        .expect("resume_table must recover cleanly")
        .expect("game over after resume");
    let over1 = bot1_task.await.expect("join bot1").expect("bot1 game over");

    assert_eq!(over0.winners, over1.winners);
    assert!(over0.cursor.seq > cursor_at_drop.seq);
    assert_eq!(
        over0.classification,
        TerminalClassification::Gameplay {
            reason: TerminalReason::RulesOutcome
        }
    );

    server.shutdown().await;
}

#[tokio::test]
async fn remote_rejects_bad_token_tampered_cursor_binary_and_oversized_frames() {
    let server = TableServer::start(ServerConfig::localhost_mock())
        .await
        .expect("start server");
    let addr = server.local_addr();
    let create_req = test_create_req(10, 10_000);
    let (_, body) = http_json(
        addr,
        "POST",
        "/v1/tables",
        Some(&serde_json::to_string(&create_req).expect("serialize")),
    )
    .await;
    let created: CreateTableResponse = serde_json::from_str(&body).expect("created");
    let ws_url = server.ws_url(&created.table_id);

    // 1. Invalid seat token -> ProtocolError(UnauthorizedSeat).
    {
        let mut ws = WebSocketTransport::connect(&ws_url, WebSocketConfig::bot_client())
            .await
            .expect("connect");
        ws.send_json(&ClientToServerMessage::Hello {
            protocol: PROTOCOL_VERSION.to_owned(),
            minor: PROTOCOL_MINOR,
            capabilities: FirstLegalBot::new("intruder").capabilities(),
        })
        .await
        .expect("hello");
        let _ack: ServerToClientMessage = ws.recv_json().await.expect("ack");
        ws.send_json(&ClientToServerMessage::JoinTable {
            table_id: created.table_id.clone(),
            seat_token: "tok_wrong_token".to_owned(),
            role: SeatRole::Player,
            preferred_observation_mode: ObservationMode::FullEveryDecision,
        })
        .await
        .expect("join");
        let reply: ServerToClientMessage = ws.recv_json().await.expect("error reply");
        assert!(matches!(
            reply,
            ServerToClientMessage::ProtocolError {
                reason_code: RejectionReasonCode::UnauthorizedSeat,
                ..
            }
        ));
    }

    // 2. Binary WebSocket frame -> ProtocolError(InvalidFrame).
    {
        let tcp = TcpStream::connect(addr).await.expect("tcp");
        let (mut raw_ws, _) = tokio_tungstenite::client_async(&ws_url, tcp)
            .await
            .expect("ws handshake");
        raw_ws
            .send(Message::binary(vec![0xde, 0xad, 0xbe, 0xef]))
            .await
            .expect("send binary");
        let frame = raw_ws.next().await.expect("reply frame").expect("ok frame");
        let Message::Text(text) = frame else {
            panic!("expected JSON ProtocolError text frame, got {frame:?}");
        };
        let msg: ServerToClientMessage = serde_json::from_str(text.as_str()).expect("parse err");
        assert!(matches!(
            msg,
            ServerToClientMessage::ProtocolError {
                reason_code: RejectionReasonCode::InvalidFrame,
                ..
            }
        ));
    }

    // 3. Oversized frame (> 64 KiB MAX_BOT_FRAME_BYTES) -> rejected/closed by server.
    {
        let tcp = TcpStream::connect(addr).await.expect("tcp");
        let (mut raw_ws, _) = tokio_tungstenite::client_async(&ws_url, tcp)
            .await
            .expect("ws handshake");
        let huge_payload = format!(
            "{{\"type\":\"request_resync\",\"game_id\":\"{}\"}}",
            "a".repeat(MAX_BOT_FRAME_BYTES + 1024)
        );
        let _ = raw_ws.send(Message::text(huge_payload)).await;
        // Server must close connection or return ProtocolError(InvalidFrame) without accepting it.
        match raw_ws.next().await {
            None | Some(Ok(Message::Close(_)) | Err(_)) => {}
            Some(Ok(Message::Text(text))) => {
                let msg: ServerToClientMessage =
                    serde_json::from_str(text.as_str()).expect("parse");
                assert!(matches!(
                    msg,
                    ServerToClientMessage::ProtocolError {
                        reason_code: RejectionReasonCode::InvalidFrame,
                        ..
                    }
                ));
            }
            other => panic!("unexpected server response to oversized frame: {other:?}"),
        }
    }

    // 4. Tampered StreamCursor digest on ResumeTable -> ProtocolError(CursorMismatch).
    {
        let b1_url = ws_url.clone();
        let b1_table = created.table_id.clone();
        let b1_token = created.seats[1].seat_token.clone();
        let _bot1_task = tokio::spawn(async move {
            let mut client = BotClient::new(FirstLegalBot::new("b1-tamper-test"));
            let _ = client
                .connect_and_run(
                    &b1_url,
                    RemoteJoinConfig {
                        table_id: b1_table,
                        seat_token: b1_token,
                        role: SeatRole::Player,
                        preferred_observation_mode: ObservationMode::FullEveryDecision,
                    },
                )
                .await;
        });

        let mut bot0 = BotClient::new(FirstLegalBot::new("b0-tamper-test"));
        bot0.set_stop_after_decisions(Some(1));
        let _ = bot0
            .connect_and_run(
                &ws_url,
                RemoteJoinConfig {
                    table_id: created.table_id.clone(),
                    seat_token: created.seats[0].seat_token.clone(),
                    role: SeatRole::Player,
                    preferred_observation_mode: ObservationMode::FullEveryDecision,
                },
            )
            .await
            .expect("join and drop after 1 decision");
        let seq = bot0.last_cursor().expect("cursor").seq;

        let mut ws = WebSocketTransport::connect(&ws_url, WebSocketConfig::bot_client())
            .await
            .expect("reconnect ws");
        ws.send_json(&ClientToServerMessage::Hello {
            protocol: PROTOCOL_VERSION.to_owned(),
            minor: PROTOCOL_MINOR,
            capabilities: FirstLegalBot::new("b0-tamper").capabilities(),
        })
        .await
        .expect("hello");
        let _ack: ServerToClientMessage = ws.recv_json().await.expect("ack");
        ws.send_json(&ClientToServerMessage::ResumeTable {
            table_id: created.table_id.clone(),
            seat_token: created.seats[0].seat_token.clone(),
            last_seq: seq,
            last_digest: "sha256:0000000000000000000000000000000000000000000000000000000000000000"
                .to_owned(),
        })
        .await
        .expect("send tampered resume");
        let reply: ServerToClientMessage = ws.recv_json().await.expect("cursor mismatch reply");
        assert!(matches!(
            reply,
            ServerToClientMessage::ProtocolError {
                reason_code: RejectionReasonCode::CursorMismatch,
                ..
            }
        ));
    }

    server.shutdown().await;
}

#[tokio::test]
async fn remote_disconnect_timeout_forfeits_absent_seat_and_slow_spectator_never_blocks_players() {
    let mut cfg = ServerConfig::localhost_mock();
    cfg.spectator_queue_cap = 2; // tiny bounded queue to test slow-consumer isolation
    let server = TableServer::start(cfg).await.expect("start server");
    let addr = server.local_addr();

    // Part A: Disconnect grace expiration forfeits absent seat cleanly.
    {
        let create_req = test_create_req(12, 200); // 200ms reconnect grace
        let (_, body) = http_json(
            addr,
            "POST",
            "/v1/tables",
            Some(&serde_json::to_string(&create_req).expect("serialize")),
        )
        .await;
        let created: CreateTableResponse = serde_json::from_str(&body).expect("created");
        let ws_url = server.ws_url(&created.table_id);

        let b1_url = ws_url.clone();
        let b1_table = created.table_id.clone();
        let b1_token = created.seats[1].seat_token.clone();
        let bot1_task = tokio::spawn(async move {
            let mut client = BotClient::new(FirstLegalBot::new("survivor"));
            client
                .connect_and_run(
                    &b1_url,
                    RemoteJoinConfig {
                        table_id: b1_table,
                        seat_token: b1_token,
                        role: SeatRole::Player,
                        preferred_observation_mode: ObservationMode::FullEveryDecision,
                    },
                )
                .await
                .expect("survivor run")
        });

        let mut dropper = BotClient::new(FirstLegalBot::new("dropper"));
        dropper.set_stop_after_decisions(Some(1));
        let _ = dropper
            .connect_and_run(
                &ws_url,
                RemoteJoinConfig {
                    table_id: created.table_id.clone(),
                    seat_token: created.seats[0].seat_token.clone(),
                    role: SeatRole::Player,
                    preferred_observation_mode: ObservationMode::FullEveryDecision,
                },
            )
            .await
            .expect("dropper first decision");
        // Do NOT reconnect; wait for reconnect_grace_ms to expire -> Seat 1 wins by disconnect_timeout!
        let over1 = bot1_task
            .await
            .expect("join survivor")
            .expect("game over on disconnect forfeit");
        assert_eq!(over1.winners, vec![SeatId(1)]);
        assert_eq!(
            over1.classification,
            TerminalClassification::TechnicalForfeit {
                offending_seat: SeatId(0),
                cause: "disconnect_timeout".to_owned(),
            }
        );
    }

    // Part B: Stalled spectator with queue cap = 2 never blocks active players.
    {
        let create_req = test_create_req(10, 5_000);
        let (_, body) = http_json(
            addr,
            "POST",
            "/v1/tables",
            Some(&serde_json::to_string(&create_req).expect("serialize")),
        )
        .await;
        let created: CreateTableResponse = serde_json::from_str(&body).expect("created");
        let ws_url = server.ws_url(&created.table_id);

        // Connect a spectator and deliberately stop reading from its socket.
        let mut stalled_spec = WebSocketTransport::connect(&ws_url, WebSocketConfig::bot_client())
            .await
            .expect("spec connect");
        stalled_spec
            .send_json(&ClientToServerMessage::Hello {
                protocol: PROTOCOL_VERSION.to_owned(),
                minor: PROTOCOL_MINOR,
                capabilities: FirstLegalBot::new("stalled-spec").capabilities(),
            })
            .await
            .expect("hello");
        let _ack: ServerToClientMessage = stalled_spec.recv_json().await.expect("ack");
        stalled_spec
            .send_json(&ClientToServerMessage::JoinTable {
                table_id: created.table_id.clone(),
                seat_token: created.spectator_token.clone(),
                role: SeatRole::Spectator,
                preferred_observation_mode: ObservationMode::FullEveryDecision,
            })
            .await
            .expect("spec join");
        let _joined: ServerToClientMessage = stalled_spec.recv_json().await.expect("spec joined");
        // Keep `stalled_spec` alive without reading another byte while both players finish quickly!

        let b0_url = ws_url.clone();
        let b0_table = created.table_id.clone();
        let b0_token = created.seats[0].seat_token.clone();
        let t0 = tokio::spawn(async move {
            let mut client = BotClient::new(FirstLegalBot::new("fast-0"));
            client
                .connect_and_run(
                    &b0_url,
                    RemoteJoinConfig {
                        table_id: b0_table,
                        seat_token: b0_token,
                        role: SeatRole::Player,
                        preferred_observation_mode: ObservationMode::FullEveryDecision,
                    },
                )
                .await
                .expect("fast-0")
        });

        let b1_url = ws_url.clone();
        let b1_table = created.table_id.clone();
        let b1_token = created.seats[1].seat_token.clone();
        let t1 = tokio::spawn(async move {
            let mut client = BotClient::new(FirstLegalBot::new("fast-1"));
            client
                .connect_and_run(
                    &b1_url,
                    RemoteJoinConfig {
                        table_id: b1_table,
                        seat_token: b1_token,
                        role: SeatRole::Player,
                        preferred_observation_mode: ObservationMode::FullEveryDecision,
                    },
                )
                .await
                .expect("fast-1")
        });

        let (o0, o1) = tokio::time::timeout(Duration::from_secs(5), async {
            (t0.await.expect("t0"), t1.await.expect("t1"))
        })
        .await
        .expect("active players must complete quickly even with a stalled spectator");
        assert_eq!(o0.expect("o0").winners, o1.expect("o1").winners);
        drop(stalled_spec);
    }

    server.shutdown().await;
}

#[tokio::test]
async fn remote_ring_eviction_falls_back_to_full_resync_and_invalid_deck_returns_400() {
    let mut cfg = ServerConfig::localhost_mock();
    cfg.catchup_max_events = 2; // force eviction during transient disconnect
    let server = TableServer::start(cfg).await.expect("start server");
    let addr = server.local_addr();

    // 1. Invalid deck rejected with 400 Bad Request by POST /v1/tables.
    let mut bad_req = test_create_req(10, 5_000);
    bad_req.decks[0] = magic_table_proto::DeckSpec {
        main: vec![magic_table_proto::DeckCardEntry {
            card: magic_table_proto::CardRef::normal("Nonexistent Spell Card", None),
            count: 20,
        }],
        sideboard: Vec::new(),
        commanders: Vec::new(),
        companion: None,
    };
    let (status, _) = http_json(
        addr,
        "POST",
        "/v1/tables",
        Some(&serde_json::to_string(&bad_req).expect("serialize bad req")),
    )
    .await;
    assert_eq!(status, 400);

    // 2. Ring eviction triggers FullResync snapshot on resume_table and completes cleanly.
    let req = test_create_req(12, 10_000);
    let (status, body) = http_json(
        addr,
        "POST",
        "/v1/tables",
        Some(&serde_json::to_string(&req).expect("serialize req")),
    )
    .await;
    assert_eq!(status, 201);
    let created: CreateTableResponse = serde_json::from_str(&body).expect("created");
    let ws_url = server.ws_url(&created.table_id);

    let b1_url = ws_url.clone();
    let b1_table = created.table_id.clone();
    let b1_token = created.seats[1].seat_token.clone();
    let bot1_task = tokio::spawn(async move {
        let mut client = BotClient::new(FirstLegalBot::new("b1-evict"));
        client
            .connect_and_run(
                &b1_url,
                RemoteJoinConfig {
                    table_id: b1_table,
                    seat_token: b1_token,
                    role: SeatRole::Player,
                    preferred_observation_mode: ObservationMode::FullEveryDecision,
                },
            )
            .await
            .expect("b1")
    });

    let mut bot0 = BotClient::new(FirstLegalBot::new("b0-evict"));
    bot0.set_stop_after_decisions(Some(2));
    let _ = bot0
        .connect_and_run(
            &ws_url,
            RemoteJoinConfig {
                table_id: created.table_id.clone(),
                seat_token: created.seats[0].seat_token.clone(),
                role: SeatRole::Player,
                preferred_observation_mode: ObservationMode::FullEveryDecision,
            },
        )
        .await
        .expect("leg 1");
    // Let Seat 1 play several events so Seat 0's cursor is evicted from the 2-event ring!
    tokio::time::sleep(Duration::from_millis(120)).await;

    bot0.set_stop_after_decisions(None);
    let over0 = bot0
        .resume_and_run(&ws_url, &created.table_id, &created.seats[0].seat_token)
        .await
        .expect("full resync resume must succeed")
        .expect("game over");
    let over1 = bot1_task.await.expect("join b1").expect("b1 over");
    assert_eq!(over0.winners, over1.winners);

    server.shutdown().await;
}

#[tokio::test]
async fn remote_four_player_commander_table_completes_over_websocket() {
    let server = TableServer::start(ServerConfig::localhost_mock())
        .await
        .expect("start server");
    let addr = server.local_addr();
    let create_req = CreateTableRequest {
        format: "commander".to_owned(),
        deck_disclosure: DeckDisclosure::Closed,
        mana_mode: ManaMode::EngineAutopay,
        combat_damage_mode: CombatDamageMode::Manual,
        starting_life: 10,
        match_seed: Some(4040),
        time_control: TimeControl {
            bank_ms: 60_000,
            increment_ms: 500,
            max_decision_ms: 10_000,
            network_grace_ms: 100,
            reconnect_grace_ms: 10_000,
        },
        decks: vec![
            sample_deck_commander(),
            sample_deck_commander(),
            sample_deck_commander(),
            sample_deck_commander(),
        ],
    };
    let (status, body) = http_json(
        addr,
        "POST",
        "/v1/tables",
        Some(&serde_json::to_string(&create_req).expect("serialize")),
    )
    .await;
    assert_eq!(status, 201, "4p create response: {body}");
    let created: CreateTableResponse = serde_json::from_str(&body).expect("created");
    assert_eq!(created.seats.len(), 4);
    let ws_url = server.ws_url(&created.table_id);

    let mut tasks = Vec::new();
    for seat_cred in created.seats {
        let url = ws_url.clone();
        let tid = created.table_id.clone();
        let token = seat_cred.seat_token;
        let seat_idx = seat_cred.seat.0;
        tasks.push(tokio::spawn(async move {
            let mut client = BotClient::new(FirstLegalBot::new(format!("ws-cmdr-{seat_idx}")));
            client
                .connect_and_run(
                    &url,
                    RemoteJoinConfig {
                        table_id: tid,
                        seat_token: token,
                        role: SeatRole::Player,
                        preferred_observation_mode: ObservationMode::FullEveryDecision,
                    },
                )
                .await
                .expect("4p ws bot")
                .expect("4p game over")
        }));
    }

    let mut winners = None;
    for task in tasks {
        let over = task.await.expect("join 4p task");
        assert_eq!(over.winners.len(), 1);
        if let Some(prev) = &winners {
            assert_eq!(prev, &over.winners);
        } else {
            winners = Some(over.winners);
        }
    }

    server.shutdown().await;
}

struct LivePlayer {
    policy: FirstLegalBot,
    last_update: Option<StreamCursor>,
    updates: usize,
}

impl BotHandler for LivePlayer {
    fn capabilities(&self) -> BotCapabilities {
        self.policy.capabilities()
    }
    fn choose(&mut self, ctx: &ChooseContext<'_>) -> DecisionAnswer {
        self.policy.choose(ctx)
    }

    fn on_observe_update(
        &mut self,
        cursor: &StreamCursor,
        _: &[RedactedEvent],
        observation: Option<&SeatObservation>,
    ) {
        let view = observation.expect("live seat always receives the current board");
        assert_eq!(view.viewer, Some(SeatId(0)));
        assert!(view.players[1].hand.is_none());
        self.updates += 1;
        self.last_update = Some(cursor.clone());
    }

    fn on_game_over(&mut self, over: &magic_table_botkit::GameOverInfo) {
        assert!(self.updates > 1);
        assert!(over.events.is_empty());
        let last = self.last_update.as_ref().expect("terminal snapshot");
        assert_eq!(over.cursor.digest, last.digest);
        assert_eq!(over.cursor.prev_seq, last.seq);
        assert_eq!(over.cursor.seq, last.seq);
    }
}

#[tokio::test]
async fn live_and_default_seats_share_one_game_with_no_duplicate_terminal_events() {
    let server = TableServer::start(ServerConfig::localhost_mock())
        .await
        .expect("start server");
    let body = serde_json::to_string(&test_create_req(10, 15_000)).expect("serialize");
    let (_, body) = http_json(server.local_addr(), "POST", "/v1/tables", Some(&body)).await;
    let game: CreateTableResponse = serde_json::from_str(&body).expect("table");
    let url = server.ws_url(&game.table_id);
    let config = |i: usize, mode| RemoteJoinConfig {
        table_id: game.table_id.clone(),
        seat_token: game.seats[i].seat_token.clone(),
        role: SeatRole::Player,
        preferred_observation_mode: mode,
    };
    let mut player = BotClient::new(LivePlayer {
        policy: FirstLegalBot::new("live"),
        last_update: None,
        updates: 0,
    });
    let mut bot = BotClient::new(FirstLegalBot::new("default"));
    let (a, b) = tokio::join!(
        player.connect_and_run(&url, config(0, ObservationMode::FullOnChange)),
        bot.connect_and_run(&url, config(1, ObservationMode::FullEveryDecision))
    );
    let a = a.expect("live").expect("game over");
    let b = b.expect("default").expect("game over");
    assert_eq!(a.winners, b.winners);
    assert_eq!(a.classification, b.classification);
    server.shutdown().await;
}
