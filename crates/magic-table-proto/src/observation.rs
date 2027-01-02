#![forbid(clippy::wildcard_enum_match_arm)]

//! Redacted per-seat observations, semantic facts, and hash-chained incremental
//! event streams (`design/protocol.md` §2).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::card::{CardRef, CastMethodTag};
use crate::ids::{AttackTargetRef, ObjHandle, SeatId, TargetRef};

/// Hash-chained sequence cursor fencing incremental per-viewer event delivery
/// and lossless WebSocket reconnect/resume.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamCursor {
    /// Viewer seat this stream belongs to (`None` for public spectator stream).
    pub viewer: Option<SeatId>,
    /// Sequence number of the last event delivered prior to this batch (`0` at match start).
    pub prev_seq: u64,
    /// Sequence number after applying the accompanying `events` batch.
    pub seq: u64,
    /// Domain-separated SHA-256 hex digest (`"sha256:<64hex>"`) chaining
    /// `(prev_digest, seq, events)`.
    pub digest: String,
}

/// Computes the next domain-separated SHA-256 cursor digest over a serialized
/// `RedactedEvent` batch.
///
/// # Errors
/// Returns a `serde_json::Error` if serialization fails.
pub fn compute_cursor_digest(
    prev_digest: &str,
    viewer: Option<SeatId>,
    seq: u64,
    events: &[RedactedEvent],
) -> Result<String, serde_json::Error> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let payload = serde_json::to_vec(events)?;
    let mut hasher = Sha256::new();
    hasher.update(b"magic-table/v1/cursor\0");
    hasher.update(prev_digest.as_bytes());
    hasher.update([0u8]);
    match viewer {
        Some(seat) => hasher.update([1u8, seat.0]),
        None => hasher.update([0u8, 0u8]),
    }
    hasher.update(seq.to_le_bytes());
    hasher.update((payload.len() as u64).to_le_bytes());
    hasher.update(&payload);
    let raw = hasher.finalize();
    let mut out = String::with_capacity(7 + 64);
    out.push_str("sha256:");
    for byte in raw {
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    Ok(out)
}

/// Major turn phase.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PhaseKind {
    /// Pregame mulligans and opening-hand actions.
    Pregame,
    /// Beginning phase.
    Beginning,
    /// Precombat main phase.
    PrecombatMain,
    /// Combat phase.
    Combat,
    /// Postcombat main phase.
    PostcombatMain,
    /// Ending phase.
    Ending,
}

/// Specific step within a turn phase.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepKind {
    /// Pregame setup / mulligans.
    Pregame,
    /// Untap step.
    Untap,
    /// Upkeep step.
    Upkeep,
    /// Draw step.
    Draw,
    /// Precombat main phase.
    PrecombatMain,
    /// Beginning of combat step.
    BeginCombat,
    /// Declare attackers step.
    DeclareAttackers,
    /// Declare blockers step.
    DeclareBlockers,
    /// First-strike combat damage step.
    FirstStrikeCombatDamage,
    /// Regular combat damage step.
    CombatDamage,
    /// End of combat step.
    EndCombat,
    /// Postcombat main phase.
    PostcombatMain,
    /// End step.
    End,
    /// Cleanup step.
    Cleanup,
}

/// Canonical Magic zone kind (CR 400.1 + outside-game sideboard).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ZoneKind {
    /// Library.
    Library,
    /// Hand.
    Hand,
    /// Battlefield.
    Battlefield,
    /// Graveyard.
    Graveyard,
    /// Stack.
    Stack,
    /// Exile.
    Exile,
    /// Command zone.
    Command,
    /// Outside the game / sideboard.
    Sideboard,
}

/// Zone and optional position endpoint on a [`RedactedEvent::ZoneMove`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ZonePositionRef {
    /// Zone kind.
    pub zone: ZoneKind,
    /// Zero-based offset from top (e.g., library top = `0`), when observable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position_from_top: Option<u32>,
    /// Zero-based offset from bottom, when observable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position_from_bottom: Option<u32>,
}

