#![forbid(clippy::wildcard_enum_match_arm)]

//! Unified `BotHandler` trait, `FirstLegalBot` reference Tier-0 policy, and
//! `BotClient` dual-transport runner (`--stdio` local pipes & `--connect ws://...`
//! remote WebSocket with `StreamCursor` reconnect).

use std::collections::{BTreeMap, BTreeSet};

use magic_table_proto::decision::{AmountAssignment, ArrangeBucketPick, SourceDamageSplit};
use magic_table_proto::{
    ActionCode, AnswerSpec, BotCapabilities, BotTier, ChoiceId, ClientToServerMessage,
    ClockSnapshot, DecisionAnswer, DecisionPrompt, DeckDisclosure, DeckSpec, DisclosedDeck,
    HostCapabilities, ManaAnswer, ManaMode, ObservationMode, PROTOCOL_MINOR, PROTOCOL_VERSION,
    PromptSpec, RedactedEvent, RejectionReasonCode, SeatId, SeatObservation, SeatRole,
    ServerToClientMessage, StreamCursor, TargetSlotPick, TerminalClassification, TimeControl,
    ValuePick,
};
use magic_table_transport::{
    AsyncTransport, FrameLimits, StdioNdjsonTransport, SyncTransport, TransportError,
    WebSocketConfig, WebSocketTransport,
};

use crate::belief::BeliefTracker;
use crate::combat::SequentialCombatFactorizer;
use crate::error::BotkitError;

/// Match initialization details passed to [`BotHandler::on_game_start`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GameStartInfo {
    /// Game identifier.
    pub game_id: String,
    /// Format identifier.
    pub format: String,
    /// Assigned seat (`None` for spectator).
    pub seat: Option<SeatId>,
    /// Total seat count.
    pub num_seats: u8,
    /// Per-bot deterministic RNG seed.
    pub bot_seed: u64,
    /// Match time control.
    pub time_control: TimeControl,
    /// Deck disclosure policy.
    pub deck_disclosure: DeckDisclosure,
    /// Bot's own deck (`None` for spectator).
    pub own_deck: Option<DeckSpec>,
    /// Other seats' disclosed decks or counts.
    pub other_decks: BTreeMap<SeatId, DisclosedDeck>,
}

/// Decision context passed to [`BotHandler::choose`].
pub struct ChooseContext<'a> {
    /// Game identifier.
    pub game_id: &'a str,
    /// Remaining seat clock snapshot.
    pub clock: ClockSnapshot,
    /// Verified hash-chained cursor.
    pub cursor: &'a StreamCursor,
    /// Newly delivered incremental redacted events.
    pub events: &'a [RedactedEvent],
    /// Current redacted snapshot (always `Some` in `FullEveryDecision`).
    pub observation: Option<&'a SeatObservation>,
    /// Fenced prompt to answer.
    pub prompt: &'a DecisionPrompt,
    /// Up-to-date belief tracker.
    pub belief: &'a BeliefTracker,
}

/// Retry context passed to [`BotHandler::on_action_rejected`].
pub struct RejectedContext<'a> {
    /// Game identifier.
    pub game_id: &'a str,
    /// Decision sequence number.
    pub decision_seq: u64,
    /// Machine rejection reason code.
    pub reason_code: RejectionReasonCode,
    /// Human diagnostic text.
    pub detail: &'a str,
    /// Remaining retries before technical forfeit.
    pub retries_left: u8,
    /// Unchanged prompt to retry.
    pub prompt: &'a DecisionPrompt,
    /// Up-to-date belief tracker.
    pub belief: &'a BeliefTracker,
}

/// Final outcome information passed to [`BotHandler::on_game_over`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GameOverInfo {
    /// Game identifier.
    pub game_id: String,
    /// Final verified stream cursor.
    pub cursor: StreamCursor,
    /// Final trailing events.
    pub events: Vec<RedactedEvent>,
    /// Winning seats.
    pub winners: Vec<SeatId>,
    /// Gameplay vs technical forfeit classification.
    pub classification: TerminalClassification,
}

/// Parameters required to join a remote `table-server` table over WebSocket.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteJoinConfig {
    /// Target table identifier.
    pub table_id: String,
    /// Opaque per-seat or spectator auth token.
    pub seat_token: String,
    /// Requested connection role.
    pub role: SeatRole,
    /// Preferred observation delivery mode.
    pub preferred_observation_mode: ObservationMode,
}

