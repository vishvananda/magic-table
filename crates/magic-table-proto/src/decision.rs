#![forbid(clippy::wildcard_enum_match_arm)]

//! Closed 14-variant typed decision prompt & answer protocol (`design/protocol.md` §3).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::card::{CardRef, CastMethodTag};
use crate::ids::{AttackTargetRef, ChoiceId, InteractionId, ObjHandle, SeatId, TargetRef};
use crate::observation::{RestrictedManaUnit, ZoneKind};

/// Prompt slot concurrency kind (supports simultaneous pregame mulligans).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptSlotKind {
    /// Standard sequential decision slot.
    Normal,
    /// Simultaneous pregame mulligan keep/mulligan decision.
    SimultaneousMulligan,
    /// Simultaneous pregame London mulligan bottom-cards decision.
    SimultaneousOpeningBottom,
}

/// Finite machine-readable rules reason for a [`DecisionPrompt`] (never prose).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DecisionPurpose {
    /// Priority window.
    Priority,
    /// Pregame play/draw choice.
    PlayOrDraw,
    /// Pregame keep/mulligan choice.
    MulliganKeepOrToss,
    /// London mulligan bottom-cards choice.
    OpeningHandBottom,
    /// Optional "you may" trigger or effect.
    OptionalMay,
    /// Optional additional cost election (Kicker, Bargain, Splice, Miracle, Madness).
    OptionalCost,
    /// Pay-unless choice (Rhystic Study, Mana Leak, Ward).
    UnlessPayChoice,
    /// Choose spell/ability cast variant (e.g., face/alt cost).
    ChooseCastVariant,
    /// CR 601.2b modal choice.
    AnnounceModes,
    /// CR 601.2b variable X announcement.
    AnnounceX,
    /// CR 601.2c target selection.
    AnnounceTargets,
    /// Triggered ability target selection.
    TriggerTargets,
    /// Retargeting an existing spell/ability.
    RetargetSpell,
    /// CR 601.2d damage/counter division.
    DivideDamageOrCounters,
    /// Interactive mana payment or hybrid/Phyrexian pip choice.
    PayManaCost,
    /// Cleanup step discard to hand size.
    CleanupDiscard,
    /// Effect-driven discard.
    EffectDiscard,
    /// Sacrifice cost or effect.
    Sacrifice,
    /// Exile cost (Delve, Escape, Craft).
    ExileCost,
    /// Tap cost (Convoke, Crew, Saddle, Harmonize).
    TapCost,
    /// Library search.
    SearchLibrary,
    /// Legend rule keep choice.
    KeepLegend,
    /// Proliferate permanent/player subset.
    Proliferate,
    /// Scry.
    Scry,
    /// Surveil.
    Surveil,
    /// Reorder top of library (Ponder, Brainstorm).
    ReorderLibraryTop,
    /// Multi-bucket look and distribute (Impulse, Collected Company).
    LookAndDistribute,
    /// Pile split (Fact or Fiction).
    SplitIntoPiles,
    /// Simultaneous trigger ordering (CR 603.3b).
    OrderSimultaneousTriggers,
    /// CR 616.1 replacement effect selection.
    ChooseReplacement,
    /// Legacy pre-Foundations blocker damage assignment order (Ironsmith compat).
    LegacyBlockerDamageOrder,
    /// Declare attackers step.
    DeclareAttackers,
    /// Declare blockers step.
    DeclareBlockers,
    /// Combat damage assignment.
    AssignCombatDamage,
    /// Choose color / creature type / card name / dungeon room / pile.
    ChooseValue,
    /// Between-games Bo3 sideboarding.
    BetweenGamesSideboard,
    /// Propose or respond to a CR 733.2 loop shortcut.
    LoopShortcut,
    /// Forward-compatible tagged purpose for novel mechanics.
    Other {
        /// Machine-readable tag (e.g., `"x_venture_dungeon"`).
        tag: String,
    },
}