/// High-level rules reason for a zone move.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MoveReasonTag {
    /// Drawn from library.
    Draw,
    /// Milled from library to graveyard.
    Mill,
    /// Land played.
    PlayLand,
    /// Spell cast onto stack.
    Cast,
    /// Stack spell resolved.
    Resolve,
    /// Spell or ability countered.
    Countered,
    /// Discarded from hand.
    Discard,
    /// Destroyed.
    Destroy,
    /// Sacrificed.
    Sacrifice,
    /// Exiled.
    Exile,
    /// Returned to hand.
    Bounce,
    /// Put directly by an effect or rule.
    Put,
    /// Token created.
    TokenCreated,
    /// State-based action cleanup.
    StateBasedAction,
    /// Any other rules-driven zone transition.
    Other,
}

/// Scope of an explicit card observation event.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObserverScope {
    /// Publicly revealed to all seats.
    PublicReveal,
    /// Privately looked at by this viewer only.
    PrivateToViewer,
}

/// One card entry in [`RedactedEvent::CardsObserved`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObservedCardEntry {
    /// Card owner seat.
    pub owner: SeatId,
    /// Zone and optional position where the card was observed.
    pub zone_pos: ZonePositionRef,
    /// Active handle if the card currently holds one in this viewer's namespace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<ObjHandle>,
    /// Observed card identity.
    pub card: CardRef,
}

/// Summary of one declared attacker in [`RedactedEvent::AttackersDeclared`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeclaredAttackFact {
    /// Attacking creature handle.
    pub attacker: ObjHandle,
    /// Defending player, planeswalker, or battle.
    pub target: AttackTargetRef,
}

/// Summary of one declared blocker assignment in [`RedactedEvent::BlockersDeclared`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeclaredBlockFact {
    /// Blocking creature handle.
    pub blocker: ObjHandle,
    /// Attacker being blocked.
    pub attacker: ObjHandle,
}

/// Reason a player lost or left the game.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LossReasonTag {
    /// Zero or less life.
    LifeZero,
    /// Attempted draw from empty library.
    EmptyLibraryDraw,
    /// Ten or more poison counters.
    Poison,
    /// Twenty-one or more combat damage from a single commander.
    CommanderDamage,
    /// Card effect caused loss or opponent win.
    Effect,
    /// Player conceded.
    Conceded,
    /// Technical forfeit enforced by runner/server.
    TechnicalForfeit,
}

/// Kind of random rules event.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChanceKind {
    /// Coin flip.
    CoinFlip,
    /// Die roll.
    DieRoll,
    /// Random selection outcome.
    RandomChoice,
}

