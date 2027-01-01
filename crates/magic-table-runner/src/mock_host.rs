#![forbid(clippy::wildcard_enum_match_arm)]

//! Lightweight deterministic `MockHost` engine for Phase 0 testing,
//! subprocess stdio demos, and `table-server` integration tests.
//!
//! Exercises:
//! - Simultaneous pregame mulligans (`SimultaneousMulligan`)
//! - CR 400.7 per-viewer keyed opaque `ObjHandle` rotation across zone moves & shuffles
//! - Strict hidden-zone redaction (private hands & scry orders never leak to opponents or spectators)
//! - Staged CR 601.2 casting (`in_flight` + `SelectTargets` + `Cancel` rollback + opponent `silent_seats`)
//! - Multi-bucket `ArrangeCards` (Scry 2) with `LibraryReordered`
//! - Atomic batch `DeclareAttackers`, `DeclareBlockers` (with Menace validation), and `AssignCombatDamage`
//! - Non-mutating `StepRejected` validation and hash-chained per-viewer `StreamCursor`s

use std::collections::{BTreeMap, BTreeSet};

use magic_table_botkit::belief::GENESIS_CURSOR_DIGEST;
use magic_table_catalog::CardCatalog;
use magic_table_proto::decision::{
    AttackPick, BlockPick, CombatDamageReceiverSpec, SourceDamageSplit,
};
use magic_table_proto::messages::{CardSupportStatus, CardValidationEntry, ViewerProjectionBundle};
use magic_table_proto::{
    ActionCode, ActionOption, AnswerSpec, ArrangeBucketSpec, AttackTargetOption, AttackTargetRef,
    AttackerConstraint, AttackerSpec, BlockerSpec, CandidateSemantic, CardRef, CastMethodTag,
    CharacteristicsView, ChoiceId, CombatDamageMode, CombatDamageSourceSpec, DayNightState,
    DecisionAnswer, DecisionPrompt, DecisionPurpose, DeckDisclosure, DeckSpec, DeclaredAttackFact,
    DeclaredBlockFact, HostCapabilities, HostToRunnerMessage, InFlightAnnouncement, IntentCode,
    InteractionId, KeywordInstance, LossReasonTag, ManaMode, ManaPoolView, MoveReasonTag,
    ObjHandle, PROTOCOL_MINOR, PROTOCOL_VERSION, PermanentView, PhaseKind, PlayerStatus,
    PlayerView, PromptSlotKind, PromptSpec, RedactedEvent, RejectionReasonCode,
    RunnerToHostMessage, SeatId, SeatObservation, StepKind, StreamCursor, TargetOption, TargetRef,
    TargetSlotSpec, TerminalReason, TurnHistoryFacts, ZoneDestination, ZoneKind, ZoneObjectView,
    ZonePositionRef, compute_cursor_digest,
};
use magic_table_transport::{FrameLimits, StdioNdjsonTransport, SyncTransport, TransportError};

use crate::error::RunnerError;
use crate::host::HostEngine;
use crate::seed::splitmix64;

const MAX_MULLIGANS: u8 = 2;
const OPENING_HAND_SIZE: usize = 5;

/// Deterministic mock Host engine implementing [`HostEngine`].
pub struct MockHost {
    catalog: CardCatalog,
    games: BTreeMap<String, MockGame>,
}

impl Default for MockHost {
    fn default() -> Self {
        Self::new()
    }
}

impl MockHost {
    /// Creates a new [`MockHost`] backed by [`CardCatalog::builtin`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            catalog: CardCatalog::builtin(),
            games: BTreeMap::new(),
        }
    }

    /// Creates a [`MockHost`] backed by a custom [`CardCatalog`].
    #[must_use]
    pub const fn with_catalog(catalog: CardCatalog) -> Self {
        Self {
            catalog,
            games: BTreeMap::new(),
        }
    }

    /// Returns this mock host's announced [`HostCapabilities`].
    #[must_use]
    pub fn capabilities(&self) -> HostCapabilities {
        HostCapabilities {
            engine_name: "magic-table-mock-host".to_owned(),
            engine_version: env!("CARGO_PKG_VERSION").to_owned(),
            rules_edition: "2026-04-cr-mock".to_owned(),
            card_catalog_digest: self.catalog.catalog_digest(),
            min_seats: 2,
            max_seats: 4,
            supported_formats: vec![
                "freeform".to_owned(),
                "standard".to_owned(),
                "modern".to_owned(),
            ],
            deck_disclosures: vec![DeckDisclosure::Open, DeckDisclosure::Closed],
            mana_modes: vec![ManaMode::EngineAutopay, ManaMode::InteractiveTap],
            combat_damage_modes: vec![
                CombatDamageMode::Manual,
                CombatDamageMode::AutoDefaultLethal,
            ],
            supports_modifier_facts: false,
            supports_loop_shortcuts: false,
            legacy_blocker_order: false,
        }
    }

    /// Runs the host on stdin/stdout NDJSON until EOF (used by `table-runner mock-host`).
    ///
    /// # Errors
    /// Returns [`RunnerError::Transport`] on non-EOF transport failure.
    pub fn serve_stdio(&mut self) -> Result<(), RunnerError> {
        let mut transport = StdioNdjsonTransport::from_process_stdio(FrameLimits::host_to_runner());
        self.serve_sync(&mut transport)
    }

    /// Serves requests over any synchronous [`SyncTransport`] until EOF.
    ///
    /// # Errors
    /// Returns [`RunnerError::Transport`] on non-EOF transport failure.
    pub fn serve_sync<T: SyncTransport>(&mut self, transport: &mut T) -> Result<(), RunnerError> {
        loop {
            let req: RunnerToHostMessage = match transport.recv_json() {
                Ok(req) => req,
                Err(TransportError::Eof) => return Ok(()),
                Err(err) => return Err(RunnerError::Transport(err)),
            };
            let reply = self.handle(req);
            transport.send_json(&reply)?;
        }
    }
}

impl HostEngine for MockHost {
    fn handle(&mut self, msg: RunnerToHostMessage) -> HostToRunnerMessage {
        match msg {
            RunnerToHostMessage::Hello {
                protocol: _,
                minor: _,
            } => HostToRunnerMessage::HelloHostAck {
                protocol: PROTOCOL_VERSION.to_owned(),
                minor: PROTOCOL_MINOR,
                capabilities: self.capabilities(),
            },
            RunnerToHostMessage::ValidateDeck {
                request_id,
                format: _,
                deck,
            } => {
                let mut statuses = Vec::new();
                let mut valid = true;
                for card in deck
                    .main
                    .iter()
                    .map(|e| &e.card)
                    .chain(deck.sideboard.iter().map(|e| &e.card))
                    .chain(deck.commanders.iter())
                    .chain(deck.companion.iter())
                {
                    let known = card
                        .oracle_id
                        .as_deref()
                        .and_then(|oid| self.catalog.lookup_by_oracle_id(oid))
                        .is_some()
                        || self.catalog.lookup_by_name(&card.full_name).is_some()
                        || self.catalog.lookup_by_name(&card.face_name).is_some();
                    let support = if known {
                        CardSupportStatus::Ok
                    } else {
                        valid = false;
                        CardSupportStatus::UnknownCard
                    };
                    statuses.push(CardValidationEntry {
                        card: card.clone(),
                        support,
                    });
                }
                HostToRunnerMessage::ValidateDeckResult {
                    request_id,
                    valid,
                    card_statuses: statuses,
                }
            }
            RunnerToHostMessage::NewGame {
                game_id,
                format: _,
                host_seed,
                decks,
                starting_life,
                mana_mode,
                combat_damage_mode,
                emit_public_view,
            } => {
                let mut game = MockGame::new(
                    game_id.clone(),
                    host_seed,
                    &decks,
                    starting_life,
                    mana_mode,
                    combat_damage_mode,
                    emit_public_view,
                    &self.catalog,
                );
                let result = game.emit_step_result(true, Vec::new());
                self.games.insert(game_id, game);
                result
            }
            RunnerToHostMessage::Step {
                game_id,
                actor_seat,
                answer,
            } => {
                let Some(game) = self.games.get_mut(&game_id) else {
                    return HostToRunnerMessage::StepRejected {
                        game_id,
                        decision_seq: 0,
                        interaction_id: InteractionId(String::new()),
                        reason_code: RejectionReasonCode::StaleInteractionId,
                        detail: "unknown game_id".to_owned(),
                    };
                };
                game.apply_step(actor_seat, answer)
            }
            RunnerToHostMessage::ForceForfeit {
                game_id,
                seat,
                cause: _,
            } => {
                let Some(game) = self.games.get_mut(&game_id) else {
                    return HostToRunnerMessage::StepRejected {
                        game_id,
                        decision_seq: 0,
                        interaction_id: InteractionId(String::new()),
                        reason_code: RejectionReasonCode::StaleInteractionId,
                        detail: "unknown game_id".to_owned(),
                    };
                };
                game.force_forfeit(seat)
            }
            RunnerToHostMessage::CloseGame { game_id } => {
                self.games.remove(&game_id);
                HostToRunnerMessage::GameClosed { game_id }
            }
        }
    }
}

/// Builds a 24-card deterministic red aggro sample deck using built-in catalog
/// cards (lands, Lightning Bolt, Shock, Goblin Guide, Goblin Menacer).
#[must_use]
pub fn sample_deck_red_aggro() -> DeckSpec {
    let catalog = CardCatalog::builtin();
    let entries = [
        ("Mountain", 8),
        ("Lightning Bolt", 4),
        ("Shock", 4),
        ("Goblin Guide", 4),
        ("Goblin Menacer", 4),
    ];
    DeckSpec {
        main: entries
            .into_iter()
            .map(|(name, count)| magic_table_proto::DeckCardEntry {
                card: catalog
                    .resolve_card_ref(name)
                    .unwrap_or_else(|| CardRef::normal(name, None)),
                count,
            })
            .collect(),
        sideboard: Vec::new(),
        commanders: Vec::new(),
        companion: None,
    }
}

/// Builds a 24-card deterministic blue-red sample deck including `Opt` (Scry 2
/// `ArrangeCards`), `Lightning Bolt` (staged CR 601.2), and creatures.
#[must_use]
pub fn sample_deck_blue_red() -> DeckSpec {
    let catalog = CardCatalog::builtin();
    let entries = [
        ("Mountain", 4),
        ("Island", 4),
        ("Lightning Bolt", 4),
        ("Opt", 4),
        ("Goblin Guide", 4),
        ("Goblin Menacer", 4),
    ];
    DeckSpec {
        main: entries
            .into_iter()
            .map(|(name, count)| magic_table_proto::DeckCardEntry {
                card: catalog
                    .resolve_card_ref(name)
                    .unwrap_or_else(|| CardRef::normal(name, None)),
                count,
            })
            .collect(),
        sideboard: Vec::new(),
        commanders: Vec::new(),
        companion: None,
    }
}

#[derive(Clone, Debug)]
struct MockObj {
    id: u64,
    incarnation: u64,
    owner: SeatId,
    card: CardRef,
}

impl MockObj {
    fn move_zone(&mut self) {
        self.incarnation = self.incarnation.saturating_add(1);
    }
}

#[derive(Clone, Debug)]
struct MockPerm {
    obj: MockObj,
    controller: SeatId,
    controlled_since_turn: u32,
    tapped: bool,
    summoning_sick: bool,
    damage_marked: u32,
    attacking: Option<AttackTargetRef>,
    blocked_by: Vec<u64>,
    blocking: Vec<u64>,
}

#[derive(Clone, Copy, Debug)]
struct CardProfile {
    is_land: bool,
    mana_cost: u32,
    burn_damage: Option<u32>,
    scry_count: Option<usize>,
    creature_pt: Option<(i32, i32)>,
    haste: bool,
    menace: bool,
}

fn card_profile(card: &CardRef) -> CardProfile {
    match card.face_name.as_str() {
        "Plains" | "Island" | "Swamp" | "Mountain" | "Forest" | "Wastes" => CardProfile {
            is_land: true,
            mana_cost: 0,
            burn_damage: None,
            scry_count: None,
            creature_pt: None,
            haste: false,
            menace: false,
        },
        "Lightning Bolt" => CardProfile {
            is_land: false,
            mana_cost: 1,
            burn_damage: Some(3),
            scry_count: None,
            creature_pt: None,
            haste: false,
            menace: false,
        },
        "Shock" => CardProfile {
            is_land: false,
            mana_cost: 1,
            burn_damage: Some(2),
            scry_count: None,
            creature_pt: None,
            haste: false,
            menace: false,
        },
        "Opt" | "Ponder" | "Consider" => CardProfile {
            is_land: false,
            mana_cost: 1,
            burn_damage: None,
            scry_count: Some(2),
            creature_pt: None,
            haste: false,
            menace: false,
        },
        "Goblin Guide" => CardProfile {
            is_land: false,
            mana_cost: 1,
            burn_damage: None,
            scry_count: None,
            creature_pt: Some((2, 2)),
            haste: true,
            menace: false,
        },
        "Monastery Swiftspear" => CardProfile {
            is_land: false,
            mana_cost: 1,
            burn_damage: None,
            scry_count: None,
            creature_pt: Some((1, 2)),
            haste: true,
            menace: false,
        },
        "Savannah Lions" => CardProfile {
            is_land: false,
            mana_cost: 1,
            burn_damage: None,
            scry_count: None,
            creature_pt: Some((2, 1)),
            haste: false,
            menace: false,
        },
        "Goblin Menacer" => CardProfile {
            is_land: false,
            mana_cost: 2,
            burn_damage: None,
            scry_count: None,
            creature_pt: Some((3, 2)),
            haste: false,
            menace: true,
        },
        "Bonecrusher Giant" => CardProfile {
            is_land: false,
            mana_cost: 2,
            burn_damage: None,
            scry_count: None,
            creature_pt: Some((4, 3)),
            haste: false,
            menace: false,
        },
        _ => CardProfile {
            is_land: false,
            mana_cost: 2,
            burn_damage: None,
            scry_count: None,
            creature_pt: Some((2, 2)),
            haste: false,
            menace: false,
        },
    }
}