/// Finite action classification on [`CandidateSemantic`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionCode {
    /// Pass priority.
    PassPriority,
    /// Play a land.
    PlayLand,
    /// Cast a spell.
    CastSpell,
    /// Activate a non-mana ability.
    ActivateAbility,
    /// Activate a mana ability.
    ActivateManaAbility,
    /// Special action (`TurnFaceUp`, Foretell, Plot, Suspend, Companion, `UnlockDoor`, `RollPlanarDie`).
    TakeSpecialAction,
    /// Equip / Crew / Saddle / Station keyword action.
    KeywordBoardAction,
    /// Keep opening hand / accept / yes / pay.
    Accept,
    /// Mulligan / decline / no.
    Decline,
    /// Choose play first.
    PlayFirst,
    /// Choose draw first.
    DrawFirst,
    /// Apply replacement effect.
    ApplyReplacement,
}

/// Finite tactical intent tag on [`CandidateSemantic`] (eliminates prose parsing).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntentCode {
    /// Deals damage.
    Damage,
    /// Destroys target.
    Destroy,
    /// Counters spell/ability.
    Counter,
    /// Draws cards.
    Draw,
    /// Forces discard.
    Discard,
    /// Positive stat/keyword buff.
    Buff,
    /// Negative stat/keyword debuff.
    Debuff,
    /// Gains life.
    GainLife,
    /// Loses life.
    LoseLife,
    /// Mills cards.
    Mill,
    /// Sacrifices permanent.
    Sacrifice,
    /// Returns to hand/battlefield.
    Return,
    /// Exiles object.
    Exile,
    /// Taps permanent.
    Tap,
    /// Untaps permanent.
    Untap,
    /// Attaches Aura/Equipment.
    Attach,
    /// Copies object/spell.
    Copy,
    /// Gains control.
    GainControl,
    /// Prevents damage.
    PreventDamage,
}

/// Zone destination tag for card movement and `ArrangeCards` buckets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ZoneDestination {
    /// Top of library.
    LibraryTop,
    /// Bottom of library.
    LibraryBottom,
    /// Hand.
    Hand,
    /// Graveyard.
    Graveyard,
    /// Exile (face-up).
    Exile,
    /// Exile (face-down).
    ExileFaceDown,
    /// Battlefield (face-up).
    Battlefield,
    /// Battlefield (face-down).
    BattlefieldFaceDown,
    /// Named pile partition (`Fact or Fiction`).
    Pile,
}

/// Structured machine-readable metadata attached to decision options so bots
/// never parse English prose labels.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CandidateSemantic {
    /// Action classification.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<ActionCode>,
    /// Spell cast method, if casting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cast_method: Option<CastMethodTag>,
    /// Originating object handle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_handle: Option<ObjHandle>,
    /// Card identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card: Option<CardRef>,
    /// Ability ordinal on the source card.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ability_ordinal: Option<u32>,
    /// Primary target if inline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<TargetRef>,
    /// Structured tactical intents.
    #[serde(default)]
    pub intents: Vec<IntentCode>,
    /// Boolean meaning (`Some(true)` = yes/keep/pay, `Some(false)` = no/mulligan/decline).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boolean_value: Option<bool>,
    /// Destination zone if applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination: Option<ZoneDestination>,
    /// Optional mana cost hint (e.g., `"{1}{R}"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mana_cost_hint: Option<String>,
    /// Optional life cost hint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub life_cost_hint: Option<i32>,
    /// Strictly for human logs/debugging; bots MUST NOT parse this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub debug_label: Option<String>,
}