/// Closed per-viewer redacted incremental event vocabulary (`design/protocol.md` §2.1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RedactedEvent {
    /// A new turn started.
    TurnBegan {
        /// Turn counter.
        turn: u32,
        /// Active player seat.
        active_seat: SeatId,
    },
    /// Turn transitioned to a new phase/step.
    StepChanged {
        /// Phase.
        phase: PhaseKind,
        /// Step.
        step: StepKind,
    },
    /// An object moved between zones.
    ZoneMove {
        /// Owner seat.
        owner: SeatId,
        /// Source zone/position.
        from: ZonePositionRef,
        /// Destination zone/position.
        to: ZonePositionRef,
        /// Prior handle if visible to viewer.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from_handle: Option<ObjHandle>,
        /// New CR 400.7 handle if visible to viewer.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        to_handle: Option<ObjHandle>,
        /// Card identity if visible to viewer.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        card: Option<CardRef>,
        /// Rules reason for the move.
        reason: MoveReasonTag,
    },
    /// Cards were revealed publicly or privately looked at by this viewer.
    CardsObserved {
        /// Public vs private visibility.
        observer_scope: ObserverScope,
        /// Observed cards.
        entries: Vec<ObservedCardEntry>,
    },
    /// A library was uniformly shuffled (invalidates positional knowledge, preserves multiset).
    LibraryShuffled {
        /// Library owner.
        owner: SeatId,
    },
    /// Part of a library was reordered (e.g., Scry/Surveil/Ponder).
    LibraryReordered {
        /// Library owner.
        owner: SeatId,
        /// Player who chose the order.
        chooser: SeatId,
        /// Number of cards placed on top.
        top_count: u32,
        /// Number of cards placed on bottom.
        bottom_count: u32,
        /// Ordered top cards, populated ONLY when visible to viewer.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        known_top: Option<Vec<CardRef>>,
        /// Ordered bottom cards, populated ONLY when visible to viewer.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        known_bottom: Option<Vec<CardRef>>,
    },
    /// A spell cast completed CR 601.2i and committed to the stack.
    SpellCastCommitted {
        /// Casting player.
        caster: SeatId,
        /// Stack object handle.
        stack_handle: ObjHandle,
        /// Card identity (`None` for face-down casts unseen by viewer).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        card: Option<CardRef>,
        /// Whether cast face-down.
        face_down: bool,
        /// Cast method.
        cast_method: CastMethodTag,
        /// Originating zone.
        from_zone: ZoneKind,
    },
    /// An activated ability committed to the stack.
    AbilityActivatedCommitted {
        /// Activating player.
        activator: SeatId,
        /// Stack ability handle.
        stack_handle: ObjHandle,
        /// Originating source handle (in board or `lki_objects`).
        source_handle: ObjHandle,
        /// Ability ordinal on the source card, if known.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ability_ordinal: Option<u32>,
    },
    /// A triggered ability was placed on the stack.
    AbilityTriggeredPutOnStack {
        /// Controller of the triggered ability.
        controller: SeatId,
        /// Stack ability handle.
        stack_handle: ObjHandle,
        /// Originating source handle (in board or `lki_objects`).
        source_handle: ObjHandle,
        /// Trigger ordinal on the source card, if known.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ability_ordinal: Option<u32>,
    },
    /// A player's life total changed.
    LifeChanged {
        /// Affected player.
        seat: SeatId,
        /// Signed change.
        delta: i32,
        /// Resulting life total.
        new_life: i32,
        /// Whether caused by damage.
        is_damage: bool,
        /// Whether caused by combat damage.
        is_combat_damage: bool,
    },
    /// Damage was dealt to a player or permanent.
    DamageDealt {
        /// Damage source handle.
        source_handle: ObjHandle,
        /// Damaged player or permanent.
        target: TargetRef,
        /// Amount dealt.
        amount: u32,
        /// Whether combat damage.
        is_combat: bool,
        /// Whether source had deathtouch.
        deathtouch: bool,
    },
    /// Counters on a player or object changed.
    CountersChanged {
        /// Affected player or object.
        target: TargetRef,
        /// Canonical counter name (`"+1/+1"`, `"-1/-1"`, `"loyalty"`, `"poison"`, etc.).
        counter_type: String,
        /// Signed delta.
        delta: i32,
        /// Resulting counter count.
        new_count: u32,
    },
    /// A permanent tapped or untapped.
    PermanentTappedChanged {
        /// Permanent handle.
        handle: ObjHandle,
        /// Resulting tapped state.
        tapped: bool,
    },
    /// A permanent turned face-up or face-down.
    FaceTurned {
        /// Permanent handle.
        handle: ObjHandle,
        /// Resulting face-down state.
        face_down: bool,
        /// Revealed identity if visible to viewer.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        card: Option<CardRef>,
    },
    /// Attackers were declared.
    AttackersDeclared {
        /// Attacking seat.
        active_seat: SeatId,
        /// Declared attacks.
        attacks: Vec<DeclaredAttackFact>,
    },
    /// Blockers were declared.
    BlockersDeclared {
        /// Defending seat.
        defending_seat: SeatId,
        /// Declared blocks.
        blocks: Vec<DeclaredBlockFact>,
    },
    /// A global prevention shield, replacement, or delayed trigger was created.
    ShieldOrDelayedEffectCreated {
        /// Controlling seat.
        controller: SeatId,
        /// Source handle if applicable.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source_handle: Option<ObjHandle>,
        /// Structured effect summary.
        summary: GlobalEffectFact,
    },
    /// A public random rules outcome occurred.
    ChanceOutcome {
        /// Seat performing the flip/roll.
        seat: SeatId,
        /// Kind of chance event.
        chance_kind: ChanceKind,
        /// Outcome string (e.g., `"heads"`, `"14"`).
        result: String,
    },
    /// A player lost or conceded the game.
    PlayerEliminated {
        /// Eliminated seat.
        seat: SeatId,
        /// Elimination reason.
        reason: LossReasonTag,
    },
}

/// Day/Night global game designation (CR 730).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DayNightState {
    /// Neither day nor night has been established.
    #[default]
    Neither,
    /// It is day.
    Day,
    /// It is night.
    Night,
}

/// Active uncommitted CR 601.2 announcement metadata (visible ONLY to the acting controller).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InFlightAnnouncement {
    /// Opaque announcement identifier.
    pub announcement_id: String,
    /// Source object handle being cast or activated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_handle: Option<ObjHandle>,
    /// Card identity being cast, if applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card: Option<CardRef>,
    /// Cast method, if casting a spell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cast_method: Option<CastMethodTag>,
}

