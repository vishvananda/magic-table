#![forbid(clippy::wildcard_enum_match_arm)]

//! Unified wire message envelopes shared identically across local stdio NDJSON
//! pipes (`table-runner`) and remote WebSocket client-server connections
//! (`table-server`).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::card::{CardRef, DeckDisclosure, DeckSpec, DisclosedDeck};
use crate::decision::{DecisionAnswer, DecisionPrompt};
use crate::ids::SeatId;
use crate::observation::{RedactedEvent, SeatObservation, StreamCursor};

/// Negotiated mana payment mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManaMode {
    /// Host auto-taps unambiguous mana sources (default; avoids round-trip amplification).
    #[default]
    EngineAutopay,
    /// Host exposes interactive `PromptSpec::PayMana` windows.
    InteractiveTap,
}

/// Negotiated combat damage assignment mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CombatDamageMode {
    /// Prompt whenever a creature has a genuine damage-split choice (default).
    #[default]
    Manual,
    /// Automatically assign lethal-first default damage without prompting.
    AutoDefaultLethal,
}

/// Negotiated observation delivery mode (`design/spec.md` §2.2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObservationMode {
    /// Deliver incremental `events` + full `SeatObservation` on every `choose` (default).
    #[default]
    FullEveryDecision,
    /// Deliver incremental `events` every `choose`, with full `SeatObservation` on
    /// turn boundaries, reconnects, or explicit `request_resync`.
    DeltaWithPeriodicFull,
    /// Player snapshots on each prompt, other visible changes, and before game over.
    /// Private steps for other viewers remain silent. Resumes retain this choice.
    FullOnChange,
}

/// Guest bot architectural tier (`design/protocol.md` §3.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotTier {
    /// Pure redacted-state policy/neural/LLM bot (zero local rules engine required).
    Tier0RedactedPolicy,
    /// Top-level snapshot-hydrating search bot + semantic fallback on mid-resolution prompts.
    Tier1SnapshotSearch,
    /// Native host-coupled search bot (requires same-engine host).
    Tier2NativeHostOnly,
}

/// Remote WebSocket connection role.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SeatRole {
    /// Active seated player answering prompts.
    Player,
    /// Read-only public spectator (receives public redacted events/views only).
    Spectator,
}

/// Table lifecycle state reported by `table-server`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TableStatus {
    /// Created and waiting for required player seats to join.
    WaitingForPlayers,
    /// Active match in progress.
    InProgress,
    /// Match completed.
    Finished,
}

/// Match chess-clock and remote reconnect configuration (`design/spec.md` §4.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeControl {
    /// Total per-seat bank in milliseconds.
    pub bank_ms: u64,
    /// Fischer increment per completed decision in milliseconds.
    pub increment_ms: u64,
    /// Hard single-decision wall cap in milliseconds.
    pub max_decision_ms: u64,
    /// Per-decision WAN RTT grace allowance before charging `bank_ms` (`0` for local stdio).
    #[serde(default)]
    pub network_grace_ms: u64,
    /// Maximum reconnect grace window for disconnected WebSocket seats (`0` for local stdio).
    #[serde(default)]
    pub reconnect_grace_ms: u64,
}

/// Live clock snapshot sent to a bot with each `choose`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClockSnapshot {
    /// Remaining bank for the acting seat in milliseconds.
    pub remaining_bank_ms: u64,
    /// Hard cap for this single decision in milliseconds.
    pub max_decision_ms: u64,
}

/// Host engine capabilities announced during `hello`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostCapabilities {
    /// Engine name (`"vizier"`, `"cantrip"`, `"gaussian"`, `"ironsmith"`, `"phase"`).
    pub engine_name: String,
    /// Engine version / commit SHA.
    pub engine_version: String,
    /// Comprehensive Rules edition identifier (e.g., `"2026-04-cr"`).
    pub rules_edition: String,
    /// SHA-256 digest of the host's supported card catalog.
    pub card_catalog_digest: String,
    /// Minimum supported seat count.
    pub min_seats: u8,
    /// Maximum supported seat count.
    pub max_seats: u8,
    /// Supported format identifiers (`"standard"`, `"modern"`, `"commander"`, `"freeform"`).
    pub supported_formats: Vec<String>,
    /// Supported deck disclosure policies.
    pub deck_disclosures: Vec<DeckDisclosure>,
    /// Supported mana payment modes.
    pub mana_modes: Vec<ManaMode>,
    /// Supported combat damage modes.
    pub combat_damage_modes: Vec<CombatDamageMode>,
    /// True if host emits structured `ActiveModifierFact` continuous-effect durations.
    #[serde(default)]
    pub supports_modifier_facts: bool,
    /// True if host supports CR 733.2 loop shortcuts.
    #[serde(default)]
    pub supports_loop_shortcuts: bool,
    /// True if host still poses legacy pre-Foundations blocker damage order.
    #[serde(default)]
    pub legacy_blocker_order: bool,
}