/// Top-level fenced decision prompt emitted by a Host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecisionPrompt {
    /// Monotonic per-game decision sequence number.
    pub decision_seq: u64,
    /// Opaque fence echoed back by [`DecisionAnswer`].
    pub interaction_id: InteractionId,
    /// Player object making the game decision (CR 102.1).
    pub affected_seat: SeatId,
    /// Authorized agent seat answering (differs from `affected_seat` under CR 720 Mindslaver).
    pub controller_seat: SeatId,
    /// Sequential vs simultaneous pregame slot.
    #[serde(default = "default_slot_kind")]
    pub slot_kind: PromptSlotKind,
    /// Machine-readable rules reason.
    pub purpose: DecisionPurpose,
    /// Originating spell/permanent/ability handle (`observation` or `lki_objects`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_handle: Option<ObjHandle>,
    /// Originating card identity, if applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_card: Option<CardRef>,
    /// True during uncommitted CR 601.2a-h announcements.
    #[serde(default)]
    pub can_cancel: bool,
    /// True when no forward completion exists and the bot must submit `Cancel`.
    #[serde(default)]
    pub cancel_only: bool,
    /// Closed typed prompt payload.
    pub spec: PromptSpec,
    /// Forward-compatible vendor extension bag.
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        with = "crate::extensions"
    )]
    pub extensions: BTreeMap<String, serde_json::Value>,
}

const fn default_slot_kind() -> PromptSlotKind {
    PromptSlotKind::Normal
}

/// Top-level decision response submitted by a Bot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "answer_kind", content = "data", rename_all = "snake_case")]
pub enum DecisionAnswer {
    /// Submit a typed answer matching the active `DecisionPrompt::spec`.
    Submit {
        /// Must match `DecisionPrompt::interaction_id`.
        interaction_id: InteractionId,
        /// Typed answer payload.
        payload: AnswerSpec,
    },
    /// Abort current uncommitted `in_flight` announcement (valid iff `can_cancel == true`).
    Cancel {
        /// Must match `DecisionPrompt::interaction_id`.
        interaction_id: InteractionId,
    },
    /// Concede the match for `controller_seat` itself (never for a Mindslaver-controlled seat).
    Concede,
}

/// Option inside [`PromptSpec::SelectAction`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionOption {
    /// Opaque choice ID echoed by [`AnswerSpec::Choose`].
    pub choice_id: ChoiceId,
    /// Structured semantics.
    pub semantic: CandidateSemantic,
}

/// Option inside [`PromptSpec::SelectModes`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModeOption {
    /// Opaque choice ID.
    pub choice_id: ChoiceId,
    /// Zero-based printed mode ordinal.
    pub ordinal: u32,
    /// Maximum times this mode may be picked (`1` normally, `>1` for Confluences).
    pub max_picks: u32,
    /// Optional per-mode weight (Bloomburrow pawprint budgets, CR 700.2i).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weight: Option<u32>,
    /// Optional additional mana cost string (Spree / Escalate).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_delta: Option<String>,
    /// Structured intents.
    #[serde(default)]
    pub intents: Vec<IntentCode>,
    /// Optional debug label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub debug_label: Option<String>,
}

/// Variable specification inside [`PromptSpec::ChooseNumber`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NumberVarSpec {
    /// Variable slot index.
    pub var_id: u16,
    /// Machine role (`"x_value"`, `"y_value"`, `"life_amount"`, `"number"`).
    pub role: String,
    /// Inclusive lower bound.
    pub min: i32,
    /// Inclusive upper bound.
    pub max: i32,
    /// Optional suggested default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested: Option<i32>,
}

/// Candidate inside [`TargetSlotSpec`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetOption {
    /// Opaque choice ID.
    pub choice_id: ChoiceId,
    /// Player or object target.
    pub target: TargetRef,
}

/// One target slot inside [`PromptSpec::SelectTargets`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetSlotSpec {
    /// Slot index.
    pub slot_id: u16,
    /// Primary tactical intent for this slot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<IntentCode>,
    /// Minimum targets required for this slot.
    pub min: u32,
    /// Maximum targets allowed for this slot.
    pub max: u32,
    /// Legal target candidates.
    pub candidates: Vec<TargetOption>,
}