/// Self-contained per-viewer redacted game snapshot (`design/protocol.md` §2.4).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeatObservation {
    /// Viewing seat (`None` for public spectator view).
    pub viewer: Option<SeatId>,
    /// Current turn number (1-indexed once turn 1 begins, `0` during pregame).
    pub turn: u32,
    /// Active player seat.
    pub active_seat: SeatId,
    /// Seat currently holding priority (`None` during untap/cleanup/pregame).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority_seat: Option<SeatId>,
    /// Current phase.
    pub phase: PhaseKind,
    /// Current step.
    pub step: StepKind,
    /// Seats that have passed priority since the last action.
    #[serde(default)]
    pub passed_priority_seats: Vec<SeatId>,
    /// Day/Night state.
    #[serde(default)]
    pub day_night: DayNightState,
    /// Known queued extra turns, top-first.
    #[serde(default)]
    pub extra_turns_queued: Vec<SeatId>,
    /// Present ONLY for the acting controller while mid-announcement (CR 601.2a-h).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_flight: Option<InFlightAnnouncement>,
    /// Per-seat public and viewer-authorized private state.
    pub players: Vec<PlayerView>,
    /// Stack items ordered TOP-FIRST (`stack[0]` resolves next).
    #[serde(default)]
    pub stack: Vec<StackItemView>,
    /// Departed LKI objects still referenced by active stack items, effects, or prompts.
    #[serde(default)]
    pub lki_objects: Vec<LkiObjectView>,
    /// Active global continuous/prevention/delayed-trigger summaries visible to viewer.
    #[serde(default)]
    pub global_effects: Vec<GlobalEffectFact>,
    /// Forward-compatible vendor extension bag (`x_*` keys).
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        with = "crate::extensions"
    )]
    pub extensions: BTreeMap<String, serde_json::Value>,
}

/// Player status in the match.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum PlayerStatus {
    /// Still active in the game.
    Active,
    /// Eliminated by rules or card effect.
    Lost {
        /// Loss reason.
        reason: LossReasonTag,
    },
    /// Conceded.
    Conceded,
}

/// Player-level rules designation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PlayerDesignation {
    /// The Monarch.
    Monarch,
    /// Has the Initiative.
    Initiative,
    /// Has the City's Blessing.
    CitysBlessing,
    /// Start Your Engines! speed (`1..=4`).
    Speed {
        /// Current speed value.
        value: u8,
    },
    /// The Ring has tempted this player `count` times.
    RingTemptCount {
        /// Number of temptations.
        count: u8,
    },
}

/// Per-color unrestricted mana counts plus provenance-bearing restricted mana units.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManaPoolView {
    /// White unrestricted mana.
    pub white: u32,
    /// Blue unrestricted mana.
    pub blue: u32,
    /// Black unrestricted mana.
    pub black: u32,
    /// Red unrestricted mana.
    pub red: u32,
    /// Green unrestricted mana.
    pub green: u32,
    /// Colorless unrestricted mana.
    pub colorless: u32,
    /// Mana units with spending restrictions, snow provenance, or riders.
    #[serde(default)]
    pub restricted_units: Vec<RestrictedManaUnit>,
}

/// Individual mana unit with provenance, spending restrictions, or spell grants.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestrictedManaUnit {
    /// Unit color symbol (`"W"`, `"U"`, `"B"`, `"R"`, `"G"`, `"C"`).
    pub color: String,
    /// Quantity of identical units.
    pub amount: u32,
    /// Whether produced by a snow source.
    #[serde(default)]
    pub snow: bool,
    /// Originating permanent handle if observable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_handle: Option<ObjHandle>,
    /// Machine-readable restriction tag(s) (e.g., `"creature_spells_only"`, `"creature_type:Human"`).
    #[serde(default)]
    pub restrictions: Vec<String>,
    /// Rider/grant tags (e.g., `"cant_be_countered"`, `"enters_with_p1p1"`).
    #[serde(default)]
    pub grants: Vec<String>,
}