/// Trait implemented by any guest bot wishing to run via [`BotClient`] over
/// either local stdio NDJSON or remote WebSocket.
pub trait BotHandler: Send {
    /// Declares this bot's protocol capabilities.
    fn capabilities(&self) -> BotCapabilities;

    /// Invoked once when `game_start` is received.
    fn on_game_start(&mut self, _start: &GameStartInfo) {}

    /// Produces a fenced [`DecisionAnswer`] for `ctx.prompt`.
    fn choose(&mut self, ctx: &ChooseContext<'_>) -> DecisionAnswer;

    /// Produces a fallback [`DecisionAnswer`] after a non-mutating
    /// `action_rejected`. By default picks a deterministic legal fallback via
    /// [`first_legal_answer`].
    fn on_action_rejected(&mut self, ctx: &RejectedContext<'_>) -> DecisionAnswer {
        first_legal_answer(ctx.prompt, &BTreeSet::new())
    }

    /// Invoked when a spectator or non-acting seat receives `observe_update`.
    fn on_observe_update(
        &mut self,
        _cursor: &StreamCursor,
        _events: &[RedactedEvent],
        _observation: Option<&SeatObservation>,
    ) {
    }

    /// Invoked once when `game_over` arrives.
    fn on_game_over(&mut self, _over: &GameOverInfo) {}
}

/// Deterministic Tier-0 reference bot implementing [`BotHandler`] across all
/// 14 `PromptSpec` shapes, prioritizing playable actions over passing and
/// masking out rejected choices during retries.
#[derive(Clone, Debug)]
pub struct FirstLegalBot {
    bot_name: String,
    engine_family: String,
    rejected_choices: BTreeMap<u64, BTreeSet<ChoiceId>>,
    last_submitted_choice: Option<(u64, ChoiceId)>,
}

impl Default for FirstLegalBot {
    fn default() -> Self {
        Self::new("first-legal-bot")
    }
}

impl FirstLegalBot {
    /// Creates a new deterministic reference bot with the given display name.
    #[must_use]
    pub fn new(bot_name: impl Into<String>) -> Self {
        Self {
            bot_name: bot_name.into(),
            engine_family: "magic-table-botkit".to_owned(),
            rejected_choices: BTreeMap::new(),
            last_submitted_choice: None,
        }
    }
}

impl BotHandler for FirstLegalBot {
    fn capabilities(&self) -> BotCapabilities {
        BotCapabilities {
            bot_name: self.bot_name.clone(),
            engine_family: self.engine_family.clone(),
            bot_tier: BotTier::Tier0RedactedPolicy,
            requires_open_decklist: false,
            max_seats: 8,
            preferred_mana_mode: ManaMode::EngineAutopay,
        }
    }

    fn choose(&mut self, ctx: &ChooseContext<'_>) -> DecisionAnswer {
        let skipped = self
            .rejected_choices
            .get(&ctx.prompt.decision_seq)
            .cloned()
            .unwrap_or_default();
        let answer = first_legal_answer(ctx.prompt, &skipped);
        if let DecisionAnswer::Submit {
            payload: AnswerSpec::Choose { choice_id },
            ..
        } = &answer
        {
            self.last_submitted_choice = Some((ctx.prompt.decision_seq, choice_id.clone()));
        } else {
            self.last_submitted_choice = None;
        }
        answer
    }