/// Cross-slot or within-slot target relationship rule.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TargetRelationRule {
    /// All targets across the listed slots must be distinct.
    DistinctAcrossSlots {
        /// Slot IDs.
        slots: Vec<u16>,
    },
    /// At most one target per controller.
    OnePerController {
        /// Slot ID.
        slot_id: u16,
    },
    /// Engine validates a complex card-specific relation on submit.
    EngineValidated {
        /// Short machine tag.
        tag: String,
    },
}

/// Chosen picks for one target slot in [`AnswerSpec::Targets`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetSlotPick {
    /// Matching slot index.
    pub slot_id: u16,
    /// Chosen `TargetOption::choice_id`s.
    pub picks: Vec<ChoiceId>,
}

/// Purpose of [`PromptSpec::AssignAmounts`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AmountPurpose {
    /// CR 601.2d divided spell/ability damage.
    DivideDamage,
    /// Divided counters placement.
    DivideCounters,
    /// Remove counters cost.
    RemoveCountersCost,
    /// Distribute life or energy.
    DistributeResource,
}

/// Receiver row in [`PromptSpec::AssignAmounts`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AmountReceiverSpec {
    /// Opaque receiver ID.
    pub choice_id: ChoiceId,
    /// Target receiving the amount.
    pub target: TargetRef,
    /// Inclusive minimum amount.
    pub min: u32,
    /// Inclusive maximum amount.
    pub max: u32,
}

/// One assigned amount in [`AnswerSpec::Amounts`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AmountAssignment {
    /// Matching receiver ID.
    pub choice_id: ChoiceId,
    /// Assigned amount.
    pub amount: u32,
}

/// One step in a suggested or submitted mana payment plan.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManaTapStep {
    /// Source permanent handle.
    pub source_handle: ObjHandle,
    /// Mana ability ordinal on that source.
    pub ability_ordinal: u32,
    /// Chosen color produced if the mana ability is multi-color (`"W"`, `"U"`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chosen_color: Option<String>,
}

/// Available mana source option in [`PromptSpec::PayMana`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManaSourceOption {
    /// Opaque choice ID.
    pub choice_id: ChoiceId,
    /// Source permanent handle.
    pub source_handle: ObjHandle,
    /// Mana ability ordinal.
    pub ability_ordinal: u32,
    /// Colors or symbols this activation can produce.
    pub produces: Vec<String>,
    /// True if activating sacrifices or exiles the source.
    #[serde(default)]
    pub sacrifices_source: bool,
    /// Optional life cost.
    #[serde(default)]
    pub life_cost: u32,
}

/// Answer variants for [`PromptSpec::PayMana`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mana_action", rename_all = "snake_case")]
pub enum ManaAnswer {
    /// Confirm the host's suggested auto-tap plan.
    ConfirmAuto,
    /// Activate one or more mana sources.
    ActivateSources {
        /// Ordered source activations.
        steps: Vec<ManaTapStep>,
    },
    /// Choose a specific hybrid/Phyrexian pip option.
    ChoosePip {
        /// Chosen pip option ID.
        choice_id: ChoiceId,
    },
}

/// Candidate object in [`PromptSpec::SelectObjects`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjectOption {
    /// Opaque choice ID.
    pub choice_id: ChoiceId,
    /// Object handle (when in a visible/looked zone).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<ObjHandle>,
    /// Zone of the object.
    pub zone: ZoneKind,
    /// Card identity if visible to viewer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card: Option<CardRef>,
    /// Optional semantic role (e.g., `"sacrifice"`, `"discard"`, `"proliferate_player"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
}

/// Subset selection constraint on [`PromptSpec::SelectObjects`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SelectionConstraint {
    /// Choose between `min` and `max` distinct objects.
    Count {
        /// Minimum count.
        min: u32,
        /// Maximum count.
        max: u32,
    },
    /// Choose objects whose summed metric (power, mana value) satisfies bounds.
    Aggregate {
        /// Metric name (`"power"`, `"mana_value"`, `"toughness"`).
        metric: String,
        /// Minimum total.
        min_total: i32,
        /// Maximum total (`None` = unbounded above).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_total: Option<i32>,
    },
    /// Engine validates a complex card-specific subset predicate on submit.
    EngineValidated {
        /// Machine tag.
        tag: String,
    },
}