/// Placement certainty for a card known to be in a library.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum KnownLibraryPlacement {
    /// Known exact 0-based index from top of library.
    ExactFromTop {
        /// `0` = top card.
        index: u32,
    },
    /// Known exact 0-based index from bottom of library.
    ExactFromBottom {
        /// `0` = bottom card.
        index: u32,
    },
    /// Known to lie somewhere in `[start_inclusive, end_exclusive)` from top.
    InTopRange {
        /// Inclusive lower bound from top.
        start_inclusive: u32,
        /// Exclusive upper bound from top.
        end_exclusive: u32,
    },
}

/// One card known to the viewer inside a seat's library.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownLibraryEntry {
    /// Known card identity.
    pub card: CardRef,
    /// Exact or range placement.
    pub placement: KnownLibraryPlacement,
    /// Temporary handle present ONLY while actively inspecting/arranging or continuously revealing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_handle: Option<ObjHandle>,
}

/// Closed per-player turn-history tallies for Tier-1 hydration and evaluation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnHistoryFacts {
    /// Lands played this turn.
    pub lands_played: u32,
    /// Current land-play allowance for this turn.
    pub land_play_limit: u32,
    /// Cards drawn this turn.
    pub cards_drawn: u32,
    /// Spells cast this turn.
    pub spells_cast: u32,
    /// Noncreature spells cast this turn.
    pub noncreature_spells_cast: u32,
    /// Creatures controlled by this player that died this turn.
    pub creatures_died: u32,
    /// Nonland permanents that entered under this player's control this turn.
    pub nonland_permanents_entered: u32,
    /// Total life gained this turn.
    pub life_gained: u32,
    /// Total life lost this turn.
    pub life_lost: u32,
    /// Combat damage taken this turn.
    pub combat_damage_taken: u32,
    /// Total damage taken this turn.
    pub total_damage_taken: u32,
    /// Attackers declared by this player this turn.
    pub attackers_declared_count: u32,
    /// Whether this player descended this turn (LCI).
    pub descended: bool,
    /// Whether this player committed a crime this turn (OTJ).
    pub committed_crime: bool,
}

/// Per-seat public and viewer-authorized private state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlayerView {
    /// Seat index.
    pub seat: SeatId,
    /// Active / lost / conceded status.
    pub status: PlayerStatus,
    /// Seat currently controlling this player's decisions (CR 720 Mindslaver).
    pub controlled_by: SeatId,
    /// Current life total.
    pub life: i32,
    /// Starting life total (never guessed as 20 vs 40).
    pub starting_life: i32,
    /// Player counters (`"poison"`, `"energy"`, `"experience"`, `"rad"`, etc.).
    #[serde(default)]
    pub counters: BTreeMap<String, u32>,
    /// Active player designations.
    #[serde(default)]
    pub designations: Vec<PlayerDesignation>,
    /// Current floating mana pool.
    #[serde(default)]
    pub mana_pool: ManaPoolView,
    /// Number of cards in hand.
    pub hand_count: u32,
    /// Number of cards in library.
    pub library_count: u32,
    /// Number of cards in sideboard / outside game.
    pub sideboard_count: u32,
    /// Full hand objects ONLY when viewer has full hand visibility (`seat == viewer`, Telepathy, or Mindslaver).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hand: Option<Vec<ZoneObjectView>>,
    /// Canonically sorted known hand cards when `hand` is `None`.
    #[serde(default)]
    pub known_hand_cards: Vec<CardRef>,
    /// Known library entries (exact positions or `[start, end)` ranges).
    #[serde(default)]
    pub known_library: Vec<KnownLibraryEntry>,
    /// Permanents controlled by this seat.
    #[serde(default)]
    pub battlefield: Vec<PermanentView>,
    /// Graveyard cards ordered bottom-to-top (`last()` is top of graveyard).
    #[serde(default)]
    pub graveyard: Vec<ZoneObjectView>,
    /// Exiled cards owned by this seat.
    #[serde(default)]
    pub exile: Vec<ZoneObjectView>,
    /// Command-zone objects owned by this seat (commanders, emblems, companions).
    #[serde(default)]
    pub command: Vec<ZoneObjectView>,
    /// Commander combat damage taken per commander object handle.
    #[serde(default)]
    pub commander_damage_taken: BTreeMap<ObjHandle, u32>,
    /// Turn tallies.
    #[serde(default)]
    pub turn_history: TurnHistoryFacts,
}