    fn on_action_rejected(&mut self, ctx: &RejectedContext<'_>) -> DecisionAnswer {
        if let Some((seq, choice_id)) = self.last_submitted_choice.take()
            && seq == ctx.decision_seq
        {
            self.rejected_choices
                .entry(seq)
                .or_default()
                .insert(choice_id);
        }
        let skipped = self
            .rejected_choices
            .get(&ctx.decision_seq)
            .cloned()
            .unwrap_or_default();
        first_legal_answer(ctx.prompt, &skipped)
    }
}

/// Computes a deterministic legal [`DecisionAnswer`] across all 14 closed
/// [`PromptSpec`] variants without reading `debug_label` prose.
#[must_use]
pub fn first_legal_answer(
    prompt: &DecisionPrompt,
    skipped_choices: &BTreeSet<ChoiceId>,
) -> DecisionAnswer {
    if prompt.cancel_only && prompt.can_cancel {
        return DecisionAnswer::Cancel {
            interaction_id: prompt.interaction_id.clone(),
        };
    }

    let payload = match &prompt.spec {
        PromptSpec::SelectAction { options } => {
            // Prefer non-pass, non-decline playable actions first (PlayLand, CastSpell, Accept, PlayFirst),
            // then fall back to any non-skipped option, then PassPriority/first option.
            let available: Vec<_> = options
                .iter()
                .filter(|opt| !skipped_choices.contains(&opt.choice_id))
                .collect();
            let chosen = available
                .iter()
                .copied()
                .find(|opt| {
                    matches!(
                        opt.semantic.action,
                        Some(
                            ActionCode::PlayLand
                                | ActionCode::CastSpell
                                | ActionCode::ActivateAbility
                                | ActionCode::KeywordBoardAction
                                | ActionCode::TakeSpecialAction
                                | ActionCode::Accept
                                | ActionCode::PlayFirst
                                | ActionCode::ApplyReplacement
                        )
                    )
                })
                .or_else(|| available.first().copied())
                .or_else(|| options.first());
            let choice_id =
                chosen.map_or_else(|| ChoiceId(String::new()), |opt| opt.choice_id.clone());
            AnswerSpec::Choose { choice_id }
        }
        PromptSpec::SelectModes {
            modes,
            min_total,
            max_total: _,
            budget,
        } => {
            let mut picks = Vec::new();
            let mut used_weight: u32 = 0;
            let need = usize::try_from(*min_total).unwrap_or(usize::MAX);
            for mode in modes {
                let weight = mode.weight.unwrap_or(0);
                for _ in 0..mode.max_picks {
                    if picks.len() >= need {
                        break;
                    }
                    if budget.is_some_and(|cap| used_weight.saturating_add(weight) > cap) {
                        break;
                    }
                    picks.push(mode.choice_id.clone());
                    used_weight = used_weight.saturating_add(weight);
                }
                if picks.len() >= need {
                    break;
                }
            }
            AnswerSpec::Modes { picks }
        }
        PromptSpec::ChooseNumber { variables } => {
            let values = variables
                .iter()
                .map(|var| var.suggested.unwrap_or(var.min).clamp(var.min, var.max))
                .collect();
            AnswerSpec::Numbers { values }
        }
        PromptSpec::SelectTargets {
            slots,
            relations: _,
        } => {
            let slots = slots
                .iter()
                .map(|slot| {
                    let count = usize::try_from(slot.min).unwrap_or(usize::MAX);
                    let mut chosen: Vec<ChoiceId> = slot
                        .candidates
                        .iter()
                        .filter(|cand| match cand.target {
                            magic_table_proto::TargetRef::Player { seat } => {
                                seat != prompt.affected_seat
                            }
                            magic_table_proto::TargetRef::Object { .. } => true,
                        })
                        .take(count)
                        .map(|cand| cand.choice_id.clone())
                        .collect();
                    if chosen.len() < count {
                        for cand in &slot.candidates {
                            if chosen.len() >= count {
                                break;
                            }
                            if !chosen.contains(&cand.choice_id) {
                                chosen.push(cand.choice_id.clone());
                            }
                        }
                    }
                    TargetSlotPick {
                        slot_id: slot.slot_id,
                        picks: chosen,
                    }
                })
                .collect();
            AnswerSpec::Targets { slots }
        }
        PromptSpec::AssignAmounts {
            purpose: _,
            receivers,
            min_total,
            max_total: _,
        } => {
            let mut amounts: Vec<u32> = receivers.iter().map(|r| r.min).collect();
            let mut current: u32 = amounts.iter().copied().sum();
            for (idx, receiver) in receivers.iter().enumerate() {
                if current >= *min_total {
                    break;
                }
                let room = receiver.max.saturating_sub(amounts[idx]);
                let add = room.min(min_total.saturating_sub(current));
                amounts[idx] = amounts[idx].saturating_add(add);
                current = current.saturating_add(add);
            }
            let assignments = receivers
                .iter()
                .zip(amounts)
                .map(|(r, amount)| AmountAssignment {
                    choice_id: r.choice_id.clone(),
                    amount,
                })
                .collect();
            AnswerSpec::Amounts { assignments }
        }
        PromptSpec::PayMana {
            can_confirm_auto,
            pip_options,
            sources,
            cost_remaining: _,
            suggested_plan: _,
            pool_units: _,
        } => {
            if *can_confirm_auto {
                AnswerSpec::Mana(ManaAnswer::ConfirmAuto)
            } else if let Some(pip) = pip_options.first() {
                AnswerSpec::Mana(ManaAnswer::ChoosePip {
                    choice_id: pip.choice_id.clone(),
                })
            } else if let Some(src) = sources.first() {
                AnswerSpec::Mana(ManaAnswer::ActivateSources {
                    steps: vec![magic_table_proto::ManaTapStep {
                        source_handle: src.source_handle,
                        ability_ordinal: src.ability_ordinal,
                        chosen_color: src.produces.first().cloned(),
                    }],
                })
            } else {
                AnswerSpec::Mana(ManaAnswer::ConfirmAuto)
            }
        }
        PromptSpec::SelectObjects {
            candidates,
            constraint,
            fail_to_find_allowed,
        } => {
            let need = match constraint {
                magic_table_proto::SelectionConstraint::Count { min, .. } => {
                    usize::try_from(*min).unwrap_or(usize::MAX)
                }
                magic_table_proto::SelectionConstraint::Aggregate { .. }
                | magic_table_proto::SelectionConstraint::EngineValidated { .. } => {
                    usize::from(!*fail_to_find_allowed)
                }
            };
            let choice_ids = candidates
                .iter()
                .take(need)
                .map(|cand| cand.choice_id.clone())
                .collect();
            AnswerSpec::Objects { choice_ids }
        }
        PromptSpec::ArrangeCards {
            cards,
            buckets,
            partition_all,
        } => {
            let mut picks: Vec<ArrangeBucketPick> = buckets
                .iter()
                .map(|bucket| ArrangeBucketPick {
                    bucket_id: bucket.bucket_id.clone(),
                    cards: Vec::new(),
                })
                .collect();
            let mut remaining: Vec<_> = cards.iter().map(|c| c.handle).collect();

            // First satisfy each bucket's `min`.
            for (idx, bucket) in buckets.iter().enumerate() {
                let need = usize::try_from(bucket.min).unwrap_or(usize::MAX);
                while picks[idx].cards.len() < need && !remaining.is_empty() {
                    picks[idx].cards.push(remaining.remove(0));
                }
            }
            // If partition_all, place remaining cards into buckets with spare capacity.
            if *partition_all {
                for handle in remaining {
                    for (idx, bucket) in buckets.iter().enumerate() {
                        let cap = usize::try_from(bucket.max).unwrap_or(usize::MAX);
                        if picks[idx].cards.len() < cap {
                            picks[idx].cards.push(handle);
                            break;
                        }
                    }
                }
            }
            AnswerSpec::Arrange { buckets: picks }
        }
        PromptSpec::OrderObjects {
            items,
            convention: _,
        } => AnswerSpec::Order {
            choice_ids: items.iter().map(|item| item.choice_id.clone()).collect(),
        },
        PromptSpec::DeclareAttackers {
            attackers,
            allow_bands: _,
        } => SequentialCombatFactorizer::factor_attackers(attackers, |step| {
            step.targets
                .iter()
                .find(|t| t.must_attack_target)
                .or_else(|| step.targets.first())
                .map(|t| t.target)
        })
        .unwrap_or_else(|_| AnswerSpec::Attackers {
            attacks: Vec::new(),
            bands: Vec::new(),
        }),
        PromptSpec::DeclareBlockers {
            blockers,
            attacker_constraints,
        } => SequentialCombatFactorizer::factor_blockers(
            blockers,
            attacker_constraints,
            true,
            |step, _| {
                if step.valid_attackers.is_empty() {
                    Vec::new()
                } else {
                    vec![step.valid_attackers[0]]
                }
            },
        )
        .unwrap_or_else(|_| AnswerSpec::Blockers { blocks: Vec::new() }),
        PromptSpec::AssignCombatDamage { sources } => {
            let splits = sources
                .iter()
                .map(|src| {
                    if let Some(split) = src.suggested_split() {
                        return split;
                    }
                    let mut left = src.total_damage;
                    let mut assignments = Vec::with_capacity(src.receivers.len());
                    for (idx, recv) in src.receivers.iter().enumerate() {
                        let is_last = idx + 1 == src.receivers.len();
                        let desired = if is_last {
                            left.clamp(recv.min, recv.max)
                        } else {
                            let target_amt = recv.lethal_hint.unwrap_or(recv.min).max(recv.min);
                            target_amt.min(recv.max).min(left)
                        };
                        assignments.push((recv.target, desired));
                        left = left.saturating_sub(desired);
                    }
                    SourceDamageSplit {
                        source: src.source,
                        assignments,
                    }
                })
                .collect();
            AnswerSpec::CombatDamage { sources: splits }
        }
        PromptSpec::ChooseValue {
            domain: _,
            options,
            allow_arbitrary_in_domain: _,
        } => {
            let choice = if let Some(first) = options.first() {
                ValuePick::ChoiceId {
                    choice_id: first.choice_id.clone(),
                }
            } else {
                ValuePick::Text {
                    value: "W".to_owned(),
                }
            };
            AnswerSpec::Value { choice }
        }
        PromptSpec::MatchControl {
            control_kind,
            details,
        } => {
            let reply_details = match control_kind.as_str() {
                "deck_partition" => {
                    // Keep the proposed current main deck unchanged (valid Bo3 sideboard no-op).
                    details.get("current_main").cloned().map_or_else(
                        || details.clone(),
                        |current_main| serde_json::json!({ "main": current_main }),
                    )
                }
                "reply_loop_shortcut" => serde_json::json!({ "accepted": true }),
                _ => details.clone(),
            };
            AnswerSpec::MatchControl {
                details: reply_details,
            }
        }
    };

    DecisionAnswer::Submit {
        interaction_id: prompt.interaction_id.clone(),
        payload,
    }
}

/// Unified client driving a [`BotHandler`] identically over local stdio NDJSON
/// pipes or remote `table-server` WebSocket connections, with built-in
/// [`BeliefTracker`] verification and reconnect state tracking.
pub struct BotClient<H: BotHandler> {
    handler: H,
    host_capabilities: Option<HostCapabilities>,
    belief: Option<BeliefTracker>,
    seat: Option<SeatId>,
    game_id: Option<String>,
    decisions_handled: usize,
    stop_after_decisions: Option<usize>,
    observe_updates_received: usize,
    last_game_over: Option<GameOverInfo>,
}

impl<H: BotHandler> BotClient<H> {
    /// Creates a new [`BotClient`] wrapping `handler`.
    #[must_use]
    pub const fn new(handler: H) -> Self {
        Self {
            handler,
            host_capabilities: None,
            belief: None,
            seat: None,
            game_id: None,
            decisions_handled: 0,
            stop_after_decisions: None,
            observe_updates_received: 0,
            last_game_over: None,
        }
    }

