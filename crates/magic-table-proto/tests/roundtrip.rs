#![forbid(clippy::wildcard_enum_match_arm)]

use std::collections::BTreeMap;
use std::str::FromStr;

use magic_table_proto::{
    ActionCode, ActionOption, AnswerSpec, BotCapabilities, BotTier, CandidateSemantic, CardLayout,
    CardRef, CastMethodTag, CharacteristicsView, ChoiceId, ClientToServerMessage, ClockSnapshot,
    DayNightState, DecisionAnswer, DecisionPrompt, DecisionPurpose, IntentCode, InteractionId,
    ManaMode, ManaPoolView, MoveReasonTag, ObjHandle, ObjHandleParseError, ObservationMode,
    PermanentView, PhaseKind, PlayerStatus, PlayerView, PromptSlotKind, PromptSpec, RedactedEvent,
    SeatId, SeatObservation, SeatRole, ServerToClientMessage, StepKind, StreamCursor,
    TurnHistoryFacts, ZoneKind, ZonePositionRef, compute_cursor_digest,
};

#[test]
fn obj_handle_fixed_hex_roundtrip_and_rejection() {
    let handle = ObjHandle::from_raw(0x0123_4567_89ab_cdef);
    let json = serde_json::to_string(&handle).expect("serialize handle");
    assert_eq!(json, "\"o_0123456789abcdef\"");
    let decoded: ObjHandle = serde_json::from_str(&json).expect("deserialize handle");
    assert_eq!(decoded, handle);

    assert_eq!(
        ObjHandle::from_str("o_0123456789ABCDEF"),
        Err(ObjHandleParseError::InvalidHexDigit)
    );
    assert_eq!(
        ObjHandle::from_str("x_0123456789abcdef"),
        Err(ObjHandleParseError::InvalidFormat)
    );
    assert_eq!(
        ObjHandle::from_str("o_1234"),
        Err(ObjHandleParseError::InvalidFormat)
    );
}

#[test]
fn cursor_digest_is_deterministic_and_viewer_scoped() {
    let events = vec![RedactedEvent::ZoneMove {
        owner: SeatId(1),
        from: ZonePositionRef {
            zone: ZoneKind::Library,
            position_from_top: Some(0),
            position_from_bottom: None,
        },
        to: ZonePositionRef {
            zone: ZoneKind::Hand,
            position_from_top: None,
            position_from_bottom: None,
        },
        from_handle: None,
        to_handle: None,
        card: None,
        reason: MoveReasonTag::Draw,
    }];
    let d0 = compute_cursor_digest("genesis", Some(SeatId(0)), 1, &events).expect("digest");
    let d0_again = compute_cursor_digest("genesis", Some(SeatId(0)), 1, &events).expect("digest");
    let d1 = compute_cursor_digest("genesis", Some(SeatId(1)), 1, &events).expect("digest");
    let d_pub = compute_cursor_digest("genesis", None, 1, &events).expect("digest");

    assert_eq!(d0, d0_again);
    assert!(d0.starts_with("sha256:"));
    assert_eq!(d0.len(), 7 + 64);
    assert_ne!(d0, d1);
    assert_ne!(d0, d_pub);
}

#[test]
fn remote_join_and_resume_messages_roundtrip() {
    let hello = ClientToServerMessage::Hello {
        protocol: magic_table_proto::PROTOCOL_VERSION.to_owned(),
        minor: magic_table_proto::PROTOCOL_MINOR,
        capabilities: BotCapabilities {
            bot_name: "test-bot".to_owned(),
            engine_family: "vizier".to_owned(),
            bot_tier: BotTier::Tier1SnapshotSearch,
            requires_open_decklist: false,
            max_seats: 2,
            preferred_mana_mode: ManaMode::EngineAutopay,
        },
    };
    let join = ClientToServerMessage::JoinTable {
        table_id: "tbl-42".to_owned(),
        seat_token: "tok_secret_0".to_owned(),
        role: SeatRole::Player,
        preferred_observation_mode: ObservationMode::FullEveryDecision,
    };
    let resume = ClientToServerMessage::ResumeTable {
        table_id: "tbl-42".to_owned(),
        seat_token: "tok_secret_0".to_owned(),
        last_seq: 14,
        last_digest: "sha256:0000".to_owned(),
    };

    for msg in [hello, join, resume] {
        let encoded = serde_json::to_string(&msg).expect("serialize");
        let decoded: ClientToServerMessage = serde_json::from_str(&encoded).expect("deserialize");
        assert_eq!(decoded, msg);
    }
}