/// Parameterized keyword instance closing `Ward` / `Protection` / `Annihilator`
/// snapshot blind spots.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum KeywordInstance {
    /// Simple unparameterized keyword (`"flying"`, `"first_strike"`, `"deathtouch"`, etc.).
    Simple {
        /// Canonical snake-case keyword name.
        name: String,
    },
    /// Cost-parameterized keyword (`"ward"`, `"equip"`, `"kicker"`, etc.).
    WithCost {
        /// Keyword name.
        name: String,
        /// Mana/text cost parameter (e.g., `"{2}"`).
        cost: String,
    },
    /// Quality-parameterized keyword (`"protection"`, `"hexproof_from"`, `"landwalk"`).
    WithQuality {
        /// Keyword name.
        name: String,
        /// Quality string (e.g., `"red"`, `"creatures"`, `"island"`).
        quality: String,
    },
    /// Numeric-parameterized keyword (`"annihilator"`, `"toxic"`, `"bushido"`, `"afflict"`).
    WithAmount {
        /// Keyword name.
        name: String,
        /// Numeric parameter.
        amount: u32,
    },
}

/// Post-CR-613 derived object characteristics.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CharacteristicsView {
    /// Supertypes (`"Basic"`, `"Legendary"`, `"Snow"`, `"World"`).
    #[serde(default)]
    pub supertypes: Vec<String>,
    /// Card types (`"Creature"`, `"Artifact"`, `"Enchantment"`, `"Land"`, `"Planeswalker"`, `"Battle"`, `"Instant"`, `"Sorcery"`, `"Kindred"`).
    #[serde(default)]
    pub types: Vec<String>,
    /// Subtypes (`"Human"`, `"Mountain"`, `"Aura"`, `"Equipment"`, `"Vehicle"`, etc.).
    #[serde(default)]
    pub subtypes: Vec<String>,
    /// Colors (`"W"`, `"U"`, `"B"`, `"R"`, `"G"`).
    #[serde(default)]
    pub colors: Vec<String>,
    /// Mana cost string (e.g., `"{1}{R}"`), if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mana_cost: Option<String>,
    /// Mana value.
    #[serde(default)]
    pub mana_value: u32,
    /// Derived power for creatures.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub power: Option<i32>,
    /// Derived toughness for creatures.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toughness: Option<i32>,
    /// Derived loyalty for planeswalkers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loyalty: Option<i32>,
    /// Derived defense for battles.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub defense: Option<i32>,
    /// Derived keywords (including parameterized keywords).
    #[serde(default)]
    pub keywords: Vec<KeywordInstance>,
}

/// CR 613 continuous-effect layer tag.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LayerTag {
    /// Layer 1: Copy effects.
    Copy,
    /// Layer 2: Control-changing effects.
    Control,
    /// Layer 3: Text-changing effects.
    Text,
    /// Layer 4: Type-changing effects.
    Type,
    /// Layer 5: Color-changing effects.
    Color,
    /// Layer 6: Ability-adding/removing effects.
    Ability,
    /// Layer 7: Power/toughness effects.
    PowerToughness,
}

/// Duration tag for temporary effects and play permissions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DurationTag {
    /// Until end of the current turn.
    UntilEndOfTurn,
    /// Until end of the current combat phase.
    ThisCombat,
    /// Until the specified player's next turn (or next untap/end step).
    UntilNextTurnOf {
        /// Reference seat.
        seat: SeatId,
    },
    /// As long as the source object remains on the battlefield.
    WhileSourceOnBattlefield,
    /// Indefinite / perpetual / until card leaves zone.
    Perpetual,
}

/// Optional structured summary of an active continuous modifier on a permanent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveModifierFact {
    /// Primary CR 613 layer.
    pub layer: LayerTag,
    /// Duration.
    pub duration: DurationTag,
    /// Power/toughness delta if applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pt_delta: Option<(i32, i32)>,
    /// Added keywords.
    #[serde(default)]
    pub added_keywords: Vec<KeywordInstance>,
    /// Removed keyword names.
    #[serde(default)]
    pub removed_keywords: Vec<String>,
    /// Non-keyword granted ability descriptions (only for runtime grants).
    #[serde(default)]
    pub granted_ability_texts: Vec<String>,
    /// Originating source handle if observable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<ObjHandle>,
}

/// Permission to play or cast a card from a non-hand zone (impulse exile, Plot,
/// Foretell, Adventure, Flashback, Escape).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlayPermissionFact {
    /// Seat holding the permission.
    pub holder: SeatId,
    /// Allowed cast/play method.
    pub cast_method: CastMethodTag,
    /// Expiration duration.
    pub expires: DurationTag,
    /// Optional alternative mana cost string (`None` = normal cost, `"0"` = free).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alt_cost: Option<String>,
}