/// Bot capabilities announced during `hello` / `join_table`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotCapabilities {
    /// Human-readable bot identifier.
    pub bot_name: String,
    /// Originating engine family.
    pub engine_family: String,
    /// Guest bot architectural tier.
    pub bot_tier: BotTier,
    /// True if bot requires `DeckDisclosure::Open`.
    #[serde(default)]
    pub requires_open_decklist: bool,
    /// Maximum seats supported by this bot.
    pub max_seats: u8,
    /// Preferred mana payment mode.
    #[serde(default)]
    pub preferred_mana_mode: ManaMode,
}

/// Per-card validation status returned by `validate_deck`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum CardSupportStatus {
    /// Card is supported natively.
    Ok,
    /// Card is unknown to this engine/catalog.
    UnknownCard,
    /// Card is known but relies on unsupported mechanics.
    UnsupportedMechanics {
        /// Missing mechanic tags.
        mechanics: Vec<String>,
    },
}

/// Per-card entry in a `validate_deck_result` reply.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardValidationEntry {
    /// Checked card.
    pub card: CardRef,
    /// Support status.
    pub support: CardSupportStatus,
}

/// Machine-readable reason code for rejected answers or protocol errors.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RejectionReasonCode {
    /// Interaction fence did not match active prompt.
    StaleInteractionId,
    /// Answer payload kind did not match prompt spec.
    MismatchedPayloadKind,
    /// Referenced choice ID or object handle is not legal/present.
    UnknownChoiceOrHandle,
    /// Game rules constraint was not satisfied (e.g., Menace, target relation, mana).
    ConstraintUnsatisfied,
    /// Attempted to cancel a non-cancelable prompt.
    NotCancelable,
    /// Unauthorized seat or invalid seat token.
    UnauthorizedSeat,
    /// Frame exceeded size cap or failed JSON decode.
    InvalidFrame,
    /// Reconnect cursor digest mismatch or out of ring bounds.
    CursorMismatch,
}

/// Why a match ended in normal gameplay.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalReason {
    /// Standard rules win/loss (life, library, poison, card effect).
    RulesOutcome,
    /// Last opposing player(s) conceded.
    Conceded,
    /// Rules draw (simultaneous loss, mandatory infinite loop, turn limit).
    Draw,
}

/// Separates genuine gameplay outcomes from infrastructure/adapter forfeits.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "classification", rename_all = "snake_case")]
pub enum TerminalClassification {
    /// Normal gameplay conclusion.
    Gameplay {
        /// Gameplay end reason.
        reason: TerminalReason,
    },
    /// Technical forfeit enforced by runner/server.
    TechnicalForfeit {
        /// Forfeited seat.
        offending_seat: SeatId,
        /// Cause (`"illegal_action_limit"`, `"timeout"`, `"disconnect_timeout"`, `"process_crash"`).
        cause: String,
    },
}

/// Messages sent from a Bot/Client to `table-runner` (stdio) or `table-server` (WebSocket).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientToServerMessage {
    /// Protocol handshake and capability declaration.
    Hello {
        /// Must equal [`crate::PROTOCOL_VERSION`].
        protocol: String,
        /// Minor revision.
        minor: u16,
        /// Bot capabilities.
        capabilities: BotCapabilities,
    },
    /// Join a hosted remote table over WebSocket (unused on pre-bound local stdio).
    JoinTable {
        /// Target table identifier.
        table_id: String,
        /// Opaque per-seat or spectator auth token issued by `table-server`.
        seat_token: String,
        /// Requested role.
        role: SeatRole,
        /// Preferred observation delivery mode.
        #[serde(default)]
        preferred_observation_mode: ObservationMode,
    },
    /// Reconnect to an in-progress remote table after a WebSocket drop.
    ResumeTable {
        /// Target table identifier.
        table_id: String,
        /// Seat auth token.
        seat_token: String,
        /// Last cursor sequence processed by the bot.
        last_seq: u64,
        /// Last cursor digest processed by the bot.
        last_digest: String,
    },
    /// Explicit request for a full `SeatObservation` resync snapshot.
    RequestResync {
        /// Game identifier.
        game_id: String,
    },
    /// Decision answer for an active `choose` prompt.
    Answer {
        /// Game identifier.
        game_id: String,
        /// Fenced decision answer.
        answer: DecisionAnswer,
    },
    /// Application-level keepalive ping (supplements WS Ping frames).
    Ping {
        /// Opaque nonce echoed in `Pong`.
        nonce: u64,
    },
}