    /// Configures the client to return cleanly after handling `limit` `Choose`
    /// prompts (primarily for deterministic disconnect-and-resume testing).
    pub fn set_stop_after_decisions(&mut self, limit: Option<usize>) {
        self.stop_after_decisions = limit;
    }

    /// Accesses the inner [`BotHandler`].
    #[must_use]
    pub const fn handler(&self) -> &H {
        &self.handler
    }

    /// Mutably accesses the inner [`BotHandler`].
    pub fn handler_mut(&mut self) -> &mut H {
        &mut self.handler
    }

    /// Negotiated host capabilities after `hello_ack`.
    #[must_use]
    pub const fn host_capabilities(&self) -> Option<&HostCapabilities> {
        self.host_capabilities.as_ref()
    }

    /// Current verified [`BeliefTracker`], initialized on `game_start` or `table_joined`.
    #[must_use]
    pub const fn belief(&self) -> Option<&BeliefTracker> {
        self.belief.as_ref()
    }

    /// Most recently verified [`StreamCursor`] (used by `resume_and_run`).
    #[must_use]
    pub fn last_cursor(&self) -> Option<&StreamCursor> {
        self.belief.as_ref().and_then(BeliefTracker::last_cursor)
    }

    /// Total `Choose` decisions answered by this client across connections.
    #[must_use]
    pub const fn decisions_handled(&self) -> usize {
        self.decisions_handled
    }