/// Linked-object relation (e.g., *Banishing Light* exile link, Imprint, Soulbond).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkedObjectFact {
    /// Relation tag (`"exiled_with"`, `"imprinted"`, `"chosen_permanent"`, `"encoded"`).
    pub relation: String,
    /// Linked object handle.
    pub handle: ObjHandle,
}

/// Chosen persistent value on a permanent (e.g., *Cavern of Souls* creature type,
/// *Pithing Needle* card name).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChosenValueFact {
    /// Domain (`"color"`, `"creature_type"`, `"card_name"`, `"basic_land_type"`, etc.).
    pub domain: String,
    /// Chosen value.
    pub value: String,
}

/// Battlefield permanent view with derived characteristics and semantic facts.
#[expect(
    clippy::struct_excessive_bools,
    reason = "wire DTO exposes independent permanent status flags as flat JSON booleans"
)]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermanentView {
    /// CR 400.7 per-viewer opaque handle.
    pub handle: ObjHandle,
    /// Owner seat.
    pub owner: SeatId,
    /// Controller seat.
    pub controller: SeatId,
    /// Turn number when current controller gained control (summoning sickness reference).
    pub controlled_since_turn: u32,
    /// Printed card identity (`None` for face-down permanents unseen by viewer).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card: Option<CardRef>,
    /// Copiable card identity when `is_copy == true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copiable_card: Option<CardRef>,
    /// Post-CR-613 derived characteristics.
    pub derived: CharacteristicsView,
    /// Counters on this permanent.
    #[serde(default)]
    pub counters: BTreeMap<String, u32>,
    /// Optional structured active continuous-effect modifiers.
    #[serde(default)]
    pub modifiers_summary: Vec<ActiveModifierFact>,
    /// Attached-to permanent or player handle, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attached_to: Option<TargetRef>,
    /// Soulbond-paired creature handle, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paired_with: Option<ObjHandle>,
    /// Linked objects (exiled-with, imprint, etc.).
    #[serde(default)]
    pub linked_objects: Vec<LinkedObjectFact>,
    /// Chosen permanent values (creature type, color, card name, etc.).
    #[serde(default)]
    pub chosen_values: Vec<ChosenValueFact>,
    /// Current attack target if attacking.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attacking: Option<AttackTargetRef>,
    /// Persists after blockers leave combat (CR 509.1h).
    #[serde(default)]
    pub became_blocked: bool,
    /// Blockers currently blocking this attacker.
    #[serde(default)]
    pub blocked_by: Vec<ObjHandle>,
    /// Attackers this permanent is blocking.
    #[serde(default)]
    pub blocking: Vec<ObjHandle>,
    /// Whether this creature dealt first-strike combat damage this combat.
    #[serde(default)]
    pub dealt_first_strike_damage: bool,
    /// Optional banding group ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub band_id: Option<u32>,
    /// Tapped flag.
    #[serde(default)]
    pub tapped: bool,
    /// Summoning-sick flag.
    #[serde(default)]
    pub summoning_sick: bool,
    /// Face-down flag.
    #[serde(default)]
    pub face_down: bool,
    /// Token flag.
    #[serde(default)]
    pub is_token: bool,
    /// Copy flag.
    #[serde(default)]
    pub is_copy: bool,
    /// Phased-out flag.
    #[serde(default)]
    pub phased_out: bool,
    /// Transformed flag.
    #[serde(default)]
    pub transformed: bool,
    /// Flipped flag.
    #[serde(default)]
    pub flipped: bool,
    /// Marked damage.
    #[serde(default)]
    pub damage_marked: u32,
    /// Whether any marked damage came from a source with deathtouch.
    #[serde(default)]
    pub deathtouch_damage_marked: bool,
}

/// Non-battlefield visible object (hand, graveyard, exile, command).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoneObjectView {
    /// CR 400.7 per-viewer opaque handle.
    pub handle: ObjHandle,
    /// Owner seat.
    pub owner: SeatId,
    /// Card identity (`None` for face-down exile unseen by viewer).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card: Option<CardRef>,
    /// Face-down flag (e.g., Foretold/Plotted/Bomat Courier exile).
    #[serde(default)]
    pub face_down: bool,
    /// Counters on this card in exile/command (e.g., time counters for Suspend).
    #[serde(default)]
    pub counters: BTreeMap<String, u32>,
    /// Active play/cast permissions from this zone.
    #[serde(default)]
    pub play_permissions: Vec<PlayPermissionFact>,
    /// Number of times this commander was cast from Command zone (commander tax).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commander_cast_count: Option<u32>,
}