/// Looked-at card in [`PromptSpec::ArrangeCards`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LookedCard {
    /// Temporary or zone handle.
    pub handle: ObjHandle,
    /// Card identity.
    pub card: CardRef,
}

/// Destination bucket in [`PromptSpec::ArrangeCards`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArrangeBucketSpec {
    /// Stable bucket identifier (`"top"`, `"bottom"`, `"graveyard"`, `"hand"`, `"pile_0"`).
    pub bucket_id: String,
    /// Semantic destination.
    pub destination: ZoneDestination,
    /// Whether relative order within this bucket matters (index 0 = top of library).
    pub ordered: bool,
    /// Inclusive minimum cards in this bucket.
    pub min: u32,
    /// Inclusive maximum cards in this bucket.
    pub max: u32,
}

/// One bucket assignment in [`AnswerSpec::Arrange`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArrangeBucketPick {
    /// Matching `ArrangeBucketSpec::bucket_id`.
    pub bucket_id: String,
    /// Ordered card handles placed into this bucket.
    pub cards: Vec<ObjHandle>,
}

/// Ordering direction convention on [`PromptSpec::OrderObjects`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderConvention {
    /// Index `0` resolves/receives damage FIRST (canonical across all 5 engines).
    FirstResolvesFirst,
}

/// Item to order in [`PromptSpec::OrderObjects`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderItem {
    /// Opaque choice ID.
    pub choice_id: ChoiceId,
    /// Object/trigger handle if applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<ObjHandle>,
    /// Originating source handle for pending triggers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_handle: Option<ObjHandle>,
    /// Structured intents.
    #[serde(default)]
    pub intents: Vec<IntentCode>,
    /// Optional debug label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub debug_label: Option<String>,
}

/// Valid attack target option on [`AttackerSpec`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttackTargetOption {
    /// Defending player, planeswalker, or battle.
    pub target: AttackTargetRef,
    /// True if this attacker MUST attack this target if able (e.g., Goad).
    #[serde(default)]
    pub must_attack_target: bool,
}

/// Eligible attacker in [`PromptSpec::DeclareAttackers`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttackerSpec {
    /// Eligible creature handle.
    pub attacker: ObjHandle,
    /// Legal targets for this attacker.
    pub targets: Vec<AttackTargetOption>,
    /// True if this creature must attack if able.
    #[serde(default)]
    pub must_attack: bool,
    /// True if this creature has Banding.
    #[serde(default)]
    pub has_banding: bool,
}

/// One chosen attack in [`AnswerSpec::Attackers`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttackPick {
    /// Attacking creature handle.
    pub attacker: ObjHandle,
    /// Chosen target.
    pub target: AttackTargetRef,
}

/// Eligible blocker in [`PromptSpec::DeclareBlockers`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockerSpec {
    /// Eligible blocking creature handle.
    pub blocker: ObjHandle,
    /// Attackers this blocker may legally block.
    pub valid_attackers: Vec<ObjHandle>,
    /// Maximum attackers this blocker may block simultaneously (usually `1`).
    pub max_attackers: u32,
    /// True if this creature must block if able.
    #[serde(default)]
    pub must_block: bool,
}

/// Per-attacker blocking constraint in [`PromptSpec::DeclareBlockers`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttackerConstraint {
    /// Attacking creature handle.
    pub attacker: ObjHandle,
    /// Minimum blockers if blocked (`2` for Menace, `1` normally).
    pub min_blockers_if_blocked: u32,
    /// Maximum blockers allowed (`None` = unlimited).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_blockers: Option<u32>,
}

/// One blocker assignment in [`AnswerSpec::Blockers`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockPick {
    /// Blocking creature handle.
    pub blocker: ObjHandle,
    /// Attackers blocked by this creature.
    pub attackers: Vec<ObjHandle>,
}