    /// Total `ObserveUpdate` frames received (useful for spectator tests).
    #[must_use]
    pub const fn observe_updates_received(&self) -> usize {
        self.observe_updates_received
    }

    /// Last received [`GameOverInfo`], if the match has concluded.
    #[must_use]
    pub const fn last_game_over(&self) -> Option<&GameOverInfo> {
        self.last_game_over.as_ref()
    }

    /// Runs the bot over the current process's stdin/stdout NDJSON pipes.
    ///
    /// # Errors
    /// Returns [`BotkitError`] on transport, cursor, or protocol errors.
    pub fn run_stdio(&mut self) -> Result<Option<GameOverInfo>, BotkitError> {
        let mut transport = StdioNdjsonTransport::from_process_stdio(FrameLimits::bot_to_server());
        self.run_sync(&mut transport)
    }

    /// Runs the complete `hello` handshake and match loop over any synchronous
    /// [`SyncTransport`].
    ///
    /// # Errors
    /// Returns [`BotkitError`] on transport, cursor, or protocol errors.
    pub fn run_sync<T: SyncTransport>(
        &mut self,
        transport: &mut T,
    ) -> Result<Option<GameOverInfo>, BotkitError> {
        self.send_hello_sync(transport)?;
        loop {
            let msg: ServerToClientMessage = match transport.recv_json() {
                Ok(msg) => msg,
                Err(TransportError::Eof) => return Ok(self.last_game_over.clone()),
                Err(err) => return Err(BotkitError::Transport(err)),
            };
            let action = self.handle_server_message(msg)?;
            if let Some(reply) = action.reply {
                transport.send_json(&reply)?;
            }
            if action.stop {
                return Ok(self.last_game_over.clone());
            }
        }
    }