/// Kind of object on the stack.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StackItemKind {
    /// A cast spell or copy of a spell.
    Spell,
    /// An activated ability on the stack.
    ActivatedAbility,
    /// A triggered ability on the stack.
    TriggeredAbility,
}

/// Chosen target binding on a stack item.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetBinding {
    /// Target slot index.
    pub slot_id: u16,
    /// Target reference.
    pub target: TargetRef,
}

/// Chosen division binding on a stack item (CR 601.2d).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DivisionBinding {
    /// Target receiving this share.
    pub target: TargetRef,
    /// Allocated amount.
    pub amount: u32,
}

/// Paid optional/additional cost fact on a stack item.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PaidChoiceFact {
    /// Kicker paid (`times` supports Multikicker / Squad).
    Kicked {
        /// Number of times kicked.
        times: u32,
    },
    /// Bargain paid.
    Bargained,
    /// Offspring paid.
    Offspring,
    /// Gift promised to a seat.
    Gift {
        /// Recipient seat.
        recipient: SeatId,
    },
    /// Convoke / Improvise / Harmonize tapped permanents.
    TappedToPay {
        /// Permanents tapped.
        handles: Vec<ObjHandle>,
    },
    /// Generic named optional cost paid.
    Other {
        /// Machine tag.
        tag: String,
    },
}

/// Stack entry view (`stack[0]` is top of stack and resolves next).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackItemView {
    /// Stack object/ability handle.
    pub handle: ObjHandle,
    /// `0` = top of stack.
    pub position_from_top: u32,
    /// `0` = bottom of stack.
    pub position_from_bottom: u32,
    /// Spell vs activated vs triggered ability.
    pub kind: StackItemKind,
    /// Controller seat.
    pub controller: SeatId,
    /// Owner seat.
    pub owner: SeatId,
    /// Spell/source card identity if visible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card: Option<CardRef>,
    /// Source permanent/card handle (in board or `lki_objects`) for abilities.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_handle: Option<ObjHandle>,
    /// Ability ordinal on the source card, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ability_ordinal: Option<u32>,
    /// Optional concise ability rule text for disambiguation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ability_text: Option<String>,
    /// Cast method for spells.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cast_method: Option<CastMethodTag>,
    /// Ordered chosen mode ordinals (preserves repeated-mode multiplicity).
    #[serde(default)]
    pub modes_chosen: Vec<u32>,
    /// Chosen X value, if applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x_value: Option<u32>,
    /// Chosen targets.
    #[serde(default)]
    pub targets: Vec<TargetBinding>,
    /// Chosen damage/counter divisions.
    #[serde(default)]
    pub divisions: Vec<DivisionBinding>,
    /// Optional/additional costs paid.
    #[serde(default)]
    pub paid_choices: Vec<PaidChoiceFact>,
}

/// Last-known information snapshot for a departed object still referenced by
/// an active stack ability, effect, or prompt (CR 400.7 / CR 609.7a).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LkiObjectView {
    /// Departed object's prior handle.
    pub handle: ObjHandle,
    /// Last zone the object occupied.
    pub last_zone: ZoneKind,
    /// Owner seat.
    pub owner: SeatId,
    /// Last controller seat.
    pub controller: SeatId,
    /// Printed card identity if visible before departure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card: Option<CardRef>,
    /// Last-known derived characteristics.
    pub derived: CharacteristicsView,
    /// Last-known counters.
    #[serde(default)]
    pub counters: BTreeMap<String, u32>,
}

/// Global prevention shield, replacement, or delayed trigger visible to viewer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GlobalEffectFact {
    /// Effect category (`"damage_prevention"`, `"protection_shield"`, `"delayed_trigger"`, `"cant_cast"`, etc.).
    pub category: String,
    /// Controlling seat.
    pub controller: SeatId,
    /// Duration.
    pub duration: DurationTag,
    /// Optional remaining prevention amount.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amount_remaining: Option<u32>,
    /// Optional affected player or permanent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<TargetRef>,
    /// Optional source handle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_handle: Option<ObjHandle>,
}
