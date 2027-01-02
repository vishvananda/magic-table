#![forbid(clippy::wildcard_enum_match_arm)]

//! Clean-room `magic-table/v1` wire protocol types for cross-engine Magic: The
//! Gathering bot play over both local stdio NDJSON pipes and remote WebSocket
//! client-server connections.
//!
//! Wire structs are forward-compatible on JSON (never `#[serde(deny_unknown_fields)]`,
//! optional fields use `#[serde(default)]`, plus `extensions`), while Rust types
//! stay directly constructible and exhaustively matchable across engine adapters
//! under `#![forbid(clippy::wildcard_enum_match_arm)]`.

pub mod card;
pub mod decision;
mod extensions;
pub mod ids;
pub mod messages;
pub mod observation;

/// Wire protocol identifier negotiated during `hello`.
pub const PROTOCOL_VERSION: &str = "magic-table/v1";

/// Current minor protocol revision.
pub const PROTOCOL_MINOR: u16 = 0;

/// Normative maximum inbound frame size from a bot/client (64 KiB; `design/spec.md` §2.1).
pub const MAX_BOT_FRAME_BYTES: usize = 64 * 1024;

/// Normative maximum outbound `choose` frame size from a host/server (2 MiB; `design/spec.md` §2.1).
pub const MAX_HOST_FRAME_BYTES: usize = 2 * 1024 * 1024;

/// Normative maximum setup (`validate_deck` / `new_game` / `game_start`) frame size (512 KiB).
pub const MAX_SETUP_FRAME_BYTES: usize = 512 * 1024;

/// Normative maximum per-message `extensions` map budget (16 KiB).
pub const MAX_EXTENSIONS_BYTES: usize = 16 * 1024;

pub use card::{
    CardLayout, CardRef, CastMethodTag, DeckCardEntry, DeckDisclosure, DeckSpec, DisclosedDeck,
};
pub use decision::{
    ActionCode, ActionOption, AmountPurpose, AmountReceiverSpec, AnswerSpec, ArrangeBucketSpec,
    AttackTargetOption, AttackerConstraint, AttackerSpec, BlockerSpec, CandidateSemantic,
    CombatDamageSourceSpec, DecisionAnswer, DecisionPrompt, DecisionPurpose, IntentCode,
    LookedCard, ManaAnswer, ManaSourceOption, ManaTapStep, ModeOption, NumberVarSpec, ObjectOption,
    OrderConvention, OrderItem, PromptSlotKind, PromptSpec, SelectionConstraint, TargetOption,
    TargetRelationRule, TargetSlotPick, TargetSlotSpec, ValueDomain, ValueOption, ValuePick,
    ZoneDestination,
};
pub use ids::{
    AttackTargetRef, ChoiceId, InteractionId, ObjHandle, ObjHandleParseError, SeatId, TargetRef,
};
pub use messages::{
    BotCapabilities, BotTier, ClientToServerMessage, ClockSnapshot, CombatDamageMode,
    HostCapabilities, HostToRunnerMessage, ManaMode, ObservationMode, RejectionReasonCode,
    RunnerToHostMessage, SeatRole, ServerToClientMessage, TableStatus, TerminalClassification,
    TerminalReason, TimeControl,
};
pub use observation::{
    ActiveModifierFact, CharacteristicsView, ChosenValueFact, DayNightState, DeclaredAttackFact,
    DeclaredBlockFact, DivisionBinding, DurationTag, GlobalEffectFact, InFlightAnnouncement,
    KeywordInstance, KnownLibraryEntry, KnownLibraryPlacement, LayerTag, LinkedObjectFact,
    LkiObjectView, LossReasonTag, ManaPoolView, MoveReasonTag, ObservedCardEntry, ObserverScope,
    PaidChoiceFact, PermanentView, PhaseKind, PlayPermissionFact, PlayerDesignation, PlayerStatus,
    PlayerView, RedactedEvent, RestrictedManaUnit, SeatObservation, StackItemKind, StackItemView,
    StepKind, StreamCursor, TargetBinding, TurnHistoryFacts, ZoneKind, ZoneObjectView,
    ZonePositionRef, compute_cursor_digest,
};