fn derived_characteristics(card: &CardRef) -> CharacteristicsView {
    let profile = card_profile(card);
    if profile.is_land {
        return CharacteristicsView {
            supertypes: vec!["Basic".to_owned()],
            types: vec!["Land".to_owned()],
            subtypes: vec![card.face_name.clone()],
            colors: Vec::new(),
            mana_cost: None,
            mana_value: 0,
            power: None,
            toughness: None,
            loyalty: None,
            defense: None,
            keywords: Vec::new(),
        };
    }
    if let Some((power, toughness)) = profile.creature_pt {
        let mut keywords = Vec::new();
        if profile.haste {
            keywords.push(KeywordInstance::Simple {
                name: "haste".to_owned(),
            });
        }
        if profile.menace {
            keywords.push(KeywordInstance::Simple {
                name: "menace".to_owned(),
            });
        }
        return CharacteristicsView {
            supertypes: Vec::new(),
            types: vec!["Creature".to_owned()],
            subtypes: Vec::new(),
            colors: vec!["R".to_owned()],
            mana_cost: Some(format!("{{{}}}", profile.mana_cost)),
            mana_value: profile.mana_cost,
            power: Some(power),
            toughness: Some(toughness),
            loyalty: None,
            defense: None,
            keywords,
        };
    }
    CharacteristicsView {
        supertypes: Vec::new(),
        types: vec!["Instant".to_owned()],
        subtypes: Vec::new(),
        colors: vec!["R".to_owned()],
        mana_cost: Some(format!("{{{}}}", profile.mana_cost)),
        mana_value: profile.mana_cost,
        power: None,
        toughness: None,
        loyalty: None,
        defense: None,
        keywords: Vec::new(),
    }
}

struct MockPlayer {
    seat: SeatId,
    status: PlayerStatus,
    life: i32,
    starting_life: i32,
    mulligans_taken: u8,
    kept_hand: bool,
    library: Vec<MockObj>,
    hand: Vec<MockObj>,
    battlefield: Vec<MockPerm>,
    graveyard: Vec<MockObj>,
    known_hand_cards: Vec<CardRef>,
    shuffle_epoch: u64,
    turn_history: TurnHistoryFacts,
}

impl MockPlayer {
    fn untapped_land_count(&self) -> u32 {
        let count = self
            .battlefield
            .iter()
            .filter(|perm| card_profile(&perm.obj.card).is_land && !perm.tapped)
            .count();
        u32::try_from(count).unwrap_or(u32::MAX)
    }

    fn tap_lands(&mut self, count: u32) -> Vec<u64> {
        let mut tapped_ids = Vec::new();
        let need = usize::try_from(count).unwrap_or(usize::MAX);
        for perm in &mut self.battlefield {
            if tapped_ids.len() >= need {
                break;
            }
            if card_profile(&perm.obj.card).is_land && !perm.tapped {
                perm.tapped = true;
                tapped_ids.push(perm.obj.id);
            }
        }
        tapped_ids
    }
}

#[derive(Clone, Debug)]
struct CursorState {
    seq: u64,
    digest: String,
    initialized: bool,
}

impl CursorState {
    fn new() -> Self {
        Self {
            seq: 0,
            digest: GENESIS_CURSOR_DIGEST.to_owned(),
            initialized: false,
        }
    }

    fn advance(
        &mut self,
        viewer: Option<SeatId>,
        events: &[RedactedEvent],
        is_initial: bool,
    ) -> StreamCursor {
        let prev_seq = self.seq;
        let len = u64::try_from(events.len()).unwrap_or(u64::MAX);
        let next_seq = prev_seq.saturating_add(len);
        if is_initial || !events.is_empty() || !self.initialized {
            let next_digest = compute_cursor_digest(&self.digest, viewer, next_seq, events)
                .unwrap_or_else(|_| self.digest.clone());
            self.seq = next_seq;
            self.digest = next_digest;
            self.initialized = true;
        }
        StreamCursor {
            viewer,
            prev_seq,
            seq: self.seq,
            digest: self.digest.clone(),
        }
    }
}

#[derive(Clone, Debug)]
struct OpenMulligan {
    decision_seq: u64,
    interaction_id: InteractionId,
}

#[derive(Clone, Debug)]
enum MockStage {
    PregameMulligan {
        pending: BTreeMap<SeatId, OpenMulligan>,
    },
    MainPriority {
        seat: SeatId,
        decision_seq: u64,
        interaction_id: InteractionId,
        /// Maps `choice_id` -> `PriorityAction`
        actions: BTreeMap<ChoiceId, PriorityAction>,
    },
    InFlightBurnTargets {
        seat: SeatId,
        decision_seq: u64,
        interaction_id: InteractionId,
        announcement_id: String,
        hand_obj_id: u64,
        card: CardRef,
        damage: u32,
        mana_cost: u32,
        /// Maps target `choice_id` -> `InternalTarget`
        targets: BTreeMap<ChoiceId, InternalTarget>,
    },
    InFlightScryArrange {
        seat: SeatId,
        decision_seq: u64,
        interaction_id: InteractionId,
        hand_obj_id: u64,
        card: CardRef,
        mana_cost: u32,
        looked_ids: Vec<u64>,
    },
    DeclareAttackers {
        seat: SeatId,
        decision_seq: u64,
        interaction_id: InteractionId,
        eligible_ids: Vec<u64>,
        defending_seats: Vec<SeatId>,
    },
    DeclareBlockers {
        attacker_seat: SeatId,
        defender_seat: SeatId,
        decision_seq: u64,
        interaction_id: InteractionId,
        attacks: Vec<(u64, AttackTargetRef)>,
        eligible_blocker_ids: Vec<u64>,
    },
    AssignCombatDamage {
        attacker_seat: SeatId,
        defender_seat: SeatId,
        decision_seq: u64,
        interaction_id: InteractionId,
        attacks: Vec<(u64, AttackTargetRef)>,
        blocks: Vec<(u64, Vec<u64>)>,
        multi_blocked_attackers: Vec<u64>,
    },
    Finished {
        winners: Vec<SeatId>,
        reason: TerminalReason,
    },
}

#[derive(Clone, Copy, Debug)]
enum PriorityAction {
    Pass,
    PlayLand {
        obj_id: u64,
    },
    CastBurn {
        obj_id: u64,
        damage: u32,
        mana_cost: u32,
    },
    CastScry {
        obj_id: u64,
        scry_count: usize,
        mana_cost: u32,
    },
    CastCreature {
        obj_id: u64,
        mana_cost: u32,
    },
}

#[derive(Clone, Copy, Debug)]
enum InternalTarget {
    Player(SeatId),
    Permanent { controller: SeatId, obj_id: u64 },
}

struct MockGame {
    game_id: String,
    rng_state: u64,
    handle_salt: u64,
    combat_damage_mode: CombatDamageMode,
    emit_public_view: bool,
    turn: u32,
    active_seat: SeatId,
    phase: PhaseKind,
    step: StepKind,
    decision_seq: u64,
    players: Vec<MockPlayer>,
    stage: MockStage,
    cursors: BTreeMap<Option<SeatId>, CursorState>,
    pending_events: BTreeMap<Option<SeatId>, Vec<RedactedEvent>>,
}