#[test]
fn forward_compatible_unknown_struct_fields_are_ignored() {
    let raw = r#"{
        "full_name": "Lightning Bolt",
        "face_name": "Lightning Bolt",
        "face_index": 0,
        "layout": "normal",
        "oracle_id": "4457ed35-7c10-48c8-9776-456485fdf070",
        "future_v1_2_field": {"nested": [1, 2, 3]}
    }"#;
    let card: CardRef = serde_json::from_str(raw).expect("unknown struct fields must be ignored");
    assert_eq!(card.full_name, "Lightning Bolt");
    assert_eq!(card.layout, CardLayout::Normal);
}

#[test]
fn choose_and_answer_roundtrip_and_exhaustive_spec_matching() {
    let bolt = CardRef::normal(
        "Lightning Bolt",
        Some("4457ed35-7c10-48c8-9776-456485fdf070".to_owned()),
    );
    let mountain = ObjHandle::from_raw(0x1111_2222_3333_4444);
    let bolt_handle = ObjHandle::from_raw(0xaaaa_bbbb_cccc_dddd);

    let prompt = DecisionPrompt {
        decision_seq: 7,
        interaction_id: InteractionId("int_0007_s0".to_owned()),
        affected_seat: SeatId(0),
        controller_seat: SeatId(0),
        slot_kind: PromptSlotKind::Normal,
        purpose: DecisionPurpose::Priority,
        source_handle: None,
        source_card: None,
        can_cancel: false,
        cancel_only: false,
        spec: PromptSpec::SelectAction {
            options: vec![
                ActionOption {
                    choice_id: ChoiceId("c_0".to_owned()),
                    semantic: CandidateSemantic {
                        action: Some(ActionCode::PassPriority),
                        ..CandidateSemantic::default()
                    },
                },
                ActionOption {
                    choice_id: ChoiceId("c_1".to_owned()),
                    semantic: CandidateSemantic {
                        action: Some(ActionCode::CastSpell),
                        cast_method: Some(CastMethodTag::Normal),
                        source_handle: Some(bolt_handle),
                        card: Some(bolt),
                        intents: vec![IntentCode::Damage],
                        mana_cost_hint: Some("{R}".to_owned()),
                        ..CandidateSemantic::default()
                    },
                },
            ],
        },
        extensions: BTreeMap::new(),
    };

    let obs = SeatObservation {
        viewer: Some(SeatId(0)),
        turn: 1,
        active_seat: SeatId(0),
        priority_seat: Some(SeatId(0)),
        phase: PhaseKind::PrecombatMain,
        step: StepKind::PrecombatMain,
        passed_priority_seats: Vec::new(),
        day_night: DayNightState::Neither,
        extra_turns_queued: Vec::new(),
        in_flight: None,
        players: vec![PlayerView {
            seat: SeatId(0),
            status: PlayerStatus::Active,
            controlled_by: SeatId(0),
            life: 20,
            starting_life: 20,
            counters: BTreeMap::new(),
            designations: Vec::new(),
            mana_pool: ManaPoolView::default(),
            hand_count: 1,
            library_count: 53,
            sideboard_count: 15,
            hand: Some(Vec::new()),
            known_hand_cards: Vec::new(),
            known_library: Vec::new(),
            battlefield: vec![PermanentView {
                handle: mountain,
                owner: SeatId(0),
                controller: SeatId(0),
                controlled_since_turn: 1,
                card: Some(CardRef::normal("Mountain", None)),
                copiable_card: None,
                derived: CharacteristicsView {
                    supertypes: vec!["Basic".to_owned()],
                    types: vec!["Land".to_owned()],
                    subtypes: vec!["Mountain".to_owned()],
                    ..CharacteristicsView::default()
                },
                counters: BTreeMap::new(),
                modifiers_summary: Vec::new(),
                attached_to: None,
                paired_with: None,
                linked_objects: Vec::new(),
                chosen_values: Vec::new(),
                attacking: None,
                became_blocked: false,
                blocked_by: Vec::new(),
                blocking: Vec::new(),
                dealt_first_strike_damage: false,
                band_id: None,
                tapped: false,
                summoning_sick: false,
                face_down: false,
                is_token: false,
                is_copy: false,
                phased_out: false,
                transformed: false,
                flipped: false,
                damage_marked: 0,
                deathtouch_damage_marked: false,
            }],
            graveyard: Vec::new(),
            exile: Vec::new(),
            command: Vec::new(),
            commander_damage_taken: BTreeMap::new(),
            turn_history: TurnHistoryFacts {
                lands_played: 1,
                land_play_limit: 1,
                ..TurnHistoryFacts::default()
            },
        }],
        stack: Vec::new(),
        lki_objects: Vec::new(),
        global_effects: Vec::new(),
        extensions: BTreeMap::new(),
    };

    let digest = compute_cursor_digest("genesis", Some(SeatId(0)), 0, &[]).expect("digest");
    let choose = ServerToClientMessage::Choose {
        game_id: "g-1".to_owned(),
        clock: ClockSnapshot {
            remaining_bank_ms: 60_000,
            max_decision_ms: 5_000,
        },
        cursor: StreamCursor {
            viewer: Some(SeatId(0)),
            prev_seq: 0,
            seq: 0,
            digest,
        },
        events: Vec::new(),
        observation: Some(Box::new(obs)),
        prompt: Box::new(prompt),
    };

    let json = serde_json::to_string(&choose).expect("serialize choose");
    assert!(json.len() < magic_table_proto::MAX_HOST_FRAME_BYTES);
    let decoded: ServerToClientMessage = serde_json::from_str(&json).expect("deserialize choose");
    assert_eq!(decoded, choose);

    check_extension_boundaries(&choose);

    let answer = ClientToServerMessage::Answer {
        game_id: "g-1".to_owned(),
        answer: DecisionAnswer::Submit {
            interaction_id: InteractionId("int_0007_s0".to_owned()),
            payload: AnswerSpec::Choose {
                choice_id: ChoiceId("c_1".to_owned()),
            },
        },
    };
    let ans_json = serde_json::to_string(&answer).expect("serialize answer");
    assert!(ans_json.len() < magic_table_proto::MAX_BOT_FRAME_BYTES);
    let ans_decoded: ClientToServerMessage =
        serde_json::from_str(&ans_json).expect("deserialize answer");
    assert_eq!(ans_decoded, answer);

    if let ServerToClientMessage::Choose { prompt, .. } = decoded {
        assert_eq!(prompt_kind_name(&prompt.spec), "select_action");
    }
}