/// One combat damage receiver on [`CombatDamageSourceSpec`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CombatDamageReceiverSpec {
    /// Blocker or defending player/planeswalker/battle.
    pub target: TargetRef,
    /// Inclusive minimum damage assignable.
    pub min: u32,
    /// Inclusive maximum damage assignable.
    pub max: u32,
    /// Lethal damage threshold hint (1 if deathtouch, else `toughness - damage_marked`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lethal_hint: Option<u32>,
    /// True if earlier receivers in `receivers` must receive lethal damage first
    /// (trample defender spill, or Ironsmith legacy blocker order).
    #[serde(default)]
    pub requires_previous_lethal: bool,
}

/// One combat damage assigner in [`PromptSpec::AssignCombatDamage`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CombatDamageSourceSpec {
    /// Damage-dealing creature handle.
    pub source: ObjHandle,
    /// Total combat damage to assign.
    pub total_damage: u32,
    /// True if source has deathtouch.
    #[serde(default)]
    pub deathtouch: bool,
    /// True if source has trample.
    #[serde(default)]
    pub trample: bool,
    /// True if source may assign combat damage as though unblocked (Thorn Elemental).
    #[serde(default)]
    pub can_assign_unblocked: bool,
    /// Legal receivers in order.
    pub receivers: Vec<CombatDamageReceiverSpec>,
    /// Optional legal default in receiver order, including explicit zeros.
    /// A client may change any amount before submitting the complete split.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suggested_amounts: Vec<u32>,
}

impl CombatDamageSourceSpec {
    /// Bind a complete in-range suggestion to its receivers. The host remains
    /// responsible for the legality of interactions between assignments.
    #[must_use]
    pub fn suggested_split(&self) -> Option<SourceDamageSplit> {
        if self.suggested_amounts.is_empty() || self.suggested_amounts.len() != self.receivers.len()
        {
            return None;
        }
        let mut total = 0u32;
        let mut assignments = Vec::with_capacity(self.receivers.len());
        for (receiver, &amount) in self.receivers.iter().zip(&self.suggested_amounts) {
            if !(receiver.min..=receiver.max).contains(&amount) {
                return None;
            }
            total = total.checked_add(amount)?;
            assignments.push((receiver.target, amount));
        }
        (total == self.total_damage).then_some(SourceDamageSplit {
            source: self.source,
            assignments,
        })
    }
}

/// One source's chosen combat damage split in [`AnswerSpec::CombatDamage`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceDamageSplit {
    /// Matching creature handle.
    pub source: ObjHandle,
    /// Per-receiver damage amounts.
    pub assignments: Vec<(TargetRef, u32)>,
}

/// Domain of [`PromptSpec::ChooseValue`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValueDomain {
    /// Color (`W`/`U`/`B`/`R`/`G`).
    Color,
    /// Mana color/type.
    ManaColor,
    /// Basic land type.
    BasicLandType,
    /// Creature subtype.
    CreatureType,
    /// Card type.
    CardType,
    /// Legal Magic card name (*Pithing Needle*, *Meddling Mage*).
    CardName,
    /// Counter type.
    CounterType,
    /// Dungeon or dungeon room.
    DungeonRoom,
    /// Pile index (*Fact or Fiction*).
    PileIndex,
    /// Odd or even.
    OddOrEven,
    /// Coin flip call (heads/tails).
    CoinCall,
}

/// Pre-populated value option in [`PromptSpec::ChooseValue`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValueOption {
    /// Opaque choice ID.
    pub choice_id: ChoiceId,
    /// Canonical domain value string.
    pub value: String,
    /// Optional structured card reference when `domain == CardName`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card: Option<CardRef>,
}

/// Chosen value in [`AnswerSpec::Value`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "pick_kind", rename_all = "snake_case")]
pub enum ValuePick {
    /// Selected one of `ValueOption::choice_id`.
    ChoiceId {
        /// Choice ID.
        choice_id: ChoiceId,
    },
    /// Arbitrary valid domain string (allowed iff `allow_arbitrary_in_domain == true`).
    Text {
        /// Chosen domain value.
        value: String,
    },
}