    /// Connects to a remote `table-server` WebSocket endpoint, performs
    /// `Hello` + `JoinTable`, and runs until `GameOver`, `stop_after_decisions`,
    /// or clean EOF.
    ///
    /// # Errors
    /// Returns [`BotkitError`] on connection, authentication, cursor, or
    /// protocol errors.
    pub async fn connect_and_run(
        &mut self,
        ws_url: &str,
        join: RemoteJoinConfig,
    ) -> Result<Option<GameOverInfo>, BotkitError> {
        let mut ws = WebSocketTransport::connect(ws_url, WebSocketConfig::bot_client()).await?;
        self.handshake_and_join_async(&mut ws, join).await?;
        self.run_async_loop(&mut ws).await
    }

    /// Reconnects to an in-progress remote `table-server` table using the last
    /// verified [`StreamCursor`] (`resume_table`), replays missed events
    /// seamlessly through [`BeliefTracker`], and runs to completion.
    ///
    /// # Errors
    /// Returns [`BotkitError::MissingResumeCursor`] if no prior cursor was
    /// recorded, or [`BotkitError`] on transport/cursor/protocol errors.
    pub async fn resume_and_run(
        &mut self,
        ws_url: &str,
        table_id: &str,
        seat_token: &str,
    ) -> Result<Option<GameOverInfo>, BotkitError> {
        let (last_seq, last_digest) = match self.last_cursor() {
            Some(cursor) => (cursor.seq, cursor.digest.clone()),
            None => return Err(BotkitError::MissingResumeCursor),
        };
        let mut ws = WebSocketTransport::connect(ws_url, WebSocketConfig::bot_client()).await?;
        self.send_hello_async(&mut ws).await?;
        ws.send_json(&ClientToServerMessage::ResumeTable {
            table_id: table_id.to_owned(),
            seat_token: seat_token.to_owned(),
            last_seq,
            last_digest,
        })
        .await?;
        self.expect_table_joined_async(&mut ws).await?;
        self.run_async_loop(&mut ws).await
    }

    /// Runs the match loop on an already-connected [`AsyncTransport`] (after
    /// `hello`/`join_table`).
    ///
    /// # Errors
    /// Returns [`BotkitError`] on transport, cursor, or protocol errors.
    pub async fn run_async_loop<T: AsyncTransport>(
        &mut self,
        transport: &mut T,
    ) -> Result<Option<GameOverInfo>, BotkitError> {
        loop {
            let msg: ServerToClientMessage = match transport.recv_json().await {
                Ok(msg) => msg,
                Err(TransportError::Eof) => return Ok(self.last_game_over.clone()),
                Err(err) => return Err(BotkitError::Transport(err)),
            };
            let action = self.handle_server_message(msg)?;
            if let Some(reply) = action.reply {
                transport.send_json(&reply).await?;
            }
            if action.stop {
                return Ok(self.last_game_over.clone());
            }
        }
    }