#[test]
fn seat_id_map_keys_roundtrip_inside_internally_tagged_envelopes() {
    let mut other_decks = BTreeMap::new();
    other_decks.insert(
        SeatId(1),
        magic_table_proto::DisclosedDeck::CountsOnly {
            main_count: 60,
            sideboard_count: 15,
            commanders: Vec::new(),
        },
    );
    let start = ServerToClientMessage::GameStart {
        game_id: "g-map-key".to_owned(),
        format: "standard".to_owned(),
        seat: Some(SeatId(0)),
        num_seats: 2,
        bot_seed: 99,
        time_control: magic_table_proto::TimeControl {
            bank_ms: 30_000,
            increment_ms: 250,
            max_decision_ms: 5_000,
            network_grace_ms: 0,
            reconnect_grace_ms: 0,
        },
        deck_disclosure: magic_table_proto::DeckDisclosure::Closed,
        own_deck: None,
        other_decks,
    };
    let wire = serde_json::to_string(&start).expect("serialize GameStart");
    let parsed: ServerToClientMessage =
        serde_json::from_str(&wire).expect("deserialize GameStart with SeatId map keys");
    assert_eq!(parsed, start);
}

fn prompt_kind_name(spec: &PromptSpec) -> &'static str {
    match spec {
        PromptSpec::SelectAction { .. } => "select_action",
        PromptSpec::SelectModes { .. } => "select_modes",
        PromptSpec::ChooseNumber { .. } => "choose_number",
        PromptSpec::SelectTargets { .. } => "select_targets",
        PromptSpec::AssignAmounts { .. } => "assign_amounts",
        PromptSpec::PayMana { .. } => "pay_mana",
        PromptSpec::SelectObjects { .. } => "select_objects",
        PromptSpec::ArrangeCards { .. } => "arrange_cards",
        PromptSpec::OrderObjects { .. } => "order_objects",
        PromptSpec::DeclareAttackers { .. } => "declare_attackers",
        PromptSpec::DeclareBlockers { .. } => "declare_blockers",
        PromptSpec::AssignCombatDamage { .. } => "assign_combat_damage",
        PromptSpec::ChooseValue { .. } => "choose_value",
        PromptSpec::MatchControl { .. } => "match_control",
    }
}