/// Closed 14-variant typed prompt payload (`design/protocol.md` §3.3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "prompt_kind", content = "data", rename_all = "snake_case")]
pub enum PromptSpec {
    /// 1. Pick 1 discrete option (`Priority`, `Mulligan`, `PlayOrDraw`, `OptionalMay`, `Replacement`).
    SelectAction {
        /// Legal discrete options.
        options: Vec<ActionOption>,
    },
    /// 2. Choose modal spell/ability modes.
    SelectModes {
        /// Available modes.
        modes: Vec<ModeOption>,
        /// Minimum total mode picks.
        min_total: u32,
        /// Maximum total mode picks.
        max_total: u32,
        /// Optional CR 700.2i total weight budget (pawprints).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        budget: Option<u32>,
    },
    /// 3. Choose one or more integers (`X`, life payment, number effect).
    ChooseNumber {
        /// Variables to choose.
        variables: Vec<NumberVarSpec>,
    },
    /// 4. Choose targets for one or more slots (CR 601.2c).
    SelectTargets {
        /// Target slots.
        slots: Vec<TargetSlotSpec>,
        /// Additional cross-slot/within-slot constraints.
        #[serde(default)]
        relations: Vec<TargetRelationRule>,
    },
    /// 5. Assign numeric amounts across receivers (CR 601.2d).
    AssignAmounts {
        /// Purpose of amount assignment.
        purpose: AmountPurpose,
        /// Receivers.
        receivers: Vec<AmountReceiverSpec>,
        /// Inclusive minimum sum.
        min_total: u32,
        /// Inclusive maximum sum.
        max_total: u32,
    },
    /// 6. Interactive mana payment or hybrid/Phyrexian pip choice.
    PayMana {
        /// Remaining mana cost string.
        cost_remaining: String,
        /// Optional engine-suggested auto-tap plan.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        suggested_plan: Option<Vec<ManaTapStep>>,
        /// Available mana sources to activate.
        #[serde(default)]
        sources: Vec<ManaSourceOption>,
        /// Restricted pool units available.
        #[serde(default)]
        pool_units: Vec<RestrictedManaUnit>,
        /// Hybrid/Phyrexian pip options if applicable.
        #[serde(default)]
        pip_options: Vec<ActionOption>,
        /// Whether `ManaAnswer::ConfirmAuto` is currently legal.
        #[serde(default)]
        can_confirm_auto: bool,
    },
    /// 7. Select a subset of objects (discard, sacrifice, search, delve, convoke, mulligan bottom).
    SelectObjects {
        /// Legal candidate objects.
        candidates: Vec<ObjectOption>,
        /// Count / aggregate / engine-validated constraint.
        constraint: SelectionConstraint,
        /// Whether fail-to-find (empty subset) is allowed.
        #[serde(default)]
        fail_to_find_allowed: bool,
    },
    /// 8. Atomic multi-bucket card arrangement (Scry, Surveil, Ponder, Impulse, piles).
    ArrangeCards {
        /// Cards being looked at and arranged.
        cards: Vec<LookedCard>,
        /// Destination buckets.
        buckets: Vec<ArrangeBucketSpec>,
        /// True if every card in `cards` must appear in exactly one bucket.
        partition_all: bool,
    },
    /// 9. Order items (triggers, replacements, cost reductions, legacy blocker order).
    OrderObjects {
        /// Items to permute.
        items: Vec<OrderItem>,
        /// Ordering convention (`FirstResolvesFirst`).
        convention: OrderConvention,
    },
    /// 10. Atomic batch attacker declaration (CR 508.1).
    DeclareAttackers {
        /// Eligible attackers and their legal targets.
        attackers: Vec<AttackerSpec>,
        /// Whether banding groups may be submitted.
        #[serde(default)]
        allow_bands: bool,
    },
    /// 11. Atomic batch blocker declaration (CR 509.1).
    DeclareBlockers {
        /// Eligible blockers.
        blockers: Vec<BlockerSpec>,
        /// Per-attacker Menace / max-blocker constraints.
        #[serde(default)]
        attacker_constraints: Vec<AttackerConstraint>,
    },
    /// 12. Post-Foundations direct combat damage division (CR 510.1c).
    AssignCombatDamage {
        /// Combat damage sources needing an assignment decision.
        sources: Vec<CombatDamageSourceSpec>,
    },
    /// 13. Choose a typed scalar value (color, creature type, card name, dungeon room).
    ChooseValue {
        /// Value domain.
        domain: ValueDomain,
        /// Pre-populated common/relevant choices.
        options: Vec<ValueOption>,
        /// Whether arbitrary valid strings in `domain` are accepted.
        #[serde(default)]
        allow_arbitrary_in_domain: bool,
    },
    /// 14. Between-games Bo3 sideboarding or CR 733.2 loop shortcut proposal/reply.
    MatchControl {
        /// Control sub-kind (`"deck_partition"`, `"propose_loop_shortcut"`, `"reply_loop_shortcut"`).
        control_kind: String,
        /// Structured payload for the control sub-kind.
        details: serde_json::Value,
    },
}