    fn send_hello_sync<T: SyncTransport>(&mut self, transport: &mut T) -> Result<(), BotkitError> {
        transport.send_json(&ClientToServerMessage::Hello {
            protocol: PROTOCOL_VERSION.to_owned(),
            minor: PROTOCOL_MINOR,
            capabilities: self.handler.capabilities(),
        })?;
        let ack: ServerToClientMessage = transport.recv_json()?;
        self.accept_hello_ack(ack)
    }

    async fn send_hello_async<T: AsyncTransport>(
        &mut self,
        transport: &mut T,
    ) -> Result<(), BotkitError> {
        transport
            .send_json(&ClientToServerMessage::Hello {
                protocol: PROTOCOL_VERSION.to_owned(),
                minor: PROTOCOL_MINOR,
                capabilities: self.handler.capabilities(),
            })
            .await?;
        let ack: ServerToClientMessage = transport.recv_json().await?;
        self.accept_hello_ack(ack)
    }

    async fn handshake_and_join_async<T: AsyncTransport>(
        &mut self,
        transport: &mut T,
        join: RemoteJoinConfig,
    ) -> Result<(), BotkitError> {
        self.send_hello_async(transport).await?;
        transport
            .send_json(&ClientToServerMessage::JoinTable {
                table_id: join.table_id,
                seat_token: join.seat_token,
                role: join.role,
                preferred_observation_mode: join.preferred_observation_mode,
            })
            .await?;
        self.expect_table_joined_async(transport).await
    }

    async fn expect_table_joined_async<T: AsyncTransport>(
        &mut self,
        transport: &mut T,
    ) -> Result<(), BotkitError> {
        let msg: ServerToClientMessage = transport.recv_json().await?;
        match msg {
            ServerToClientMessage::TableJoined { seat, .. } => {
                self.seat = seat;
                if self.belief.is_none() {
                    self.belief = Some(BeliefTracker::new(seat, 2));
                }
                Ok(())
            }
            ServerToClientMessage::ProtocolError {
                reason_code,
                detail,
            } => Err(BotkitError::ProtocolError {
                reason_code,
                detail,
            }),
            other @ (ServerToClientMessage::HelloAck { .. }
            | ServerToClientMessage::GameStart { .. }
            | ServerToClientMessage::Choose { .. }
            | ServerToClientMessage::ObserveUpdate { .. }
            | ServerToClientMessage::ActionRejected { .. }
            | ServerToClientMessage::GameOver { .. }
            | ServerToClientMessage::Pong { .. }) => Err(BotkitError::UnexpectedMessage(format!(
                "expected table_joined, got {other:?}"
            ))),
        }
    }

    fn accept_hello_ack(&mut self, msg: ServerToClientMessage) -> Result<(), BotkitError> {
        match msg {
            ServerToClientMessage::HelloAck {
                protocol,
                minor: _,
                host_capabilities,
            } => {
                if protocol != PROTOCOL_VERSION {
                    return Err(BotkitError::UnexpectedMessage(format!(
                        "protocol version mismatch: expected {PROTOCOL_VERSION}, got {protocol}"
                    )));
                }
                self.host_capabilities = Some(host_capabilities);
                Ok(())
            }
            ServerToClientMessage::ProtocolError {
                reason_code,
                detail,
            } => Err(BotkitError::ProtocolError {
                reason_code,
                detail,
            }),
            other @ (ServerToClientMessage::TableJoined { .. }
            | ServerToClientMessage::GameStart { .. }
            | ServerToClientMessage::Choose { .. }
            | ServerToClientMessage::ObserveUpdate { .. }
            | ServerToClientMessage::ActionRejected { .. }
            | ServerToClientMessage::GameOver { .. }
            | ServerToClientMessage::Pong { .. }) => Err(BotkitError::UnexpectedMessage(format!(
                "expected hello_ack, got {other:?}"
            ))),
        }
    }