/// Messages sent from `table-runner` (stdio) or `table-server` (WebSocket) to a Bot/Client.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerToClientMessage {
    /// Handshake acknowledgement.
    HelloAck {
        /// Negotiated protocol string.
        protocol: String,
        /// Negotiated minor revision.
        minor: u16,
        /// Host engine capabilities.
        host_capabilities: HostCapabilities,
    },
    /// Confirmation of remote `JoinTable` / `ResumeTable`.
    TableJoined {
        /// Table identifier.
        table_id: String,
        /// Assigned seat (`None` for spectator).
        seat: Option<SeatId>,
        /// Assigned role.
        role: SeatRole,
        /// Current table status.
        status: TableStatus,
        /// Negotiated mana mode.
        mana_mode: ManaMode,
        /// Negotiated observation mode.
        observation_mode: ObservationMode,
    },
    /// Match initialization delivered to each seat before turn 1.
    GameStart {
        /// Game identifier.
        game_id: String,
        /// Format identifier.
        format: String,
        /// Seat index assigned to this bot (`None` for spectator).
        seat: Option<SeatId>,
        /// Total player count.
        num_seats: u8,
        /// Deterministic per-bot RNG seed (never the host's seed).
        bot_seed: u64,
        /// Match time control.
        time_control: TimeControl,
        /// Decklist disclosure policy.
        deck_disclosure: DeckDisclosure,
        /// Bot's own deck (`None` for spectator).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        own_deck: Option<DeckSpec>,
        /// Other seats' disclosed decks or counts.
        other_decks: BTreeMap<SeatId, DisclosedDeck>,
    },
    /// Decision request delivered to `prompt.controller_seat`.
    Choose {
        /// Game identifier.
        game_id: String,
        /// Remaining clock for this seat.
        clock: ClockSnapshot,
        /// Hash-chained event cursor.
        cursor: StreamCursor,
        /// Incremental redacted events since `cursor.prev_seq`.
        events: Vec<RedactedEvent>,
        /// Current redacted state (`Some` always in `FullEveryDecision`; optional in `DeltaWithPeriodicFull`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        observation: Option<Box<SeatObservation>>,
        /// Fenced decision prompt.
        prompt: Box<DecisionPrompt>,
    },
    /// Spectator or non-acting seat observation update (no prompt).
    ObserveUpdate {
        /// Game identifier.
        game_id: String,
        /// Hash-chained event cursor.
        cursor: StreamCursor,
        /// Incremental redacted events since `cursor.prev_seq`.
        events: Vec<RedactedEvent>,
        /// Optional full snapshot (always populated on reconnect resync).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        observation: Option<Box<SeatObservation>>,
    },
    /// Non-mutating rejection of a submitted `Answer`, allowing bounded retry.
    ActionRejected {
        /// Game identifier.
        game_id: String,
        /// Decision sequence number.
        decision_seq: u64,
        /// Machine-readable rejection code.
        reason_code: RejectionReasonCode,
        /// Human diagnostic detail.
        detail: String,
        /// Remaining retries before technical forfeit.
        retries_left: u8,
        /// Unchanged prompt to retry.
        prompt: Box<DecisionPrompt>,
    },
    /// Final match outcome notification.
    GameOver {
        /// Game identifier.
        game_id: String,
        /// Final event cursor.
        cursor: StreamCursor,
        /// Final trailing events.
        events: Vec<RedactedEvent>,
        /// Winning seats (empty on draw, multiple on team/shared win).
        winners: Vec<SeatId>,
        /// Gameplay vs technical forfeit classification.
        classification: TerminalClassification,
    },
    /// Connection-level protocol error (e.g., invalid seat token or oversized frame).
    ProtocolError {
        /// Error reason code.
        reason_code: RejectionReasonCode,
        /// Diagnostic text.
        detail: String,
    },
    /// Reply to [`ClientToServerMessage::Ping`].
    Pong {
        /// Echoed nonce.
        nonce: u64,
    },
}