impl MockGame {
    #[expect(
        clippy::too_many_arguments,
        reason = "internal constructor mirrors NewGame protocol fields directly"
    )]
    fn new(
        game_id: String,
        host_seed: u64,
        decks: &[DeckSpec],
        starting_life: i32,
        _mana_mode: ManaMode,
        combat_damage_mode: CombatDamageMode,
        emit_public_view: bool,
        catalog: &CardCatalog,
    ) -> Self {
        let mut rng_state = splitmix64(host_seed ^ 0x1337_cafe_babe_0001);
        let handle_salt = splitmix64(host_seed ^ 0xfeed_face_dead_beef);
        let mut next_obj_id: u64 = 1;
        let mut players = Vec::with_capacity(decks.len());
        let mut cursors = BTreeMap::new();
        let mut pending_events = BTreeMap::new();

        for (idx, deck) in decks.iter().enumerate() {
            let seat = SeatId(u8::try_from(idx).unwrap_or(0));
            let mut library = Vec::new();
            for entry in &deck.main {
                let enriched = catalog.enrich_card_ref(&entry.card);
                for _ in 0..entry.count {
                    library.push(MockObj {
                        id: next_obj_id,
                        incarnation: 1,
                        owner: seat,
                        card: enriched.clone(),
                    });
                    next_obj_id += 1;
                }
            }
            shuffle_vec(&mut library, &mut rng_state);
            let mut hand = Vec::new();
            for _ in 0..OPENING_HAND_SIZE {
                if let Some(mut obj) = library.pop() {
                    obj.move_zone();
                    hand.push(obj);
                }
            }
            players.push(MockPlayer {
                seat,
                status: PlayerStatus::Active,
                life: starting_life,
                starting_life,
                mulligans_taken: 0,
                kept_hand: false,
                library,
                hand,
                battlefield: Vec::new(),
                graveyard: Vec::new(),
                known_hand_cards: Vec::new(),
                shuffle_epoch: 1,
                turn_history: TurnHistoryFacts {
                    land_play_limit: 1,
                    ..TurnHistoryFacts::default()
                },
            });
            cursors.insert(Some(seat), CursorState::new());
            pending_events.insert(Some(seat), Vec::new());
        }
        if emit_public_view {
            cursors.insert(None, CursorState::new());
            pending_events.insert(None, Vec::new());
        }

        let mut game = Self {
            game_id,
            rng_state,
            handle_salt,
            combat_damage_mode,
            emit_public_view,
            turn: 0,
            active_seat: SeatId(0),
            phase: PhaseKind::Pregame,
            step: StepKind::Pregame,
            decision_seq: 0,
            players,
            stage: MockStage::PregameMulligan {
                pending: BTreeMap::new(),
            },
            cursors,
            pending_events,
        };

        // Open simultaneous pregame mulligan prompts for all seats.
        let mut pending = BTreeMap::new();
        for seat_idx in 0..game.players.len() {
            let seat = SeatId(u8::try_from(seat_idx).unwrap_or(0));
            let (decision_seq, interaction_id) = game.alloc_interaction(seat);
            pending.insert(
                seat,
                OpenMulligan {
                    decision_seq,
                    interaction_id,
                },
            );
        }
        game.stage = MockStage::PregameMulligan { pending };
        game
    }

    fn alloc_interaction(&mut self, seat: SeatId) -> (u64, InteractionId) {
        self.decision_seq += 1;
        let id = InteractionId(format!("int_{:04}_s{}", self.decision_seq, seat.0));
        (self.decision_seq, id)
    }

    fn viewer_handle(
        &self,
        viewer: Option<SeatId>,
        obj: &MockObj,
        shuffle_epoch: u64,
    ) -> ObjHandle {
        let viewer_tag = match viewer {
            Some(seat) => 0x5345_4154_0000_0000u64 ^ u64::from(seat.0),
            None => 0x5055_424c_4943_0000u64,
        };
        let mixed = splitmix64(
            self.handle_salt
                ^ viewer_tag
                ^ obj.id.wrapping_mul(0x9e37_79b9_7f4a_7c15)
                ^ obj.incarnation.wrapping_mul(0xbf58_476d_1ce4_e5b9)
                ^ shuffle_epoch.wrapping_mul(0x94d0_49bb_1331_11eb),
        );
        ObjHandle::from_raw(mixed)
    }

    fn all_viewers(&self) -> Vec<Option<SeatId>> {
        let mut viewers: Vec<Option<SeatId>> = self.players.iter().map(|p| Some(p.seat)).collect();
        if self.emit_public_view {
            viewers.push(None);
        }
        viewers
    }

    fn push_event_all(&mut self, event: &RedactedEvent) {
        for viewer in self.all_viewers() {
            if let Some(queue) = self.pending_events.get_mut(&viewer) {
                queue.push(event.clone());
            }
        }
    }

    fn push_event_for(&mut self, viewer: Option<SeatId>, event: RedactedEvent) {
        if let Some(queue) = self.pending_events.get_mut(&viewer) {
            queue.push(event);
        }
    }

    fn force_forfeit(&mut self, seat: SeatId) -> HostToRunnerMessage {
        if let Some(player) = self.players.get_mut(usize::from(seat.0))
            && player.status == PlayerStatus::Active
        {
            player.status = PlayerStatus::Lost {
                reason: LossReasonTag::TechnicalForfeit,
            };
            self.push_event_all(&RedactedEvent::PlayerEliminated {
                seat,
                reason: LossReasonTag::TechnicalForfeit,
            });
        }
        let winners: Vec<SeatId> = self
            .players
            .iter()
            .filter(|p| p.status == PlayerStatus::Active)
            .map(|p| p.seat)
            .collect();
        self.stage = MockStage::Finished {
            winners,
            reason: TerminalReason::RulesOutcome,
        };
        self.emit_step_result(false, Vec::new())
    }

    fn reject(
        &self,
        decision_seq: u64,
        interaction_id: InteractionId,
        reason_code: RejectionReasonCode,
        detail: impl Into<String>,
    ) -> HostToRunnerMessage {
        HostToRunnerMessage::StepRejected {
            game_id: self.game_id.clone(),
            decision_seq,
            interaction_id,
            reason_code,
            detail: detail.into(),
        }
    }

    fn apply_step(&mut self, actor_seat: SeatId, answer: DecisionAnswer) -> HostToRunnerMessage {
        if matches!(answer, DecisionAnswer::Concede) {
            if let Some(player) = self.players.get_mut(usize::from(actor_seat.0)) {
                player.status = PlayerStatus::Conceded;
            }
            self.push_event_all(&RedactedEvent::PlayerEliminated {
                seat: actor_seat,
                reason: LossReasonTag::Conceded,
            });
            let winners: Vec<SeatId> = self
                .players
                .iter()
                .filter(|p| p.status == PlayerStatus::Active)
                .map(|p| p.seat)
                .collect();
            self.stage = MockStage::Finished {
                winners,
                reason: TerminalReason::Conceded,
            };
            return self.emit_step_result(false, Vec::new());
        }

        let stage_snapshot = self.stage.clone();
        match stage_snapshot {
            MockStage::PregameMulligan { mut pending } => {
                let Some(open) = pending.get(&actor_seat).cloned() else {
                    return self.reject(
                        self.decision_seq,
                        InteractionId(String::new()),
                        RejectionReasonCode::UnauthorizedSeat,
                        format!("seat {} has no open mulligan prompt", actor_seat.0),
                    );
                };
                let choice_id = match answer {
                    DecisionAnswer::Submit {
                        interaction_id,
                        payload,
                    } => {
                        if interaction_id != open.interaction_id {
                            return self.reject(
                                open.decision_seq,
                                open.interaction_id,
                                RejectionReasonCode::StaleInteractionId,
                                "mismatched interaction_id",
                            );
                        }
                        match payload {
                            AnswerSpec::Choose { choice_id } => choice_id,
                            AnswerSpec::Modes { .. }
                            | AnswerSpec::Numbers { .. }
                            | AnswerSpec::Targets { .. }
                            | AnswerSpec::Amounts { .. }
                            | AnswerSpec::Mana(_)
                            | AnswerSpec::Objects { .. }
                            | AnswerSpec::Arrange { .. }
                            | AnswerSpec::Order { .. }
                            | AnswerSpec::Attackers { .. }
                            | AnswerSpec::Blockers { .. }
                            | AnswerSpec::CombatDamage { .. }
                            | AnswerSpec::Value { .. }
                            | AnswerSpec::MatchControl { .. } => {
                                return self.reject(
                                    open.decision_seq,
                                    open.interaction_id,
                                    RejectionReasonCode::MismatchedPayloadKind,
                                    "expected Choose for mulligan",
                                );
                            }
                        }
                    }
                    DecisionAnswer::Cancel { .. } => {
                        return self.reject(
                            open.decision_seq,
                            open.interaction_id,
                            RejectionReasonCode::NotCancelable,
                            "mulligan prompt is not cancelable",
                        );
                    }
                    DecisionAnswer::Concede => unreachable!("handled above"),
                };

                match choice_id.0.as_str() {
                    "keep" => {
                        self.players[usize::from(actor_seat.0)].kept_hand = true;
                        pending.remove(&actor_seat);
                    }
                    "mulligan" => {
                        let p = &mut self.players[usize::from(actor_seat.0)];
                        if p.mulligans_taken >= MAX_MULLIGANS {
                            return self.reject(
                                open.decision_seq,
                                open.interaction_id,
                                RejectionReasonCode::ConstraintUnsatisfied,
                                "maximum mulligans reached",
                            );
                        }
                        p.mulligans_taken += 1;
                        let mut returned = std::mem::take(&mut p.hand);
                        for obj in &mut returned {
                            obj.move_zone();
                        }
                        p.library.extend(returned);
                        p.shuffle_epoch += 1;
                        shuffle_vec(&mut p.library, &mut self.rng_state);
                        for _ in 0..OPENING_HAND_SIZE {
                            if let Some(mut obj) = p.library.pop() {
                                obj.move_zone();
                                p.hand.push(obj);
                            }
                        }
                        self.push_event_all(&RedactedEvent::LibraryShuffled { owner: actor_seat });
                        let (decision_seq, interaction_id) = self.alloc_interaction(actor_seat);
                        pending.insert(
                            actor_seat,
                            OpenMulligan {
                                decision_seq,
                                interaction_id,
                            },
                        );
                    }
                    _ => {
                        return self.reject(
                            open.decision_seq,
                            open.interaction_id,
                            RejectionReasonCode::UnknownChoiceOrHandle,
                            format!("unknown mulligan choice '{}'", choice_id.0),
                        );
                    }
                }

                if pending.is_empty() {
                    self.start_turn(SeatId(0));
                } else {
                    self.stage = MockStage::PregameMulligan { pending };
                }
                self.emit_step_result(false, Vec::new())
            }
            MockStage::MainPriority {
                seat,
                decision_seq,
                interaction_id,
                actions,
            } => {
                if actor_seat != seat {
                    return self.reject(
                        decision_seq,
                        interaction_id,
                        RejectionReasonCode::UnauthorizedSeat,
                        "wrong seat for priority",
                    );
                }
                let choice_id = match answer {
                    DecisionAnswer::Submit {
                        interaction_id: ans_id,
                        payload,
                    } => {
                        if ans_id != interaction_id {
                            return self.reject(
                                decision_seq,
                                interaction_id,
                                RejectionReasonCode::StaleInteractionId,
                                "mismatched interaction_id",
                            );
                        }
                        match payload {
                            AnswerSpec::Choose { choice_id } => choice_id,
                            AnswerSpec::Modes { .. }
                            | AnswerSpec::Numbers { .. }
                            | AnswerSpec::Targets { .. }
                            | AnswerSpec::Amounts { .. }
                            | AnswerSpec::Mana(_)
                            | AnswerSpec::Objects { .. }
                            | AnswerSpec::Arrange { .. }
                            | AnswerSpec::Order { .. }
                            | AnswerSpec::Attackers { .. }
                            | AnswerSpec::Blockers { .. }
                            | AnswerSpec::CombatDamage { .. }
                            | AnswerSpec::Value { .. }
                            | AnswerSpec::MatchControl { .. } => {
                                return self.reject(
                                    decision_seq,
                                    interaction_id,
                                    RejectionReasonCode::MismatchedPayloadKind,
                                    "expected Choose for priority",
                                );
                            }
                        }
                    }
                    DecisionAnswer::Cancel { .. } => {
                        return self.reject(
                            decision_seq,
                            interaction_id,
                            RejectionReasonCode::NotCancelable,
                            "priority prompt is not cancelable",
                        );
                    }
                    DecisionAnswer::Concede => unreachable!("handled above"),
                };

                let Some(&action) = actions.get(&choice_id) else {
                    return self.reject(
                        decision_seq,
                        interaction_id,
                        RejectionReasonCode::UnknownChoiceOrHandle,
                        format!("unknown priority choice '{}'", choice_id.0),
                    );
                };

                let silent = self.execute_priority_action(seat, action);
                self.emit_step_result(false, silent)
            }
            MockStage::InFlightBurnTargets {
                seat,
                decision_seq,
                interaction_id,
                announcement_id: _,
                hand_obj_id,
                card,
                damage,
                mana_cost,
                targets,
            } => {
                if actor_seat != seat {
                    return self.reject(
                        decision_seq,
                        interaction_id,
                        RejectionReasonCode::UnauthorizedSeat,
                        "wrong seat for targets",
                    );
                }
                match answer {
                    DecisionAnswer::Cancel {
                        interaction_id: ans_id,
                    } => {
                        if ans_id != interaction_id {
                            return self.reject(
                                decision_seq,
                                interaction_id,
                                RejectionReasonCode::StaleInteractionId,
                                "mismatched interaction_id on cancel",
                            );
                        }
                        // CR 601.2i rollback: return to Priority with ZERO events emitted to opponent!
                        let silent = self.other_seats(seat);
                        self.open_main_priority(seat);
                        self.emit_step_result(false, silent)
                    }
                    DecisionAnswer::Submit {
                        interaction_id: ans_id,
                        payload,
                    } => {
                        if ans_id != interaction_id {
                            return self.reject(
                                decision_seq,
                                interaction_id,
                                RejectionReasonCode::StaleInteractionId,
                                "mismatched interaction_id",
                            );
                        }
                        let slots = match payload {
                            AnswerSpec::Targets { slots } => slots,
                            AnswerSpec::Choose { .. }
                            | AnswerSpec::Modes { .. }
                            | AnswerSpec::Numbers { .. }
                            | AnswerSpec::Amounts { .. }
                            | AnswerSpec::Mana(_)
                            | AnswerSpec::Objects { .. }
                            | AnswerSpec::Arrange { .. }
                            | AnswerSpec::Order { .. }
                            | AnswerSpec::Attackers { .. }
                            | AnswerSpec::Blockers { .. }
                            | AnswerSpec::CombatDamage { .. }
                            | AnswerSpec::Value { .. }
                            | AnswerSpec::MatchControl { .. } => {
                                return self.reject(
                                    decision_seq,
                                    interaction_id,
                                    RejectionReasonCode::MismatchedPayloadKind,
                                    "expected Targets payload",
                                );
                            }
                        };
                        let Some(first_slot) = slots.iter().find(|s| s.slot_id == 0) else {
                            return self.reject(
                                decision_seq,
                                interaction_id,
                                RejectionReasonCode::ConstraintUnsatisfied,
                                "missing target slot 0",
                            );
                        };
                        if first_slot.picks.len() != 1 {
                            return self.reject(
                                decision_seq,
                                interaction_id,
                                RejectionReasonCode::ConstraintUnsatisfied,
                                "burn spell requires exactly 1 target",
                            );
                        }
                        let Some(&target) = targets.get(&first_slot.picks[0]) else {
                            return self.reject(
                                decision_seq,
                                interaction_id,
                                RejectionReasonCode::UnknownChoiceOrHandle,
                                "unknown target choice_id",
                            );
                        };
                        self.commit_burn_spell(seat, hand_obj_id, &card, damage, mana_cost, target);
                        if !self.check_sba_and_finish() {
                            self.open_main_priority(seat);
                        }
                        self.emit_step_result(false, Vec::new())
                    }
                    DecisionAnswer::Concede => unreachable!("handled above"),
                }
            }
            MockStage::InFlightScryArrange {
                seat,
                decision_seq,
                interaction_id,
                hand_obj_id,
                card,
                mana_cost,
                looked_ids,
            } => {
                if actor_seat != seat {
                    return self.reject(
                        decision_seq,
                        interaction_id,
                        RejectionReasonCode::UnauthorizedSeat,
                        "wrong seat for scry",
                    );
                }
                let buckets = match answer {
                    DecisionAnswer::Submit {
                        interaction_id: ans_id,
                        payload,
                    } => {
                        if ans_id != interaction_id {
                            return self.reject(
                                decision_seq,
                                interaction_id,
                                RejectionReasonCode::StaleInteractionId,
                                "mismatched interaction_id",
                            );
                        }
                        match payload {
                            AnswerSpec::Arrange { buckets } => buckets,
                            AnswerSpec::Choose { .. }
                            | AnswerSpec::Modes { .. }
                            | AnswerSpec::Numbers { .. }
                            | AnswerSpec::Targets { .. }
                            | AnswerSpec::Amounts { .. }
                            | AnswerSpec::Mana(_)
                            | AnswerSpec::Objects { .. }
                            | AnswerSpec::Order { .. }
                            | AnswerSpec::Attackers { .. }
                            | AnswerSpec::Blockers { .. }
                            | AnswerSpec::CombatDamage { .. }
                            | AnswerSpec::Value { .. }
                            | AnswerSpec::MatchControl { .. } => {
                                return self.reject(
                                    decision_seq,
                                    interaction_id,
                                    RejectionReasonCode::MismatchedPayloadKind,
                                    "expected Arrange payload",
                                );
                            }
                        }
                    }
                    DecisionAnswer::Cancel { .. } => {
                        return self.reject(
                            decision_seq,
                            interaction_id,
                            RejectionReasonCode::NotCancelable,
                            "scry resolution cannot be canceled",
                        );
                    }
                    DecisionAnswer::Concede => unreachable!("handled above"),
                };

                // Map viewer handles back to looked object IDs and verify exact partition.
                let epoch = self.players[usize::from(seat.0)].shuffle_epoch;
                let mut handle_to_id: BTreeMap<ObjHandle, u64> = BTreeMap::new();
                for &id in &looked_ids {
                    if let Some(obj) = self.players[usize::from(seat.0)]
                        .library
                        .iter()
                        .find(|o| o.id == id)
                    {
                        handle_to_id.insert(self.viewer_handle(Some(seat), obj, epoch), id);
                    }
                }
                let mut top_ids = Vec::new();
                let mut bottom_ids = Vec::new();
                let mut seen = BTreeSet::new();
                for bucket in &buckets {
                    let target_vec = match bucket.bucket_id.as_str() {
                        "top" => &mut top_ids,
                        "bottom" => &mut bottom_ids,
                        other => {
                            return self.reject(
                                decision_seq,
                                interaction_id,
                                RejectionReasonCode::UnknownChoiceOrHandle,
                                format!("unknown arrange bucket '{other}'"),
                            );
                        }
                    };
                    for &handle in &bucket.cards {
                        let Some(&id) = handle_to_id.get(&handle) else {
                            return self.reject(
                                decision_seq,
                                interaction_id,
                                RejectionReasonCode::UnknownChoiceOrHandle,
                                "unknown card handle in arrange bucket",
                            );
                        };
                        if !seen.insert(id) {
                            return self.reject(
                                decision_seq,
                                interaction_id,
                                RejectionReasonCode::ConstraintUnsatisfied,
                                "duplicate card handle in arrange buckets",
                            );
                        }
                        target_vec.push(id);
                    }
                }
                if seen.len() != looked_ids.len() {
                    return self.reject(
                        decision_seq,
                        interaction_id,
                        RejectionReasonCode::ConstraintUnsatisfied,
                        "all looked cards must be partitioned across top/bottom",
                    );
                }

                self.finish_scry_spell(seat, hand_obj_id, &card, mana_cost, &top_ids, &bottom_ids);
                if !self.check_sba_and_finish() {
                    self.open_main_priority(seat);
                }
                self.emit_step_result(false, Vec::new())
            }
            MockStage::DeclareAttackers {
                seat,
                decision_seq,
                interaction_id,
                eligible_ids,
                defending_seats,
            } => {
                if actor_seat != seat {
                    return self.reject(
                        decision_seq,
                        interaction_id,
                        RejectionReasonCode::UnauthorizedSeat,
                        "wrong seat for attackers",
                    );
                }
                let attacks = match answer {
                    DecisionAnswer::Submit {
                        interaction_id: ans_id,
                        payload,
                    } => {
                        if ans_id != interaction_id {
                            return self.reject(
                                decision_seq,
                                interaction_id,
                                RejectionReasonCode::StaleInteractionId,
                                "mismatched interaction_id",
                            );
                        }
                        match payload {
                            AnswerSpec::Attackers { attacks, .. } => attacks,
                            AnswerSpec::Choose { .. }
                            | AnswerSpec::Modes { .. }
                            | AnswerSpec::Numbers { .. }
                            | AnswerSpec::Targets { .. }
                            | AnswerSpec::Amounts { .. }
                            | AnswerSpec::Mana(_)
                            | AnswerSpec::Objects { .. }
                            | AnswerSpec::Arrange { .. }
                            | AnswerSpec::Order { .. }
                            | AnswerSpec::Blockers { .. }
                            | AnswerSpec::CombatDamage { .. }
                            | AnswerSpec::Value { .. }
                            | AnswerSpec::MatchControl { .. } => {
                                return self.reject(
                                    decision_seq,
                                    interaction_id,
                                    RejectionReasonCode::MismatchedPayloadKind,
                                    "expected Attackers payload",
                                );
                            }
                        }
                    }
                    DecisionAnswer::Cancel { .. } => {
                        return self.reject(
                            decision_seq,
                            interaction_id,
                            RejectionReasonCode::NotCancelable,
                            "declare attackers is not cancelable",
                        );
                    }
                    DecisionAnswer::Concede => unreachable!("handled above"),
                };

                let Some(resolved) =
                    self.validate_attack_picks(seat, &eligible_ids, &defending_seats, &attacks)
                else {
                    return self.reject(
                        decision_seq,
                        interaction_id,
                        RejectionReasonCode::ConstraintUnsatisfied,
                        "illegal attacker handle or target",
                    );
                };

                self.commit_attackers(seat, resolved);
                self.emit_step_result(false, Vec::new())
            }
            MockStage::DeclareBlockers {
                attacker_seat,
                defender_seat,
                decision_seq,
                interaction_id,
                attacks,
                eligible_blocker_ids,
            } => {
                if actor_seat != defender_seat {
                    return self.reject(
                        decision_seq,
                        interaction_id,
                        RejectionReasonCode::UnauthorizedSeat,
                        "wrong seat for blockers",
                    );
                }
                let blocks = match answer {
                    DecisionAnswer::Submit {
                        interaction_id: ans_id,
                        payload,
                    } => {
                        if ans_id != interaction_id {
                            return self.reject(
                                decision_seq,
                                interaction_id,
                                RejectionReasonCode::StaleInteractionId,
                                "mismatched interaction_id",
                            );
                        }
                        match payload {
                            AnswerSpec::Blockers { blocks } => blocks,
                            AnswerSpec::Choose { .. }
                            | AnswerSpec::Modes { .. }
                            | AnswerSpec::Numbers { .. }
                            | AnswerSpec::Targets { .. }
                            | AnswerSpec::Amounts { .. }
                            | AnswerSpec::Mana(_)
                            | AnswerSpec::Objects { .. }
                            | AnswerSpec::Arrange { .. }
                            | AnswerSpec::Order { .. }
                            | AnswerSpec::Attackers { .. }
                            | AnswerSpec::CombatDamage { .. }
                            | AnswerSpec::Value { .. }
                            | AnswerSpec::MatchControl { .. } => {
                                return self.reject(
                                    decision_seq,
                                    interaction_id,
                                    RejectionReasonCode::MismatchedPayloadKind,
                                    "expected Blockers payload",
                                );
                            }
                        }
                    }
                    DecisionAnswer::Cancel { .. } => {
                        return self.reject(
                            decision_seq,
                            interaction_id,
                            RejectionReasonCode::NotCancelable,
                            "declare blockers is not cancelable",
                        );
                    }
                    DecisionAnswer::Concede => unreachable!("handled above"),
                };

                let resolved_blocks = match self.validate_block_picks(
                    attacker_seat,
                    defender_seat,
                    &attacks,
                    &eligible_blocker_ids,
                    &blocks,
                ) {
                    Ok(valid) => valid,
                    Err(detail) => {
                        return self.reject(
                            decision_seq,
                            interaction_id,
                            RejectionReasonCode::ConstraintUnsatisfied,
                            detail,
                        );
                    }
                };

                self.commit_blockers(attacker_seat, defender_seat, attacks, resolved_blocks);
                self.emit_step_result(false, Vec::new())
            }
            MockStage::AssignCombatDamage {
                attacker_seat,
                defender_seat,
                decision_seq,
                interaction_id,
                attacks,
                blocks,
                multi_blocked_attackers,
            } => {
                if actor_seat != attacker_seat {
                    return self.reject(
                        decision_seq,
                        interaction_id,
                        RejectionReasonCode::UnauthorizedSeat,
                        "wrong seat for combat damage assignment",
                    );
                }
                let splits = match answer {
                    DecisionAnswer::Submit {
                        interaction_id: ans_id,
                        payload,
                    } => {
                        if ans_id != interaction_id {
                            return self.reject(
                                decision_seq,
                                interaction_id,
                                RejectionReasonCode::StaleInteractionId,
                                "mismatched interaction_id",
                            );
                        }
                        match payload {
                            AnswerSpec::CombatDamage { sources } => sources,
                            AnswerSpec::Choose { .. }
                            | AnswerSpec::Modes { .. }
                            | AnswerSpec::Numbers { .. }
                            | AnswerSpec::Targets { .. }
                            | AnswerSpec::Amounts { .. }
                            | AnswerSpec::Mana(_)
                            | AnswerSpec::Objects { .. }
                            | AnswerSpec::Arrange { .. }
                            | AnswerSpec::Order { .. }
                            | AnswerSpec::Attackers { .. }
                            | AnswerSpec::Blockers { .. }
                            | AnswerSpec::Value { .. }
                            | AnswerSpec::MatchControl { .. } => {
                                return self.reject(
                                    decision_seq,
                                    interaction_id,
                                    RejectionReasonCode::MismatchedPayloadKind,
                                    "expected CombatDamage payload",
                                );
                            }
                        }
                    }
                    DecisionAnswer::Cancel { .. } => {
                        return self.reject(
                            decision_seq,
                            interaction_id,
                            RejectionReasonCode::NotCancelable,
                            "combat damage assignment is not cancelable",
                        );
                    }
                    DecisionAnswer::Concede => unreachable!("handled above"),
                };

                let custom_splits = match self.validate_damage_splits(
                    attacker_seat,
                    defender_seat,
                    &blocks,
                    &multi_blocked_attackers,
                    &splits,
                ) {
                    Ok(parsed) => parsed,
                    Err(detail) => {
                        return self.reject(
                            decision_seq,
                            interaction_id,
                            RejectionReasonCode::ConstraintUnsatisfied,
                            detail,
                        );
                    }
                };

                self.resolve_combat_damage(
                    attacker_seat,
                    defender_seat,
                    &attacks,
                    &blocks,
                    &custom_splits,
                );
                if !self.check_sba_and_finish() {
                    let next = self.next_active_seat(attacker_seat);
                    self.start_turn(next);
                }
                self.emit_step_result(false, Vec::new())
            }
            MockStage::Finished { .. } => self.reject(
                self.decision_seq,
                InteractionId(String::new()),
                RejectionReasonCode::StaleInteractionId,
                "game has already finished",
            ),
        }
    }

    fn start_turn(&mut self, seat: SeatId) {
        self.turn += 1;
        self.active_seat = seat;
        self.phase = PhaseKind::Beginning;
        self.step = StepKind::Untap;

        for player in &mut self.players {
            player.turn_history = TurnHistoryFacts {
                land_play_limit: 1,
                ..TurnHistoryFacts::default()
            };
            for perm in &mut player.battlefield {
                perm.damage_marked = 0;
                perm.attacking = None;
                perm.blocked_by.clear();
                perm.blocking.clear();
            }
        }

        self.push_event_all(&RedactedEvent::TurnBegan {
            turn: self.turn,
            active_seat: seat,
        });

        // Untap active player's permanents.
        let mut untapped_objs = Vec::new();
        for perm in &mut self.players[usize::from(seat.0)].battlefield {
            perm.summoning_sick = false;
            if perm.tapped {
                perm.tapped = false;
                untapped_objs.push(perm.obj.clone());
            }
        }
        for obj in untapped_objs {
            for viewer in self.all_viewers() {
                let handle = self.viewer_handle(viewer, &obj, 0);
                self.push_event_for(
                    viewer,
                    RedactedEvent::PermanentTappedChanged {
                        handle,
                        tapped: false,
                    },
                );
            }
        }

        // Draw step (skip turn 1 seat 0 draw like standard 2p Magic).
        self.step = StepKind::Draw;
        self.push_event_all(&RedactedEvent::StepChanged {
            phase: PhaseKind::Beginning,
            step: StepKind::Draw,
        });
        let skip_first_draw = self.turn == 1 && seat == SeatId(0);
        if !skip_first_draw && !self.draw_one(seat) {
            let _ = self.check_sba_and_finish();
            return;
        }

        self.phase = PhaseKind::PrecombatMain;
        self.step = StepKind::PrecombatMain;
        self.push_event_all(&RedactedEvent::StepChanged {
            phase: PhaseKind::PrecombatMain,
            step: StepKind::PrecombatMain,
        });
        self.open_main_priority(seat);
    }

    fn draw_one(&mut self, seat: SeatId) -> bool {
        let p = &mut self.players[usize::from(seat.0)];
        let Some(mut obj) = p.library.pop() else {
            p.status = PlayerStatus::Lost {
                reason: LossReasonTag::EmptyLibraryDraw,
            };
            self.push_event_all(&RedactedEvent::PlayerEliminated {
                seat,
                reason: LossReasonTag::EmptyLibraryDraw,
            });
            return false;
        };
        obj.move_zone();
        let drawn_card = obj.card.clone();
        p.turn_history.cards_drawn = p.turn_history.cards_drawn.saturating_add(1);
        p.hand.push(obj.clone());

        for viewer in self.all_viewers() {
            let is_owner = viewer == Some(seat);
            let to_handle = is_owner.then(|| self.viewer_handle(viewer, &obj, 0));
            let card = is_owner.then(|| drawn_card.clone());
            self.push_event_for(
                viewer,
                RedactedEvent::ZoneMove {
                    owner: seat,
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
                    to_handle,
                    card,
                    reason: MoveReasonTag::Draw,
                },
            );
        }
        true
    }

    fn open_main_priority(&mut self, seat: SeatId) {
        let (decision_seq, interaction_id) = self.alloc_interaction(seat);
        let p = &self.players[usize::from(seat.0)];
        let can_play_land = p.turn_history.lands_played < p.turn_history.land_play_limit;
        let untapped_mana = p.untapped_land_count();

        let mut actions = BTreeMap::new();
        actions.insert(ChoiceId("pass".to_owned()), PriorityAction::Pass);

        for (idx, obj) in p.hand.iter().enumerate() {
            let profile = card_profile(&obj.card);
            if profile.is_land && can_play_land {
                actions.insert(
                    ChoiceId(format!("play_land_{idx}")),
                    PriorityAction::PlayLand { obj_id: obj.id },
                );
            } else if !profile.is_land && untapped_mana >= profile.mana_cost {
                if let Some(damage) = profile.burn_damage {
                    actions.insert(
                        ChoiceId(format!("cast_{idx}")),
                        PriorityAction::CastBurn {
                            obj_id: obj.id,
                            damage,
                            mana_cost: profile.mana_cost,
                        },
                    );
                } else if let Some(scry_count) = profile.scry_count {
                    actions.insert(
                        ChoiceId(format!("cast_{idx}")),
                        PriorityAction::CastScry {
                            obj_id: obj.id,
                            scry_count,
                            mana_cost: profile.mana_cost,
                        },
                    );
                } else {
                    actions.insert(
                        ChoiceId(format!("cast_{idx}")),
                        PriorityAction::CastCreature {
                            obj_id: obj.id,
                            mana_cost: profile.mana_cost,
                        },
                    );
                }
            }
        }

        self.stage = MockStage::MainPriority {
            seat,
            decision_seq,
            interaction_id,
            actions,
        };
    }

    fn execute_priority_action(&mut self, seat: SeatId, action: PriorityAction) -> Vec<SeatId> {
        match action {
            PriorityAction::Pass => {
                self.begin_combat(seat);
                Vec::new()
            }
            PriorityAction::PlayLand { obj_id } => {
                let p = &mut self.players[usize::from(seat.0)];
                if let Some(pos) = p.hand.iter().position(|o| o.id == obj_id) {
                    let old_obj = p.hand[pos].clone();
                    let mut moved = p.hand.remove(pos);
                    moved.move_zone();
                    p.turn_history.lands_played += 1;
                    let card = moved.card.clone();
                    let new_obj = moved.clone();
                    p.battlefield.push(MockPerm {
                        obj: moved,
                        controller: seat,
                        controlled_since_turn: self.turn,
                        tapped: false,
                        summoning_sick: false,
                        damage_marked: 0,
                        attacking: None,
                        blocked_by: Vec::new(),
                        blocking: Vec::new(),
                    });
                    for viewer in self.all_viewers() {
                        let from_handle =
                            (viewer == Some(seat)).then(|| self.viewer_handle(viewer, &old_obj, 0));
                        let to_handle = Some(self.viewer_handle(viewer, &new_obj, 0));
                        self.push_event_for(
                            viewer,
                            RedactedEvent::ZoneMove {
                                owner: seat,
                                from: ZonePositionRef {
                                    zone: ZoneKind::Hand,
                                    position_from_top: None,
                                    position_from_bottom: None,
                                },
                                to: ZonePositionRef {
                                    zone: ZoneKind::Battlefield,
                                    position_from_top: None,
                                    position_from_bottom: None,
                                },
                                from_handle,
                                to_handle,
                                card: Some(card.clone()),
                                reason: MoveReasonTag::PlayLand,
                            },
                        );
                    }
                }
                self.open_main_priority(seat);
                Vec::new()
            }
            PriorityAction::CastBurn {
                obj_id,
                damage,
                mana_cost,
            } => {
                // Staged CR 601.2: enter `in_flight` without emitting events to opponents!
                let card = self.players[usize::from(seat.0)]
                    .hand
                    .iter()
                    .find(|o| o.id == obj_id)
                    .map_or_else(
                        || CardRef::normal("Lightning Bolt", None),
                        |o| o.card.clone(),
                    );
                let (decision_seq, interaction_id) = self.alloc_interaction(seat);
                let mut targets = BTreeMap::new();
                let mut idx = 0usize;
                for player in &self.players {
                    if player.status != PlayerStatus::Active {
                        continue;
                    }
                    targets.insert(
                        ChoiceId(format!("t_{idx}")),
                        InternalTarget::Player(player.seat),
                    );
                    idx += 1;
                    for perm in &player.battlefield {
                        if card_profile(&perm.obj.card).creature_pt.is_some() {
                            targets.insert(
                                ChoiceId(format!("t_{idx}")),
                                InternalTarget::Permanent {
                                    controller: player.seat,
                                    obj_id: perm.obj.id,
                                },
                            );
                            idx += 1;
                        }
                    }
                }
                self.stage = MockStage::InFlightBurnTargets {
                    seat,
                    decision_seq,
                    interaction_id,
                    announcement_id: format!("if_{decision_seq}"),
                    hand_obj_id: obj_id,
                    card,
                    damage,
                    mana_cost,
                    targets,
                };
                self.other_seats(seat)
            }
            PriorityAction::CastScry {
                obj_id,
                scry_count,
                mana_cost,
            } => {
                let p = &self.players[usize::from(seat.0)];
                let card = p
                    .hand
                    .iter()
                    .find(|o| o.id == obj_id)
                    .map_or_else(|| CardRef::normal("Opt", None), |o| o.card.clone());
                let top_count = scry_count.min(p.library.len());
                if top_count == 0 {
                    self.finish_scry_spell(seat, obj_id, &card, mana_cost, &[], &[]);
                    if !self.check_sba_and_finish() {
                        self.open_main_priority(seat);
                    }
                    return Vec::new();
                }
                let start = p.library.len() - top_count;
                // Top of library is the last element of `p.library`.
                let looked_ids: Vec<u64> = p.library[start..].iter().rev().map(|o| o.id).collect();
                let (decision_seq, interaction_id) = self.alloc_interaction(seat);
                self.stage = MockStage::InFlightScryArrange {
                    seat,
                    decision_seq,
                    interaction_id,
                    hand_obj_id: obj_id,
                    card,
                    mana_cost,
                    looked_ids,
                };
                self.other_seats(seat)
            }
            PriorityAction::CastCreature { obj_id, mana_cost } => {
                self.tap_lands_and_emit(seat, mana_cost);
                let p = &mut self.players[usize::from(seat.0)];
                if let Some(pos) = p.hand.iter().position(|o| o.id == obj_id) {
                    let old_obj = p.hand[pos].clone();
                    let mut stack_obj = p.hand.remove(pos);
                    stack_obj.move_zone();
                    let stack_snapshot = stack_obj.clone();
                    let mut perm_obj = stack_obj;
                    perm_obj.move_zone();
                    let perm_snapshot = perm_obj.clone();
                    let card = perm_obj.card.clone();
                    let has_haste = card_profile(&card).haste;
                    p.turn_history.spells_cast += 1;
                    p.turn_history.nonland_permanents_entered += 1;
                    p.battlefield.push(MockPerm {
                        obj: perm_obj,
                        controller: seat,
                        controlled_since_turn: self.turn,
                        tapped: false,
                        summoning_sick: !has_haste,
                        damage_marked: 0,
                        attacking: None,
                        blocked_by: Vec::new(),
                        blocking: Vec::new(),
                    });

                    for viewer in self.all_viewers() {
                        let from_handle =
                            (viewer == Some(seat)).then(|| self.viewer_handle(viewer, &old_obj, 0));
                        let stack_handle = self.viewer_handle(viewer, &stack_snapshot, 0);
                        let perm_handle = self.viewer_handle(viewer, &perm_snapshot, 0);
                        self.push_event_for(
                            viewer,
                            RedactedEvent::ZoneMove {
                                owner: seat,
                                from: ZonePositionRef {
                                    zone: ZoneKind::Hand,
                                    position_from_top: None,
                                    position_from_bottom: None,
                                },
                                to: ZonePositionRef {
                                    zone: ZoneKind::Stack,
                                    position_from_top: None,
                                    position_from_bottom: None,
                                },
                                from_handle,
                                to_handle: Some(stack_handle),
                                card: Some(card.clone()),
                                reason: MoveReasonTag::Cast,
                            },
                        );
                        self.push_event_for(
                            viewer,
                            RedactedEvent::SpellCastCommitted {
                                caster: seat,
                                stack_handle,
                                card: Some(card.clone()),
                                face_down: false,
                                cast_method: CastMethodTag::Normal,
                                from_zone: ZoneKind::Hand,
                            },
                        );
                        self.push_event_for(
                            viewer,
                            RedactedEvent::ZoneMove {
                                owner: seat,
                                from: ZonePositionRef {
                                    zone: ZoneKind::Stack,
                                    position_from_top: None,
                                    position_from_bottom: None,
                                },
                                to: ZonePositionRef {
                                    zone: ZoneKind::Battlefield,
                                    position_from_top: None,
                                    position_from_bottom: None,
                                },
                                from_handle: Some(stack_handle),
                                to_handle: Some(perm_handle),
                                card: Some(card.clone()),
                                reason: MoveReasonTag::Resolve,
                            },
                        );
                    }
                }
                self.open_main_priority(seat);
                Vec::new()
            }
        }
    }

    fn tap_lands_and_emit(&mut self, seat: SeatId, mana_cost: u32) {
        let tapped_ids = self.players[usize::from(seat.0)].tap_lands(mana_cost);
        let tapped_objs: Vec<MockObj> = self.players[usize::from(seat.0)]
            .battlefield
            .iter()
            .filter(|perm| tapped_ids.contains(&perm.obj.id))
            .map(|perm| perm.obj.clone())
            .collect();
        for obj in tapped_objs {
            for viewer in self.all_viewers() {
                let handle = self.viewer_handle(viewer, &obj, 0);
                self.push_event_for(
                    viewer,
                    RedactedEvent::PermanentTappedChanged {
                        handle,
                        tapped: true,
                    },
                );
            }
        }
    }

    fn commit_burn_spell(
        &mut self,
        seat: SeatId,
        hand_obj_id: u64,
        card: &CardRef,
        damage: u32,
        mana_cost: u32,
        target: InternalTarget,
    ) {
        self.tap_lands_and_emit(seat, mana_cost);
        let p = &mut self.players[usize::from(seat.0)];
        let Some(pos) = p.hand.iter().position(|o| o.id == hand_obj_id) else {
            return;
        };
        let old_obj = p.hand[pos].clone();
        let mut stack_obj = p.hand.remove(pos);
        stack_obj.move_zone();
        let stack_snapshot = stack_obj.clone();
        let mut gy_obj = stack_obj;
        gy_obj.move_zone();
        let gy_snapshot = gy_obj.clone();
        p.graveyard.push(gy_obj);
        p.turn_history.spells_cast += 1;
        p.turn_history.noncreature_spells_cast += 1;

        for viewer in self.all_viewers() {
            let from_handle =
                (viewer == Some(seat)).then(|| self.viewer_handle(viewer, &old_obj, 0));
            let stack_handle = self.viewer_handle(viewer, &stack_snapshot, 0);
            self.push_event_for(
                viewer,
                RedactedEvent::ZoneMove {
                    owner: seat,
                    from: ZonePositionRef {
                        zone: ZoneKind::Hand,
                        position_from_top: None,
                        position_from_bottom: None,
                    },
                    to: ZonePositionRef {
                        zone: ZoneKind::Stack,
                        position_from_top: None,
                        position_from_bottom: None,
                    },
                    from_handle,
                    to_handle: Some(stack_handle),
                    card: Some(card.clone()),
                    reason: MoveReasonTag::Cast,
                },
            );
            self.push_event_for(
                viewer,
                RedactedEvent::SpellCastCommitted {
                    caster: seat,
                    stack_handle,
                    card: Some(card.clone()),
                    face_down: false,
                    cast_method: CastMethodTag::Normal,
                    from_zone: ZoneKind::Hand,
                },
            );
        }

        // Apply spell damage to target.
        match target {
            InternalTarget::Player(target_seat) => {
                let signed = i32::try_from(damage).unwrap_or(i32::MAX);
                let tp = &mut self.players[usize::from(target_seat.0)];
                tp.life -= signed;
                let new_life = tp.life;
                tp.turn_history.life_lost = tp.turn_history.life_lost.saturating_add(damage);
                tp.turn_history.total_damage_taken =
                    tp.turn_history.total_damage_taken.saturating_add(damage);
                for viewer in self.all_viewers() {
                    let source_handle = self.viewer_handle(viewer, &stack_snapshot, 0);
                    self.push_event_for(
                        viewer,
                        RedactedEvent::DamageDealt {
                            source_handle,
                            target: TargetRef::Player { seat: target_seat },
                            amount: damage,
                            is_combat: false,
                            deathtouch: false,
                        },
                    );
                }
                self.push_event_all(&RedactedEvent::LifeChanged {
                    seat: target_seat,
                    delta: -signed,
                    new_life,
                    is_damage: true,
                    is_combat_damage: false,
                });
            }
            InternalTarget::Permanent { controller, obj_id } => {
                let perm_opt = self.players[usize::from(controller.0)]
                    .battlefield
                    .iter_mut()
                    .find(|perm| perm.obj.id == obj_id);
                if let Some(perm) = perm_opt {
                    perm.damage_marked = perm.damage_marked.saturating_add(damage);
                    let target_obj = perm.obj.clone();
                    for viewer in self.all_viewers() {
                        let source_handle = self.viewer_handle(viewer, &stack_snapshot, 0);
                        let target_handle = self.viewer_handle(viewer, &target_obj, 0);
                        self.push_event_for(
                            viewer,
                            RedactedEvent::DamageDealt {
                                source_handle,
                                target: TargetRef::Object {
                                    handle: target_handle,
                                },
                                amount: damage,
                                is_combat: false,
                                deathtouch: false,
                            },
                        );
                    }
                }
            }
        }

        for viewer in self.all_viewers() {
            let stack_handle = self.viewer_handle(viewer, &stack_snapshot, 0);
            let gy_handle = self.viewer_handle(viewer, &gy_snapshot, 0);
            self.push_event_for(
                viewer,
                RedactedEvent::ZoneMove {
                    owner: seat,
                    from: ZonePositionRef {
                        zone: ZoneKind::Stack,
                        position_from_top: None,
                        position_from_bottom: None,
                    },
                    to: ZonePositionRef {
                        zone: ZoneKind::Graveyard,
                        position_from_top: None,
                        position_from_bottom: None,
                    },
                    from_handle: Some(stack_handle),
                    to_handle: Some(gy_handle),
                    card: Some(card.clone()),
                    reason: MoveReasonTag::Resolve,
                },
            );
        }
    }

    fn finish_scry_spell(
        &mut self,
        seat: SeatId,
        hand_obj_id: u64,
        card: &CardRef,
        mana_cost: u32,
        top_ids: &[u64],
        bottom_ids: &[u64],
    ) {
        self.tap_lands_and_emit(seat, mana_cost);
        let p = &mut self.players[usize::from(seat.0)];
        if let Some(pos) = p.hand.iter().position(|o| o.id == hand_obj_id) {
            let old_obj = p.hand[pos].clone();
            let mut stack_obj = p.hand.remove(pos);
            stack_obj.move_zone();
            let stack_snapshot = stack_obj.clone();
            let mut gy_obj = stack_obj;
            gy_obj.move_zone();
            let gy_snapshot = gy_obj.clone();
            p.graveyard.push(gy_obj);
            p.turn_history.spells_cast += 1;
            p.turn_history.noncreature_spells_cast += 1;

            for viewer in self.all_viewers() {
                let from_handle =
                    (viewer == Some(seat)).then(|| self.viewer_handle(viewer, &old_obj, 0));
                let stack_handle = self.viewer_handle(viewer, &stack_snapshot, 0);
                let gy_handle = self.viewer_handle(viewer, &gy_snapshot, 0);
                self.push_event_for(
                    viewer,
                    RedactedEvent::ZoneMove {
                        owner: seat,
                        from: ZonePositionRef {
                            zone: ZoneKind::Hand,
                            position_from_top: None,
                            position_from_bottom: None,
                        },
                        to: ZonePositionRef {
                            zone: ZoneKind::Stack,
                            position_from_top: None,
                            position_from_bottom: None,
                        },
                        from_handle,
                        to_handle: Some(stack_handle),
                        card: Some(card.clone()),
                        reason: MoveReasonTag::Cast,
                    },
                );
                self.push_event_for(
                    viewer,
                    RedactedEvent::SpellCastCommitted {
                        caster: seat,
                        stack_handle,
                        card: Some(card.clone()),
                        face_down: false,
                        cast_method: CastMethodTag::Normal,
                        from_zone: ZoneKind::Hand,
                    },
                );
                self.push_event_for(
                    viewer,
                    RedactedEvent::ZoneMove {
                        owner: seat,
                        from: ZonePositionRef {
                            zone: ZoneKind::Stack,
                            position_from_top: None,
                            position_from_bottom: None,
                        },
                        to: ZonePositionRef {
                            zone: ZoneKind::Graveyard,
                            position_from_top: None,
                            position_from_bottom: None,
                        },
                        from_handle: Some(stack_handle),
                        to_handle: Some(gy_handle),
                        card: Some(card.clone()),
                        reason: MoveReasonTag::Resolve,
                    },
                );
            }
        }

        // Apply Scry reorder to library (`library.last()` is top, `library[0]` is bottom).
        if !top_ids.is_empty() || !bottom_ids.is_empty() {
            let p = &mut self.players[usize::from(seat.0)];
            let mut extracted = BTreeMap::new();
            let mut remaining = Vec::with_capacity(p.library.len());
            for obj in p.library.drain(..) {
                if top_ids.contains(&obj.id) || bottom_ids.contains(&obj.id) {
                    extracted.insert(obj.id, obj);
                } else {
                    remaining.push(obj);
                }
            }
            let mut new_lib = Vec::with_capacity(remaining.len() + extracted.len());
            let mut known_bottom = Vec::new();
            for &id in bottom_ids {
                if let Some(obj) = extracted.remove(&id) {
                    known_bottom.push(obj.card.clone());
                    new_lib.push(obj);
                }
            }
            new_lib.extend(remaining);
            let mut known_top = Vec::new();
            // `top_ids[0]` is very top -> push in reverse onto `new_lib`.
            for &id in top_ids.iter().rev() {
                if let Some(obj) = extracted.remove(&id) {
                    known_top.push(obj.card.clone());
                    new_lib.push(obj);
                }
            }
            known_top.reverse();
            p.library = new_lib;
            p.shuffle_epoch += 1;

            let top_count = u32::try_from(known_top.len()).unwrap_or(u32::MAX);
            let bottom_count = u32::try_from(known_bottom.len()).unwrap_or(u32::MAX);
            for viewer in self.all_viewers() {
                let is_chooser = viewer == Some(seat);
                self.push_event_for(
                    viewer,
                    RedactedEvent::LibraryReordered {
                        owner: seat,
                        chooser: seat,
                        top_count,
                        bottom_count,
                        known_top: is_chooser.then(|| known_top.clone()),
                        known_bottom: is_chooser.then(|| known_bottom.clone()),
                    },
                );
            }
        }

        // Draw 1 card from Opt.
        let _ = self.draw_one(seat);
    }

    fn begin_combat(&mut self, seat: SeatId) {
        self.phase = PhaseKind::Combat;
        self.step = StepKind::DeclareAttackers;
        self.push_event_all(&RedactedEvent::StepChanged {
            phase: PhaseKind::Combat,
            step: StepKind::DeclareAttackers,
        });

        let eligible_ids: Vec<u64> = self.players[usize::from(seat.0)]
            .battlefield
            .iter()
            .filter(|perm| {
                card_profile(&perm.obj.card).creature_pt.is_some()
                    && !perm.tapped
                    && !perm.summoning_sick
            })
            .map(|perm| perm.obj.id)
            .collect();
        let defending_seats: Vec<SeatId> = self
            .players
            .iter()
            .filter(|p| p.seat != seat && p.status == PlayerStatus::Active)
            .map(|p| p.seat)
            .collect();

        if eligible_ids.is_empty() || defending_seats.is_empty() {
            let next = self.next_active_seat(seat);
            self.start_turn(next);
            return;
        }

        let (decision_seq, interaction_id) = self.alloc_interaction(seat);
        self.stage = MockStage::DeclareAttackers {
            seat,
            decision_seq,
            interaction_id,
            eligible_ids,
            defending_seats,
        };
    }

    fn validate_attack_picks(
        &self,
        seat: SeatId,
        eligible_ids: &[u64],
        defending_seats: &[SeatId],
        picks: &[AttackPick],
    ) -> Option<Vec<(u64, AttackTargetRef)>> {
        let mut handle_to_id = BTreeMap::new();
        for perm in &self.players[usize::from(seat.0)].battlefield {
            if eligible_ids.contains(&perm.obj.id) {
                handle_to_id.insert(self.viewer_handle(Some(seat), &perm.obj, 0), perm.obj.id);
            }
        }
        let mut seen = BTreeSet::new();
        let mut out = Vec::with_capacity(picks.len());
        for pick in picks {
            let &obj_id = handle_to_id.get(&pick.attacker)?;
            if !seen.insert(obj_id) {
                return None;
            }
            match pick.target {
                AttackTargetRef::Player { seat: def } if defending_seats.contains(&def) => {
                    out.push((obj_id, pick.target));
                }
                AttackTargetRef::Player { .. }
                | AttackTargetRef::Planeswalker { .. }
                | AttackTargetRef::Battle { .. } => return None,
            }
        }
        Some(out)
    }

    fn commit_attackers(&mut self, seat: SeatId, attacks: Vec<(u64, AttackTargetRef)>) {
        if attacks.is_empty() {
            let next = self.next_active_seat(seat);
            self.start_turn(next);
            return;
        }

        let attack_count = u32::try_from(attacks.len()).unwrap_or(u32::MAX);
        self.players[usize::from(seat.0)]
            .turn_history
            .attackers_declared_count += attack_count;

        let mut attack_objs = Vec::with_capacity(attacks.len());
        for &(obj_id, target) in &attacks {
            if let Some(perm) = self.players[usize::from(seat.0)]
                .battlefield
                .iter_mut()
                .find(|perm| perm.obj.id == obj_id)
            {
                perm.tapped = true;
                perm.attacking = Some(target);
                attack_objs.push((perm.obj.clone(), target));
            }
        }

        for viewer in self.all_viewers() {
            let facts: Vec<DeclaredAttackFact> = attack_objs
                .iter()
                .map(|(obj, target)| DeclaredAttackFact {
                    attacker: self.viewer_handle(viewer, obj, 0),
                    target: *target,
                })
                .collect();
            self.push_event_for(
                viewer,
                RedactedEvent::AttackersDeclared {
                    active_seat: seat,
                    attacks: facts,
                },
            );
        }

        // Determine defending player from first attack target.
        let defender_seat = match attacks[0].1 {
            AttackTargetRef::Player { seat: def } => def,
            AttackTargetRef::Planeswalker { .. } | AttackTargetRef::Battle { .. } => {
                self.next_active_seat(seat)
            }
        };

        self.step = StepKind::DeclareBlockers;
        self.push_event_all(&RedactedEvent::StepChanged {
            phase: PhaseKind::Combat,
            step: StepKind::DeclareBlockers,
        });

        let eligible_blocker_ids: Vec<u64> = self.players[usize::from(defender_seat.0)]
            .battlefield
            .iter()
            .filter(|perm| card_profile(&perm.obj.card).creature_pt.is_some() && !perm.tapped)
            .map(|perm| perm.obj.id)
            .collect();

        if eligible_blocker_ids.is_empty() {
            self.resolve_combat_damage(seat, defender_seat, &attacks, &[], &BTreeMap::new());
            if !self.check_sba_and_finish() {
                let next = self.next_active_seat(seat);
                self.start_turn(next);
            }
            return;
        }

        let (decision_seq, interaction_id) = self.alloc_interaction(defender_seat);
        self.stage = MockStage::DeclareBlockers {
            attacker_seat: seat,
            defender_seat,
            decision_seq,
            interaction_id,
            attacks,
            eligible_blocker_ids,
        };
    }

    fn validate_block_picks(
        &self,
        attacker_seat: SeatId,
        defender_seat: SeatId,
        attacks: &[(u64, AttackTargetRef)],
        eligible_blocker_ids: &[u64],
        picks: &[BlockPick],
    ) -> Result<Vec<(u64, Vec<u64>)>, String> {
        let mut blocker_map = BTreeMap::new();
        for perm in &self.players[usize::from(defender_seat.0)].battlefield {
            if eligible_blocker_ids.contains(&perm.obj.id) {
                blocker_map.insert(
                    self.viewer_handle(Some(defender_seat), &perm.obj, 0),
                    perm.obj.id,
                );
            }
        }
        let mut attacker_map = BTreeMap::new();
        for &(att_id, _) in attacks {
            if let Some(perm) = self.players[usize::from(attacker_seat.0)]
                .battlefield
                .iter()
                .find(|p| p.obj.id == att_id)
            {
                attacker_map.insert(
                    self.viewer_handle(Some(defender_seat), &perm.obj, 0),
                    att_id,
                );
            }
        }

        let mut seen_blockers = BTreeSet::new();
        let mut blockers_per_attacker: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
        for pick in picks {
            let Some(&blocker_id) = blocker_map.get(&pick.blocker) else {
                return Err("unknown or ineligible blocker handle".to_owned());
            };
            if !seen_blockers.insert(blocker_id) {
                return Err("duplicate blocker entry".to_owned());
            }
            if pick.attackers.len() > 1 {
                return Err("blocker may block at most 1 attacker".to_owned());
            }
            for &att_handle in &pick.attackers {
                let Some(&att_id) = attacker_map.get(&att_handle) else {
                    return Err("blocker referenced unknown attacker".to_owned());
                };
                blockers_per_attacker
                    .entry(att_id)
                    .or_default()
                    .push(blocker_id);
            }
        }

        // Enforce Menace (`min_blockers_if_blocked == 2`).
        for (&att_id, assigned) in &blockers_per_attacker {
            if let Some(perm) = self.players[usize::from(attacker_seat.0)]
                .battlefield
                .iter()
                .find(|p| p.obj.id == att_id)
                && card_profile(&perm.obj.card).menace
                && assigned.len() < 2
            {
                return Err(format!(
                    "attacker {} has menace and cannot be blocked by a single creature",
                    perm.obj.card.face_name
                ));
            }
        }

        Ok(blockers_per_attacker.into_iter().collect())
    }

    fn commit_blockers(
        &mut self,
        attacker_seat: SeatId,
        defender_seat: SeatId,
        attacks: Vec<(u64, AttackTargetRef)>,
        blocks: Vec<(u64, Vec<u64>)>,
    ) {
        let mut block_pairs = Vec::new();
        for (att_id, blocker_ids) in &blocks {
            if let Some(att_perm) = self.players[usize::from(attacker_seat.0)]
                .battlefield
                .iter_mut()
                .find(|p| p.obj.id == *att_id)
            {
                att_perm.blocked_by.clone_from(blocker_ids);
                let att_obj = att_perm.obj.clone();
                for &b_id in blocker_ids {
                    if let Some(b_perm) = self.players[usize::from(defender_seat.0)]
                        .battlefield
                        .iter_mut()
                        .find(|p| p.obj.id == b_id)
                    {
                        b_perm.blocking.push(*att_id);
                        block_pairs.push((b_perm.obj.clone(), att_obj.clone()));
                    }
                }
            }
        }

        for viewer in self.all_viewers() {
            let facts: Vec<DeclaredBlockFact> = block_pairs
                .iter()
                .map(|(b_obj, a_obj)| DeclaredBlockFact {
                    blocker: self.viewer_handle(viewer, b_obj, 0),
                    attacker: self.viewer_handle(viewer, a_obj, 0),
                })
                .collect();
            self.push_event_for(
                viewer,
                RedactedEvent::BlockersDeclared {
                    defending_seat: defender_seat,
                    blocks: facts,
                },
            );
        }

        let multi_blocked: Vec<u64> = blocks
            .iter()
            .filter_map(|(att_id, b_ids)| (b_ids.len() >= 2).then_some(*att_id))
            .collect();

        self.step = StepKind::CombatDamage;
        self.push_event_all(&RedactedEvent::StepChanged {
            phase: PhaseKind::Combat,
            step: StepKind::CombatDamage,
        });

        if !multi_blocked.is_empty() && self.combat_damage_mode == CombatDamageMode::Manual {
            let (decision_seq, interaction_id) = self.alloc_interaction(attacker_seat);
            self.stage = MockStage::AssignCombatDamage {
                attacker_seat,
                defender_seat,
                decision_seq,
                interaction_id,
                attacks,
                blocks,
                multi_blocked_attackers: multi_blocked,
            };
            return;
        }

        self.resolve_combat_damage(
            attacker_seat,
            defender_seat,
            &attacks,
            &blocks,
            &BTreeMap::new(),
        );
        if !self.check_sba_and_finish() {
            let next = self.next_active_seat(attacker_seat);
            self.start_turn(next);
        }
    }

    fn validate_damage_splits(
        &self,
        attacker_seat: SeatId,
        defender_seat: SeatId,
        blocks: &[(u64, Vec<u64>)],
        multi_blocked: &[u64],
        splits: &[SourceDamageSplit],
    ) -> Result<BTreeMap<u64, Vec<(u64, u32)>>, String> {
        let mut out = BTreeMap::new();
        for &att_id in multi_blocked {
            let att_perm = self.players[usize::from(attacker_seat.0)]
                .battlefield
                .iter()
                .find(|p| p.obj.id == att_id)
                .ok_or_else(|| "missing attacking creature".to_owned())?;
            let att_handle = self.viewer_handle(Some(attacker_seat), &att_perm.obj, 0);
            let total_power = u32::try_from(
                card_profile(&att_perm.obj.card)
                    .creature_pt
                    .map_or(0, |(p, _)| p.max(0)),
            )
            .unwrap_or(0);
            let split = splits
                .iter()
                .find(|s| s.source == att_handle)
                .ok_or_else(|| "missing damage split for multi-blocked attacker".to_owned())?;
            let blocker_ids = blocks
                .iter()
                .find(|(id, _)| *id == att_id)
                .map_or(&[][..], |(_, b)| b.as_slice());
            let mut sum = 0u32;
            let mut resolved = Vec::new();
            for &(target, amount) in &split.assignments {
                let TargetRef::Object { handle } = target else {
                    return Err("blocked non-trample attacker must assign to blockers".to_owned());
                };
                let b_id = blocker_ids
                    .iter()
                    .copied()
                    .find(|&bid| {
                        self.players[usize::from(defender_seat.0)]
                            .battlefield
                            .iter()
                            .find(|p| p.obj.id == bid)
                            .is_some_and(|bp| {
                                self.viewer_handle(Some(attacker_seat), &bp.obj, 0) == handle
                            })
                    })
                    .ok_or_else(|| "damage assigned to unknown blocker".to_owned())?;
                sum = sum.saturating_add(amount);
                resolved.push((b_id, amount));
            }
            if sum != total_power {
                return Err(format!(
                    "combat damage sum {sum} must equal attacker power {total_power}"
                ));
            }
            out.insert(att_id, resolved);
        }
        Ok(out)
    }

    fn resolve_combat_damage(
        &mut self,
        attacker_seat: SeatId,
        defender_seat: SeatId,
        attacks: &[(u64, AttackTargetRef)],
        blocks: &[(u64, Vec<u64>)],
        custom_splits: &BTreeMap<u64, Vec<(u64, u32)>>,
    ) {
        let mut blocker_damage_taken: BTreeMap<u64, u32> = BTreeMap::new();
        let mut attacker_damage_taken: BTreeMap<u64, u32> = BTreeMap::new();
        let mut player_damage: BTreeMap<SeatId, u32> = BTreeMap::new();

        for &(att_id, target) in attacks {
            let Some(att_perm) = self.players[usize::from(attacker_seat.0)]
                .battlefield
                .iter()
                .find(|p| p.obj.id == att_id)
            else {
                continue;
            };
            let power = u32::try_from(
                card_profile(&att_perm.obj.card)
                    .creature_pt
                    .map_or(0, |(p, _)| p.max(0)),
            )
            .unwrap_or(0);
            if let Some((_, blocker_ids)) = blocks.iter().find(|(id, _)| *id == att_id)
                && !blocker_ids.is_empty()
            {
                if let Some(split) = custom_splits.get(&att_id) {
                    for &(b_id, amt) in split {
                        *blocker_damage_taken.entry(b_id).or_insert(0) += amt;
                    }
                } else {
                    *blocker_damage_taken.entry(blocker_ids[0]).or_insert(0) += power;
                }
                for &b_id in blocker_ids {
                    if let Some(b_perm) = self.players[usize::from(defender_seat.0)]
                        .battlefield
                        .iter()
                        .find(|p| p.obj.id == b_id)
                    {
                        let b_pow = u32::try_from(
                            card_profile(&b_perm.obj.card)
                                .creature_pt
                                .map_or(0, |(p, _)| p.max(0)),
                        )
                        .unwrap_or(0);
                        *attacker_damage_taken.entry(att_id).or_insert(0) += b_pow;
                    }
                }
            } else if let AttackTargetRef::Player { seat: def } = target {
                *player_damage.entry(def).or_insert(0) += power;
            }
        }

        for (def_seat, dmg) in player_damage {
            if dmg == 0 {
                continue;
            }
            let signed = i32::try_from(dmg).unwrap_or(i32::MAX);
            let dp = &mut self.players[usize::from(def_seat.0)];
            dp.life -= signed;
            let new_life = dp.life;
            dp.turn_history.life_lost = dp.turn_history.life_lost.saturating_add(dmg);
            dp.turn_history.total_damage_taken =
                dp.turn_history.total_damage_taken.saturating_add(dmg);
            dp.turn_history.combat_damage_taken =
                dp.turn_history.combat_damage_taken.saturating_add(dmg);
            self.push_event_all(&RedactedEvent::LifeChanged {
                seat: def_seat,
                delta: -signed,
                new_life,
                is_damage: true,
                is_combat_damage: true,
            });
        }

        for (b_id, dmg) in blocker_damage_taken {
            if let Some(perm) = self.players[usize::from(defender_seat.0)]
                .battlefield
                .iter_mut()
                .find(|p| p.obj.id == b_id)
            {
                perm.damage_marked = perm.damage_marked.saturating_add(dmg);
            }
        }
        for (a_id, dmg) in attacker_damage_taken {
            if let Some(perm) = self.players[usize::from(attacker_seat.0)]
                .battlefield
                .iter_mut()
                .find(|p| p.obj.id == a_id)
            {
                perm.damage_marked = perm.damage_marked.saturating_add(dmg);
            }
        }
    }

    fn check_sba_and_finish(&mut self) -> bool {
        // Destroy creatures with lethal damage.
        for seat_idx in 0..self.players.len() {
            let seat = SeatId(u8::try_from(seat_idx).unwrap_or(0));
            let mut died = Vec::new();
            let mut survived = Vec::new();
            for perm in self.players[seat_idx].battlefield.drain(..) {
                let lethal = card_profile(&perm.obj.card)
                    .creature_pt
                    .is_some_and(|(_, t)| {
                        i32::try_from(perm.damage_marked).unwrap_or(i32::MAX) >= t
                    });
                if lethal {
                    died.push(perm.obj);
                } else {
                    survived.push(perm);
                }
            }
            self.players[seat_idx].battlefield = survived;
            for old_obj in died {
                let mut gy_obj = old_obj.clone();
                gy_obj.move_zone();
                let card = gy_obj.card.clone();
                self.players[seat_idx].graveyard.push(gy_obj.clone());
                self.players[seat_idx].turn_history.creatures_died += 1;
                for viewer in self.all_viewers() {
                    let from_handle = Some(self.viewer_handle(viewer, &old_obj, 0));
                    let to_handle = Some(self.viewer_handle(viewer, &gy_obj, 0));
                    self.push_event_for(
                        viewer,
                        RedactedEvent::ZoneMove {
                            owner: seat,
                            from: ZonePositionRef {
                                zone: ZoneKind::Battlefield,
                                position_from_top: None,
                                position_from_bottom: None,
                            },
                            to: ZonePositionRef {
                                zone: ZoneKind::Graveyard,
                                position_from_top: None,
                                position_from_bottom: None,
                            },
                            from_handle,
                            to_handle,
                            card: Some(card.clone()),
                            reason: MoveReasonTag::StateBasedAction,
                        },
                    );
                }
            }
        }

        // Check player life <= 0.
        for seat_idx in 0..self.players.len() {
            if self.players[seat_idx].status == PlayerStatus::Active
                && self.players[seat_idx].life <= 0
            {
                let seat = self.players[seat_idx].seat;
                self.players[seat_idx].status = PlayerStatus::Lost {
                    reason: LossReasonTag::LifeZero,
                };
                self.push_event_all(&RedactedEvent::PlayerEliminated {
                    seat,
                    reason: LossReasonTag::LifeZero,
                });
            }
        }

        let alive: Vec<SeatId> = self
            .players
            .iter()
            .filter(|p| p.status == PlayerStatus::Active)
            .map(|p| p.seat)
            .collect();
        if alive.len() <= 1 {
            let reason = if alive.is_empty() {
                TerminalReason::Draw
            } else {
                TerminalReason::RulesOutcome
            };
            self.stage = MockStage::Finished {
                winners: alive,
                reason,
            };
            return true;
        }
        false
    }

    fn other_seats(&self, seat: SeatId) -> Vec<SeatId> {
        self.players
            .iter()
            .filter(|p| p.seat != seat)
            .map(|p| p.seat)
            .collect()
    }

    fn next_active_seat(&self, current: SeatId) -> SeatId {
        let n = self.players.len();
        for offset in 1..=n {
            let idx = (usize::from(current.0) + offset) % n;
            if self.players[idx].status == PlayerStatus::Active {
                return self.players[idx].seat;
            }
        }
        current
    }

    fn project_observation(&self, viewer: Option<SeatId>) -> SeatObservation {
        let in_flight = match &self.stage {
            MockStage::InFlightBurnTargets {
                seat,
                announcement_id,
                hand_obj_id,
                card,
                ..
            } if viewer == Some(*seat) => {
                let source_handle = self.players[usize::from(seat.0)]
                    .hand
                    .iter()
                    .find(|o| o.id == *hand_obj_id)
                    .map(|o| self.viewer_handle(viewer, o, 0));
                Some(InFlightAnnouncement {
                    announcement_id: announcement_id.clone(),
                    source_handle,
                    card: Some(card.clone()),
                    cast_method: Some(CastMethodTag::Normal),
                })
            }
            MockStage::PregameMulligan { .. }
            | MockStage::MainPriority { .. }
            | MockStage::InFlightBurnTargets { .. }
            | MockStage::InFlightScryArrange { .. }
            | MockStage::DeclareAttackers { .. }
            | MockStage::DeclareBlockers { .. }
            | MockStage::AssignCombatDamage { .. }
            | MockStage::Finished { .. } => None,
        };

        let priority_seat = match &self.stage {
            MockStage::MainPriority { seat, .. } | MockStage::InFlightBurnTargets { seat, .. } => {
                Some(*seat)
            }
            MockStage::PregameMulligan { .. }
            | MockStage::InFlightScryArrange { .. }
            | MockStage::DeclareAttackers { .. }
            | MockStage::DeclareBlockers { .. }
            | MockStage::AssignCombatDamage { .. }
            | MockStage::Finished { .. } => None,
        };

        let players = self
            .players
            .iter()
            .map(|p| {
                let is_self = viewer == Some(p.seat);
                let hand = is_self.then(|| {
                    p.hand
                        .iter()
                        .map(|obj| ZoneObjectView {
                            handle: self.viewer_handle(viewer, obj, 0),
                            owner: obj.owner,
                            card: Some(obj.card.clone()),
                            face_down: false,
                            counters: BTreeMap::new(),
                            play_permissions: Vec::new(),
                            commander_cast_count: None,
                        })
                        .collect()
                });
                let mut known_hand_cards = if is_self {
                    Vec::new()
                } else {
                    p.known_hand_cards.clone()
                };
                known_hand_cards.sort();

                let battlefield = p
                    .battlefield
                    .iter()
                    .map(|perm| {
                        let blocked_by = perm
                            .blocked_by
                            .iter()
                            .filter_map(|&bid| self.find_perm_handle(viewer, bid))
                            .collect();
                        let blocking = perm
                            .blocking
                            .iter()
                            .filter_map(|&aid| self.find_perm_handle(viewer, aid))
                            .collect();
                        PermanentView {
                            handle: self.viewer_handle(viewer, &perm.obj, 0),
                            owner: perm.obj.owner,
                            controller: perm.controller,
                            controlled_since_turn: perm.controlled_since_turn,
                            card: Some(perm.obj.card.clone()),
                            copiable_card: None,
                            derived: derived_characteristics(&perm.obj.card),
                            counters: BTreeMap::new(),
                            modifiers_summary: Vec::new(),
                            attached_to: None,
                            paired_with: None,
                            linked_objects: Vec::new(),
                            chosen_values: Vec::new(),
                            attacking: perm.attacking,
                            became_blocked: !perm.blocked_by.is_empty(),
                            blocked_by,
                            blocking,
                            dealt_first_strike_damage: false,
                            band_id: None,
                            tapped: perm.tapped,
                            summoning_sick: perm.summoning_sick,
                            face_down: false,
                            is_token: false,
                            is_copy: false,
                            phased_out: false,
                            transformed: false,
                            flipped: false,
                            damage_marked: perm.damage_marked,
                            deathtouch_damage_marked: false,
                        }
                    })
                    .collect();

                let graveyard = p
                    .graveyard
                    .iter()
                    .map(|obj| ZoneObjectView {
                        handle: self.viewer_handle(viewer, obj, 0),
                        owner: obj.owner,
                        card: Some(obj.card.clone()),
                        face_down: false,
                        counters: BTreeMap::new(),
                        play_permissions: Vec::new(),
                        commander_cast_count: None,
                    })
                    .collect();

                PlayerView {
                    seat: p.seat,
                    status: p.status,
                    controlled_by: p.seat,
                    life: p.life,
                    starting_life: p.starting_life,
                    counters: BTreeMap::new(),
                    designations: Vec::new(),
                    mana_pool: ManaPoolView::default(),
                    hand_count: u32::try_from(p.hand.len()).unwrap_or(u32::MAX),
                    library_count: u32::try_from(p.library.len()).unwrap_or(u32::MAX),
                    sideboard_count: 0,
                    hand,
                    known_hand_cards,
                    known_library: Vec::new(),
                    battlefield,
                    graveyard,
                    exile: Vec::new(),
                    command: Vec::new(),
                    commander_damage_taken: BTreeMap::new(),
                    turn_history: p.turn_history,
                }
            })
            .collect();

        SeatObservation {
            viewer,
            turn: self.turn,
            active_seat: self.active_seat,
            priority_seat,
            phase: self.phase,
            step: self.step,
            passed_priority_seats: Vec::new(),
            day_night: DayNightState::Neither,
            extra_turns_queued: Vec::new(),
            in_flight,
            players,
            stack: Vec::new(),
            lki_objects: Vec::new(),
            global_effects: Vec::new(),
            extensions: BTreeMap::new(),
        }
    }

    fn find_perm_handle(&self, viewer: Option<SeatId>, obj_id: u64) -> Option<ObjHandle> {
        for p in &self.players {
            if let Some(perm) = p.battlefield.iter().find(|perm| perm.obj.id == obj_id) {
                return Some(self.viewer_handle(viewer, &perm.obj, 0));
            }
        }
        None
    }

    fn build_prompts(&self) -> Vec<DecisionPrompt> {
        match &self.stage {
            MockStage::PregameMulligan { pending } => pending
                .iter()
                .map(|(&seat, open)| {
                    let mut options = vec![ActionOption {
                        choice_id: ChoiceId("keep".to_owned()),
                        semantic: CandidateSemantic {
                            action: Some(ActionCode::Accept),
                            boolean_value: Some(true),
                            ..CandidateSemantic::default()
                        },
                    }];
                    if self.players[usize::from(seat.0)].mulligans_taken < MAX_MULLIGANS {
                        options.push(ActionOption {
                            choice_id: ChoiceId("mulligan".to_owned()),
                            semantic: CandidateSemantic {
                                action: Some(ActionCode::Decline),
                                boolean_value: Some(false),
                                ..CandidateSemantic::default()
                            },
                        });
                    }
                    DecisionPrompt {
                        decision_seq: open.decision_seq,
                        interaction_id: open.interaction_id.clone(),
                        affected_seat: seat,
                        controller_seat: seat,
                        slot_kind: PromptSlotKind::SimultaneousMulligan,
                        purpose: DecisionPurpose::MulliganKeepOrToss,
                        source_handle: None,
                        source_card: None,
                        can_cancel: false,
                        cancel_only: false,
                        spec: PromptSpec::SelectAction { options },
                        extensions: BTreeMap::new(),
                    }
                })
                .collect(),
            MockStage::MainPriority {
                seat,
                decision_seq,
                interaction_id,
                actions,
            } => {
                let p = &self.players[usize::from(seat.0)];
                let options = actions
                    .iter()
                    .map(|(choice_id, act)| {
                        let semantic = match act {
                            PriorityAction::Pass => CandidateSemantic {
                                action: Some(ActionCode::PassPriority),
                                ..CandidateSemantic::default()
                            },
                            PriorityAction::PlayLand { obj_id } => {
                                let obj = p.hand.iter().find(|o| o.id == *obj_id);
                                CandidateSemantic {
                                    action: Some(ActionCode::PlayLand),
                                    source_handle: obj
                                        .map(|o| self.viewer_handle(Some(*seat), o, 0)),
                                    card: obj.map(|o| o.card.clone()),
                                    ..CandidateSemantic::default()
                                }
                            }
                            PriorityAction::CastBurn {
                                obj_id, mana_cost, ..
                            } => {
                                let obj = p.hand.iter().find(|o| o.id == *obj_id);
                                CandidateSemantic {
                                    action: Some(ActionCode::CastSpell),
                                    cast_method: Some(CastMethodTag::Normal),
                                    source_handle: obj
                                        .map(|o| self.viewer_handle(Some(*seat), o, 0)),
                                    card: obj.map(|o| o.card.clone()),
                                    intents: vec![IntentCode::Damage],
                                    mana_cost_hint: Some(format!("{{{mana_cost}}}")),
                                    ..CandidateSemantic::default()
                                }
                            }
                            PriorityAction::CastScry {
                                obj_id, mana_cost, ..
                            } => {
                                let obj = p.hand.iter().find(|o| o.id == *obj_id);
                                CandidateSemantic {
                                    action: Some(ActionCode::CastSpell),
                                    cast_method: Some(CastMethodTag::Normal),
                                    source_handle: obj
                                        .map(|o| self.viewer_handle(Some(*seat), o, 0)),
                                    card: obj.map(|o| o.card.clone()),
                                    intents: vec![IntentCode::Draw],
                                    mana_cost_hint: Some(format!("{{{mana_cost}}}")),
                                    ..CandidateSemantic::default()
                                }
                            }
                            PriorityAction::CastCreature { obj_id, mana_cost } => {
                                let obj = p.hand.iter().find(|o| o.id == *obj_id);
                                CandidateSemantic {
                                    action: Some(ActionCode::CastSpell),
                                    cast_method: Some(CastMethodTag::Normal),
                                    source_handle: obj
                                        .map(|o| self.viewer_handle(Some(*seat), o, 0)),
                                    card: obj.map(|o| o.card.clone()),
                                    mana_cost_hint: Some(format!("{{{mana_cost}}}")),
                                    ..CandidateSemantic::default()
                                }
                            }
                        };
                        ActionOption {
                            choice_id: choice_id.clone(),
                            semantic,
                        }
                    })
                    .collect();
                vec![DecisionPrompt {
                    decision_seq: *decision_seq,
                    interaction_id: interaction_id.clone(),
                    affected_seat: *seat,
                    controller_seat: *seat,
                    slot_kind: PromptSlotKind::Normal,
                    purpose: DecisionPurpose::Priority,
                    source_handle: None,
                    source_card: None,
                    can_cancel: false,
                    cancel_only: false,
                    spec: PromptSpec::SelectAction { options },
                    extensions: BTreeMap::new(),
                }]
            }
            MockStage::InFlightBurnTargets {
                seat,
                decision_seq,
                interaction_id,
                hand_obj_id,
                card,
                targets,
                ..
            } => {
                let source_handle = self.players[usize::from(seat.0)]
                    .hand
                    .iter()
                    .find(|o| o.id == *hand_obj_id)
                    .map(|o| self.viewer_handle(Some(*seat), o, 0));
                let candidates = targets
                    .iter()
                    .filter_map(|(choice_id, target)| {
                        let target_ref = match *target {
                            InternalTarget::Player(s) => TargetRef::Player { seat: s },
                            InternalTarget::Permanent { controller, obj_id } => {
                                let perm = self.players[usize::from(controller.0)]
                                    .battlefield
                                    .iter()
                                    .find(|p| p.obj.id == obj_id)?;
                                TargetRef::Object {
                                    handle: self.viewer_handle(Some(*seat), &perm.obj, 0),
                                }
                            }
                        };
                        Some(TargetOption {
                            choice_id: choice_id.clone(),
                            target: target_ref,
                        })
                    })
                    .collect();
                vec![DecisionPrompt {
                    decision_seq: *decision_seq,
                    interaction_id: interaction_id.clone(),
                    affected_seat: *seat,
                    controller_seat: *seat,
                    slot_kind: PromptSlotKind::Normal,
                    purpose: DecisionPurpose::AnnounceTargets,
                    source_handle,
                    source_card: Some(card.clone()),
                    can_cancel: true,
                    cancel_only: false,
                    spec: PromptSpec::SelectTargets {
                        slots: vec![TargetSlotSpec {
                            slot_id: 0,
                            intent: Some(IntentCode::Damage),
                            min: 1,
                            max: 1,
                            candidates,
                        }],
                        relations: Vec::new(),
                    },
                    extensions: BTreeMap::new(),
                }]
            }
            MockStage::InFlightScryArrange {
                seat,
                decision_seq,
                interaction_id,
                card,
                looked_ids,
                ..
            } => {
                let p = &self.players[usize::from(seat.0)];
                let cards: Vec<magic_table_proto::LookedCard> = looked_ids
                    .iter()
                    .filter_map(|&id| {
                        p.library.iter().find(|o| o.id == id).map(|obj| {
                            magic_table_proto::LookedCard {
                                handle: self.viewer_handle(Some(*seat), obj, p.shuffle_epoch),
                                card: obj.card.clone(),
                            }
                        })
                    })
                    .collect();
                let count = u32::try_from(cards.len()).unwrap_or(0);
                vec![DecisionPrompt {
                    decision_seq: *decision_seq,
                    interaction_id: interaction_id.clone(),
                    affected_seat: *seat,
                    controller_seat: *seat,
                    slot_kind: PromptSlotKind::Normal,
                    purpose: DecisionPurpose::Scry,
                    source_handle: None,
                    source_card: Some(card.clone()),
                    can_cancel: false,
                    cancel_only: false,
                    spec: PromptSpec::ArrangeCards {
                        cards,
                        buckets: vec![
                            ArrangeBucketSpec {
                                bucket_id: "top".to_owned(),
                                destination: ZoneDestination::LibraryTop,
                                ordered: true,
                                min: 0,
                                max: count,
                            },
                            ArrangeBucketSpec {
                                bucket_id: "bottom".to_owned(),
                                destination: ZoneDestination::LibraryBottom,
                                ordered: true,
                                min: 0,
                                max: count,
                            },
                        ],
                        partition_all: true,
                    },
                    extensions: BTreeMap::new(),
                }]
            }
            MockStage::DeclareAttackers {
                seat,
                decision_seq,
                interaction_id,
                eligible_ids,
                defending_seats,
            } => {
                let targets: Vec<AttackTargetOption> = defending_seats
                    .iter()
                    .map(|&def| AttackTargetOption {
                        target: AttackTargetRef::Player { seat: def },
                        must_attack_target: false,
                    })
                    .collect();
                let attackers = eligible_ids
                    .iter()
                    .filter_map(|&id| {
                        self.players[usize::from(seat.0)]
                            .battlefield
                            .iter()
                            .find(|p| p.obj.id == id)
                            .map(|perm| AttackerSpec {
                                attacker: self.viewer_handle(Some(*seat), &perm.obj, 0),
                                targets: targets.clone(),
                                must_attack: false,
                                has_banding: false,
                            })
                    })
                    .collect();
                vec![DecisionPrompt {
                    decision_seq: *decision_seq,
                    interaction_id: interaction_id.clone(),
                    affected_seat: *seat,
                    controller_seat: *seat,
                    slot_kind: PromptSlotKind::Normal,
                    purpose: DecisionPurpose::DeclareAttackers,
                    source_handle: None,
                    source_card: None,
                    can_cancel: false,
                    cancel_only: false,
                    spec: PromptSpec::DeclareAttackers {
                        attackers,
                        allow_bands: false,
                    },
                    extensions: BTreeMap::new(),
                }]
            }
            MockStage::DeclareBlockers {
                attacker_seat,
                defender_seat,
                decision_seq,
                interaction_id,
                attacks,
                eligible_blocker_ids,
            } => {
                let mut valid_attackers = Vec::new();
                let mut attacker_constraints = Vec::new();
                for &(att_id, _) in attacks {
                    if let Some(perm) = self.players[usize::from(attacker_seat.0)]
                        .battlefield
                        .iter()
                        .find(|p| p.obj.id == att_id)
                    {
                        let handle = self.viewer_handle(Some(*defender_seat), &perm.obj, 0);
                        valid_attackers.push(handle);
                        let min_blockers = if card_profile(&perm.obj.card).menace {
                            2
                        } else {
                            1
                        };
                        attacker_constraints.push(AttackerConstraint {
                            attacker: handle,
                            min_blockers_if_blocked: min_blockers,
                            max_blockers: None,
                        });
                    }
                }
                let blockers = eligible_blocker_ids
                    .iter()
                    .filter_map(|&id| {
                        self.players[usize::from(defender_seat.0)]
                            .battlefield
                            .iter()
                            .find(|p| p.obj.id == id)
                            .map(|perm| BlockerSpec {
                                blocker: self.viewer_handle(Some(*defender_seat), &perm.obj, 0),
                                valid_attackers: valid_attackers.clone(),
                                max_attackers: 1,
                                must_block: false,
                            })
                    })
                    .collect();
                vec![DecisionPrompt {
                    decision_seq: *decision_seq,
                    interaction_id: interaction_id.clone(),
                    affected_seat: *defender_seat,
                    controller_seat: *defender_seat,
                    slot_kind: PromptSlotKind::Normal,
                    purpose: DecisionPurpose::DeclareBlockers,
                    source_handle: None,
                    source_card: None,
                    can_cancel: false,
                    cancel_only: false,
                    spec: PromptSpec::DeclareBlockers {
                        blockers,
                        attacker_constraints,
                    },
                    extensions: BTreeMap::new(),
                }]
            }
            MockStage::AssignCombatDamage {
                attacker_seat,
                defender_seat,
                decision_seq,
                interaction_id,
                blocks,
                multi_blocked_attackers,
                ..
            } => {
                let sources = multi_blocked_attackers
                    .iter()
                    .filter_map(|&att_id| {
                        let att_perm = self.players[usize::from(attacker_seat.0)]
                            .battlefield
                            .iter()
                            .find(|p| p.obj.id == att_id)?;
                        let total_damage = u32::try_from(
                            card_profile(&att_perm.obj.card)
                                .creature_pt
                                .map_or(0, |(p, _)| p.max(0)),
                        )
                        .unwrap_or(0);
                        let blocker_ids = blocks
                            .iter()
                            .find(|(id, _)| *id == att_id)
                            .map_or(&[][..], |(_, bs)| bs.as_slice());
                        let receivers = blocker_ids
                            .iter()
                            .filter_map(|&b_id| {
                                let b_perm = self.players[usize::from(defender_seat.0)]
                                    .battlefield
                                    .iter()
                                    .find(|p| p.obj.id == b_id)?;
                                let tough = u32::try_from(
                                    card_profile(&b_perm.obj.card)
                                        .creature_pt
                                        .map_or(1, |(_, t)| t.max(1)),
                                )
                                .unwrap_or(1);
                                Some(CombatDamageReceiverSpec {
                                    target: TargetRef::Object {
                                        handle: self.viewer_handle(
                                            Some(*attacker_seat),
                                            &b_perm.obj,
                                            0,
                                        ),
                                    },
                                    min: 0,
                                    max: total_damage,
                                    lethal_hint: Some(tough.saturating_sub(b_perm.damage_marked)),
                                    requires_previous_lethal: false,
                                })
                            })
                            .collect();
                        Some(CombatDamageSourceSpec {
                            source: self.viewer_handle(Some(*attacker_seat), &att_perm.obj, 0),
                            total_damage,
                            deathtouch: false,
                            trample: false,
                            can_assign_unblocked: false,
                            receivers,
                        })
                    })
                    .collect();
                vec![DecisionPrompt {
                    decision_seq: *decision_seq,
                    interaction_id: interaction_id.clone(),
                    affected_seat: *attacker_seat,
                    controller_seat: *attacker_seat,
                    slot_kind: PromptSlotKind::Normal,
                    purpose: DecisionPurpose::AssignCombatDamage,
                    source_handle: None,
                    source_card: None,
                    can_cancel: false,
                    cancel_only: false,
                    spec: PromptSpec::AssignCombatDamage { sources },
                    extensions: BTreeMap::new(),
                }]
            }
            MockStage::Finished { .. } => Vec::new(),
        }
    }

    fn emit_step_result(
        &mut self,
        is_initial: bool,
        silent_seats: Vec<SeatId>,
    ) -> HostToRunnerMessage {
        let mut seat_views = BTreeMap::new();
        for seat_idx in 0..self.players.len() {
            let seat = SeatId(u8::try_from(seat_idx).unwrap_or(0));
            let is_silent = silent_seats.contains(&seat);
            let events = if is_silent {
                Vec::new()
            } else {
                self.pending_events
                    .get_mut(&Some(seat))
                    .map(std::mem::take)
                    .unwrap_or_default()
            };
            let cursor = if is_silent {
                let st = self
                    .cursors
                    .get(&Some(seat))
                    .cloned()
                    .unwrap_or_else(CursorState::new);
                StreamCursor {
                    viewer: Some(seat),
                    prev_seq: st.seq,
                    seq: st.seq,
                    digest: st.digest,
                }
            } else {
                self.cursors
                    .entry(Some(seat))
                    .or_insert_with(CursorState::new)
                    .advance(Some(seat), &events, is_initial)
            };
            let observation = self.project_observation(Some(seat));
            seat_views.insert(
                seat,
                ViewerProjectionBundle {
                    cursor,
                    events,
                    observation,
                },
            );
        }

        let public_view = if self.emit_public_view {
            let events = if silent_seats.is_empty() {
                self.pending_events
                    .get_mut(&None)
                    .map(std::mem::take)
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            let cursor = if silent_seats.is_empty() {
                self.cursors
                    .entry(None)
                    .or_insert_with(CursorState::new)
                    .advance(None, &events, is_initial)
            } else {
                let st = self
                    .cursors
                    .get(&None)
                    .cloned()
                    .unwrap_or_else(CursorState::new);
                StreamCursor {
                    viewer: None,
                    prev_seq: st.seq,
                    seq: st.seq,
                    digest: st.digest,
                }
            };
            Some(Box::new(ViewerProjectionBundle {
                cursor,
                events,
                observation: self.project_observation(None),
            }))
        } else {
            None
        };

        let prompts = self.build_prompts();
        let (finished, winners, terminal_reason) = match &self.stage {
            MockStage::Finished { winners, reason } => (true, winners.clone(), Some(*reason)),
            MockStage::PregameMulligan { .. }
            | MockStage::MainPriority { .. }
            | MockStage::InFlightBurnTargets { .. }
            | MockStage::InFlightScryArrange { .. }
            | MockStage::DeclareAttackers { .. }
            | MockStage::DeclareBlockers { .. }
            | MockStage::AssignCombatDamage { .. } => (false, Vec::new(), None),
        };

        HostToRunnerMessage::StepResult {
            game_id: self.game_id.clone(),
            seat_views,
            public_view,
            prompts,
            silent_seats,
            finished,
            winners,
            terminal_reason,
        }
    }
}

fn shuffle_vec<T>(items: &mut [T], rng_state: &mut u64) {
    let n = items.len();
    for i in (1..n).rev() {
        *rng_state = splitmix64(*rng_state);
        let j = usize::try_from(*rng_state % u64::try_from(i + 1).unwrap_or(1)).unwrap_or(0);
        items.swap(i, j);
    }
}