    fn handle_server_message(
        &mut self,
        msg: ServerToClientMessage,
    ) -> Result<LoopAction, BotkitError> {
        match msg {
            ServerToClientMessage::HelloAck {
                host_capabilities, ..
            } => {
                self.host_capabilities = Some(host_capabilities);
                Ok(LoopAction::continue_silent())
            }
            ServerToClientMessage::TableJoined { seat, .. } => {
                self.seat = seat;
                if self.belief.is_none() {
                    self.belief = Some(BeliefTracker::new(seat, 2));
                }
                Ok(LoopAction::continue_silent())
            }
            ServerToClientMessage::GameStart {
                game_id,
                format,
                seat,
                num_seats,
                bot_seed,
                time_control,
                deck_disclosure,
                own_deck,
                other_decks,
            } => {
                self.seat = seat;
                self.game_id = Some(game_id.clone());
                self.belief = Some(BeliefTracker::new(seat, num_seats));
                let info = GameStartInfo {
                    game_id,
                    format,
                    seat,
                    num_seats,
                    bot_seed,
                    time_control,
                    deck_disclosure,
                    own_deck,
                    other_decks,
                };
                self.handler.on_game_start(&info);
                Ok(LoopAction::continue_silent())
            }
            ServerToClientMessage::Choose {
                game_id,
                clock,
                cursor,
                events,
                observation,
                prompt,
            } => {
                let belief = self
                    .belief
                    .get_or_insert_with(|| BeliefTracker::new(cursor.viewer, 2));
                belief.verify_and_apply_batch(&cursor, &events, observation.as_deref())?;
                let ctx = ChooseContext {
                    game_id: &game_id,
                    clock,
                    cursor: &cursor,
                    events: &events,
                    observation: observation.as_deref(),
                    prompt: &prompt,
                    belief,
                };
                let answer = self.handler.choose(&ctx);
                self.decisions_handled += 1;
                let stop = self
                    .stop_after_decisions
                    .is_some_and(|limit| self.decisions_handled >= limit);
                Ok(LoopAction {
                    reply: Some(ClientToServerMessage::Answer { game_id, answer }),
                    stop,
                })
            }
            ServerToClientMessage::ObserveUpdate {
                game_id: _,
                cursor,
                events,
                observation,
            } => {
                let belief = self
                    .belief
                    .get_or_insert_with(|| BeliefTracker::new(cursor.viewer, 2));
                let is_resync_snapshot = events.is_empty()
                    && observation.is_some()
                    && belief
                        .last_cursor()
                        .is_none_or(|prev| prev.seq != cursor.prev_seq);
                if is_resync_snapshot && let Some(obs) = observation.as_deref() {
                    belief.resync_from_observation(&cursor, obs)?;
                } else {
                    belief.verify_and_apply_batch(&cursor, &events, observation.as_deref())?;
                }
                self.observe_updates_received += 1;
                self.handler
                    .on_observe_update(&cursor, &events, observation.as_deref());
                Ok(LoopAction::continue_silent())
            }
            ServerToClientMessage::ActionRejected {
                game_id,
                decision_seq,
                reason_code,
                detail,
                retries_left,
                prompt,
            } => {
                let belief = self
                    .belief
                    .get_or_insert_with(|| BeliefTracker::new(self.seat, 2));
                let ctx = RejectedContext {
                    game_id: &game_id,
                    decision_seq,
                    reason_code,
                    detail: &detail,
                    retries_left,
                    prompt: &prompt,
                    belief,
                };
                let answer = self.handler.on_action_rejected(&ctx);
                Ok(LoopAction {
                    reply: Some(ClientToServerMessage::Answer { game_id, answer }),
                    stop: false,
                })
            }
            ServerToClientMessage::GameOver {
                game_id,
                cursor,
                events,
                winners,
                classification,
            } => {
                let belief = self
                    .belief
                    .get_or_insert_with(|| BeliefTracker::new(cursor.viewer, 2));
                belief.verify_and_apply_batch(&cursor, &events, None)?;
                let info = GameOverInfo {
                    game_id,
                    cursor,
                    events,
                    winners,
                    classification,
                };
                self.handler.on_game_over(&info);
                self.last_game_over = Some(info);
                Ok(LoopAction {
                    reply: None,
                    stop: true,
                })
            }
            ServerToClientMessage::ProtocolError {
                reason_code,
                detail,
            } => Err(BotkitError::ProtocolError {
                reason_code,
                detail,
            }),
            ServerToClientMessage::Pong { nonce: _ } => Ok(LoopAction::continue_silent()),
        }
    }
}

struct LoopAction {
    reply: Option<ClientToServerMessage>,
    stop: bool,
}

impl LoopAction {
    const fn continue_silent() -> Self {
        Self {
            reply: None,
            stop: false,
        }
    }
}