/// Messages sent from `table-runner` / `table-server` to a Host Engine subprocess.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RunnerToHostMessage {
    /// Query host protocol version and capabilities.
    Hello {
        /// Must equal [`crate::PROTOCOL_VERSION`].
        protocol: String,
        /// Minor revision.
        minor: u16,
    },
    /// Preflight-validate a deck before creating a game.
    ValidateDeck {
        /// Correlation ID.
        request_id: String,
        /// Format identifier.
        format: String,
        /// Deck to validate.
        deck: DeckSpec,
    },
    /// Start a new authoritative game.
    NewGame {
        /// Game identifier.
        game_id: String,
        /// Format identifier.
        format: String,
        /// Authoritative host RNG seed (never shared with bots).
        host_seed: u64,
        /// Per-seat decks in seat order (`0..N`).
        decks: Vec<DeckSpec>,
        /// Starting life per seat (e.g., `20` or `40`).
        starting_life: i32,
        /// Active mana payment mode.
        mana_mode: ManaMode,
        /// Active combat damage mode.
        combat_damage_mode: CombatDamageMode,
        /// Whether to also emit a public spectator projection (`viewer = None`).
        emit_public_view: bool,
    },
    /// Apply one seat's fenced decision answer.
    Step {
        /// Game identifier.
        game_id: String,
        /// Authenticated seat submitting the answer.
        actor_seat: SeatId,
        /// Decision answer.
        answer: DecisionAnswer,
    },
    /// Force technical forfeit of a seat due to timeout, crash, or illegal-action limit.
    ForceForfeit {
        /// Game identifier.
        game_id: String,
        /// Forfeited seat.
        seat: SeatId,
        /// Cause tag.
        cause: String,
    },
    /// Dispose of game state and reclaim resources.
    CloseGame {
        /// Game identifier.
        game_id: String,
    },
}

/// Per-viewer redacted projection bundle emitted by a Host after `NewGame` or `Step`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewerProjectionBundle {
    /// Hash-chained cursor for this viewer.
    pub cursor: StreamCursor,
    /// Newly emitted redacted events for this viewer.
    pub events: Vec<RedactedEvent>,
    /// Current redacted snapshot for this viewer.
    pub observation: SeatObservation,
}

/// Messages sent from a Host Engine subprocess back to `table-runner` / `table-server`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HostToRunnerMessage {
    /// Handshake reply with engine capabilities.
    HelloHostAck {
        /// Negotiated protocol string.
        protocol: String,
        /// Negotiated minor revision.
        minor: u16,
        /// Host capabilities.
        capabilities: HostCapabilities,
    },
    /// Reply to [`RunnerToHostMessage::ValidateDeck`].
    ValidateDeckResult {
        /// Echoed correlation ID.
        request_id: String,
        /// True iff every card in the deck is supported.
        valid: bool,
        /// Per-card validation statuses.
        card_statuses: Vec<CardValidationEntry>,
    },
    /// Authoritative post-step state with per-seat redacted bundles and active prompts.
    StepResult {
        /// Game identifier.
        game_id: String,
        /// Per-seat redacted projections (`0..N`).
        seat_views: BTreeMap<SeatId, ViewerProjectionBundle>,
        /// Optional public spectator projection (`viewer = None`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        public_view: Option<Box<ViewerProjectionBundle>>,
        /// Currently open decision prompts (usually 1; >1 during simultaneous pregame).
        prompts: Vec<DecisionPrompt>,
        /// Seats unaffected by a secret prompt that MUST NOT receive any wire traffic.
        #[serde(default)]
        silent_seats: Vec<SeatId>,
        /// True when the game has terminated.
        finished: bool,
        /// Winning seats when `finished == true`.
        #[serde(default)]
        winners: Vec<SeatId>,
        /// Terminal reason when `finished == true`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        terminal_reason: Option<TerminalReason>,
    },
    /// Non-mutating refusal of a [`RunnerToHostMessage::Step`].
    StepRejected {
        /// Game identifier.
        game_id: String,
        /// Active decision sequence number.
        decision_seq: u64,
        /// Active interaction ID.
        interaction_id: crate::ids::InteractionId,
        /// Machine rejection code.
        reason_code: RejectionReasonCode,
        /// Diagnostic detail.
        detail: String,
    },
    /// Confirmation of [`RunnerToHostMessage::CloseGame`].
    GameClosed {
        /// Closed game identifier.
        game_id: String,
    },
}