fn check_extension_boundaries(choose: &ServerToClientMessage) {
    let mut wire = serde_json::to_value(choose).unwrap();
    let empty = serde_json::json!({"x_future_v9": {"prompt": "\n🃏"}});
    let room = magic_table_proto::MAX_EXTENSIONS_BYTES - serde_json::to_vec(&empty).unwrap().len();
    for field in ["observation", "prompt"] {
        assert!(wire[field].get("extensions").is_none());
        wire[field]["extensions"] = empty.clone();
        let payload = format!("\n🃏{}", "x".repeat(room));
        wire[field]["extensions"]["x_future_v9"]["prompt"] = payload.clone().into();
        let exact: ServerToClientMessage = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(serde_json::to_value(&exact).unwrap(), wire);
        wire[field]["extensions"]["x_future_v9"]["prompt"] = (payload + "!").into();
        let error = serde_json::from_value::<ServerToClientMessage>(wire.clone()).unwrap_err();
        assert!(error.to_string().contains("extensions_too_large"));
        wire[field].as_object_mut().unwrap().remove("extensions");
    }
    let ServerToClientMessage::Choose { mut prompt, .. } = choose.clone() else {
        panic!("expected choose");
    };
    prompt.extensions.insert(
        "x_over".into(),
        "x".repeat(magic_table_proto::MAX_EXTENSIONS_BYTES).into(),
    );
    assert!(
        serde_json::to_string(&prompt)
            .unwrap_err()
            .to_string()
            .contains("extensions_too_large")
    );
}

#[test]
fn damage_suggestions_are_optional_and_bind_in_receiver_order() {
    use magic_table_proto::CombatDamageSourceSpec;
    let value = serde_json::json!({
        "source": ObjHandle::from_raw(7),
        "total_damage": 4,
        "receivers": [
            {"target": {"kind": "object", "handle": ObjHandle::from_raw(2)}, "min": 0, "max": 4},
            {"target": {"kind": "player", "seat": 1}, "min": 0, "max": 3}
        ]
    });
    let mut source: CombatDamageSourceSpec = serde_json::from_value(value).unwrap();
    assert!(source.suggested_split().is_none());
    assert!(
        serde_json::to_value(&source)
            .unwrap()
            .get("suggested_amounts")
            .is_none()
    );
    for amounts in [vec![4], vec![2, 1], vec![0, 4], vec![1, 3, 0]] {
        source.suggested_amounts = amounts;
        assert!(source.suggested_split().is_none());
    }
    source.suggested_amounts = vec![4, 0];
    let split = source.suggested_split().unwrap();
    assert_eq!(split.source, source.source);
    assert_eq!(
        split.assignments,
        [
            (source.receivers[0].target, 4),
            (source.receivers[1].target, 0)
        ]
    );
    source.receivers[0].max = u32::MAX;
    source.suggested_amounts = vec![u32::MAX, 1];
    assert!(source.suggested_split().is_none());
}