/// Closed 14-variant typed answer payload matching [`PromptSpec`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "payload_kind", content = "data", rename_all = "snake_case")]
pub enum AnswerSpec {
    /// 1. Answer to [`PromptSpec::SelectAction`].
    Choose {
        /// Selected `ActionOption::choice_id`.
        choice_id: ChoiceId,
    },
    /// 2. Answer to [`PromptSpec::SelectModes`].
    Modes {
        /// Ordered chosen `ModeOption::choice_id`s.
        picks: Vec<ChoiceId>,
    },
    /// 3. Answer to [`PromptSpec::ChooseNumber`].
    Numbers {
        /// Values corresponding to `variables` order.
        values: Vec<i32>,
    },
    /// 4. Answer to [`PromptSpec::SelectTargets`].
    Targets {
        /// Chosen targets per slot.
        slots: Vec<TargetSlotPick>,
    },
    /// 5. Answer to [`PromptSpec::AssignAmounts`].
    Amounts {
        /// Assigned amounts per receiver.
        assignments: Vec<AmountAssignment>,
    },
    /// 6. Answer to [`PromptSpec::PayMana`].
    Mana(ManaAnswer),
    /// 7. Answer to [`PromptSpec::SelectObjects`].
    Objects {
        /// Selected `ObjectOption::choice_id`s.
        choice_ids: Vec<ChoiceId>,
    },
    /// 8. Answer to [`PromptSpec::ArrangeCards`].
    Arrange {
        /// Ordered card handles per bucket.
        buckets: Vec<ArrangeBucketPick>,
    },
    /// 9. Answer to [`PromptSpec::OrderObjects`].
    Order {
        /// Full permutation of `OrderItem::choice_id`s (`index 0` resolves first).
        choice_ids: Vec<ChoiceId>,
    },
    /// 10. Answer to [`PromptSpec::DeclareAttackers`].
    Attackers {
        /// Declared attacks.
        attacks: Vec<AttackPick>,
        /// Optional banding groups.
        #[serde(default)]
        bands: Vec<Vec<ObjHandle>>,
    },
    /// 11. Answer to [`PromptSpec::DeclareBlockers`].
    Blockers {
        /// Declared blocks.
        blocks: Vec<BlockPick>,
    },
    /// 12. Answer to [`PromptSpec::AssignCombatDamage`].
    CombatDamage {
        /// Combat damage splits per source.
        sources: Vec<SourceDamageSplit>,
    },
    /// 13. Answer to [`PromptSpec::ChooseValue`].
    Value {
        /// Chosen value.
        choice: ValuePick,
    },
    /// 14. Answer to [`PromptSpec::MatchControl`].
    MatchControl {
        /// Structured response payload.
        details: serde_json::Value,
    },
}
