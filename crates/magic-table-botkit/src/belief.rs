#![forbid(clippy::wildcard_enum_match_arm)]

//! Reference `RedactedEvent` and `SeatObservation` consumer (`BeliefTracker`)
//! with cryptographic `StreamCursor` continuity verification.

use std::collections::{BTreeMap, VecDeque};

use magic_table_proto::{
    CardRef, KnownLibraryEntry, KnownLibraryPlacement, MoveReasonTag, PhaseKind, PlayerView,
    RedactedEvent, SeatId, SeatObservation, StepKind, StreamCursor, TurnHistoryFacts, ZoneKind,
    compute_cursor_digest,
};
use thiserror::Error;

/// Genesis digest seed used before the first event batch of any stream.
pub const GENESIS_CURSOR_DIGEST: &str = "genesis";

/// Errors returned when validating `StreamCursor` continuity or digest chains.
#[derive(Debug, Error)]
pub enum BeliefError {
    /// Stream cursor belonged to a different viewer than this tracker.
    #[error("cursor viewer mismatch: expected {expected:?}, got {actual:?}")]
    CursorViewerMismatch {
        /// Expected viewer seat.
        expected: Option<SeatId>,
        /// Viewer carried on incoming cursor.
        actual: Option<SeatId>,
    },

    /// Stream cursor `prev_seq` did not match the previous delivered `seq`.
    #[error("cursor sequence gap: expected prev_seq={expected_prev}, got prev_seq={actual_prev}")]
    CursorSequenceGap {
        /// Expected previous sequence number.
        expected_prev: u64,
        /// Incoming `prev_seq`.
        actual_prev: u64,
    },

    /// Stream cursor `seq - prev_seq` did not match `events.len()`.
    #[error(
        "cursor length mismatch: prev_seq={prev_seq}, seq={seq}, but received {event_count} events"
    )]
    CursorLengthMismatch {
        /// Incoming `prev_seq`.
        prev_seq: u64,
        /// Incoming `seq`.
        seq: u64,
        /// Number of events in batch.
        event_count: usize,
    },

    /// Cryptographic SHA-256 chain digest did not match the computed value.
    #[error("cursor digest mismatch at seq={seq}: expected {expected}, got {actual}")]
    CursorDigestMismatch {
        /// Sequence number where mismatch occurred.
        seq: u64,
        /// Recomputed expected digest.
        expected: String,
        /// Incoming tampered/corrupted digest.
        actual: String,
    },

    /// Failed to serialize events for digest verification.
    #[error("cursor digest serialization error: {0}")]
    DigestSerialization(#[from] serde_json::Error),
}

/// Lineage record for an undisclosed opponent draw from library to hand.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HiddenDrawRecord {
    /// Stream sequence number of the draw event.
    pub draw_seq: u64,
    /// Library offset from top if known (`Some(0)` for standard top draws).
    pub from_top_index: Option<u32>,
    /// Card identity attributed later when an unknown hand card is revealed or played.
    pub attributed_card: Option<CardRef>,
}

/// Per-seat belief state tracked from redacted events and snapshots.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeatBelief {
    /// Target seat.
    pub seat: SeatId,
    /// Observed hand size.
    pub hand_count: u32,
    /// Observed library size.
    pub library_count: u32,
    /// Canonically sorted cards known to be in this seat's hand.
    pub known_hand_cards: Vec<CardRef>,
    /// Known exact top/bottom pins and `[start, end)` library intervals.
    pub known_library: Vec<KnownLibraryEntry>,
    /// Undisclosed draws into hand not yet attributed to a concrete card.
    pub pending_hidden_draws: VecDeque<HiddenDrawRecord>,
    /// Previously undisclosed draws that have been attributed when a card surfaced.
    pub attributed_draws: Vec<HiddenDrawRecord>,
    /// Per-turn event tallies.
    pub turn_history: TurnHistoryFacts,
}

impl SeatBelief {
    fn new(seat: SeatId) -> Self {
        Self {
            seat,
            hand_count: 0,
            library_count: 0,
            known_hand_cards: Vec::new(),
            known_library: Vec::new(),
            pending_hidden_draws: VecDeque::new(),
            attributed_draws: Vec::new(),
            turn_history: TurnHistoryFacts {
                land_play_limit: 1,
                ..TurnHistoryFacts::default()
            },
        }
    }

    fn insert_known_hand_card(&mut self, card: CardRef) {
        self.known_hand_cards.push(card);
        self.known_hand_cards.sort();
    }

    fn remove_known_hand_card(&mut self, card: &CardRef) -> bool {
        if let Some(pos) = self
            .known_hand_cards
            .iter()
            .position(|known| cards_match(known, card))
        {
            self.known_hand_cards.remove(pos);
            true
        } else {
            false
        }
    }

    fn attribute_or_consume_hand_card(&mut self, card: &CardRef) {
        if !self.remove_known_hand_card(card)
            && let Some(mut hidden_draw) = self.pending_hidden_draws.pop_front()
        {
            hidden_draw.attributed_card = Some(card.clone());
            self.attributed_draws.push(hidden_draw);
        }
    }

    fn pop_exact_top_pin(&mut self) -> Option<CardRef> {
        let mut popped = None;
        let mut updated = Vec::with_capacity(self.known_library.len());
        for mut entry in self.known_library.drain(..) {
            match entry.placement {
                KnownLibraryPlacement::ExactFromTop { index: 0 } => {
                    if popped.is_none() {
                        popped = Some(entry.card);
                    }
                }
                KnownLibraryPlacement::ExactFromTop { index } => {
                    entry.placement = KnownLibraryPlacement::ExactFromTop { index: index - 1 };
                    updated.push(entry);
                }
                KnownLibraryPlacement::ExactFromBottom { index } => {
                    if index < self.library_count {
                        updated.push(entry);
                    }
                }
                KnownLibraryPlacement::InTopRange {
                    start_inclusive,
                    end_exclusive,
                } => {
                    let new_start = start_inclusive.saturating_sub(1);
                    let new_end = end_exclusive.saturating_sub(1).min(self.library_count);
                    if new_start < new_end {
                        entry.placement = KnownLibraryPlacement::InTopRange {
                            start_inclusive: new_start,
                            end_exclusive: new_end,
                        };
                        updated.push(entry);
                    }
                }
            }
        }
        self.known_library = updated;
        popped
    }

    fn shift_library_push_top(&mut self, card: Option<CardRef>) {
        for entry in &mut self.known_library {
            match entry.placement {
                KnownLibraryPlacement::ExactFromTop { index } => {
                    entry.placement = KnownLibraryPlacement::ExactFromTop {
                        index: index.saturating_add(1),
                    };
                }
                KnownLibraryPlacement::ExactFromBottom { .. } => {}
                KnownLibraryPlacement::InTopRange {
                    start_inclusive,
                    end_exclusive,
                } => {
                    entry.placement = KnownLibraryPlacement::InTopRange {
                        start_inclusive: start_inclusive.saturating_add(1),
                        end_exclusive: end_exclusive.saturating_add(1),
                    };
                }
            }
        }
        if let Some(card) = card {
            self.known_library.push(KnownLibraryEntry {
                card,
                placement: KnownLibraryPlacement::ExactFromTop { index: 0 },
                active_handle: None,
            });
        }
    }

    fn shift_library_push_bottom(&mut self, card: Option<CardRef>) {
        for entry in &mut self.known_library {
            match entry.placement {
                KnownLibraryPlacement::ExactFromTop { .. }
                | KnownLibraryPlacement::InTopRange { .. } => {}
                KnownLibraryPlacement::ExactFromBottom { index } => {
                    entry.placement = KnownLibraryPlacement::ExactFromBottom {
                        index: index.saturating_add(1),
                    };
                }
            }
        }
        if let Some(card) = card {
            self.known_library.push(KnownLibraryEntry {
                card,
                placement: KnownLibraryPlacement::ExactFromBottom { index: 0 },
                active_handle: None,
            });
        }
    }

    fn on_shuffle(&mut self) {
        let range_end = self.library_count;
        if range_end == 0 {
            self.known_library.clear();
            return;
        }
        for entry in &mut self.known_library {
            entry.active_handle = None;
            entry.placement = KnownLibraryPlacement::InTopRange {
                start_inclusive: 0,
                end_exclusive: range_end,
            };
        }
    }

    fn set_library_pin(&mut self, card: CardRef, placement: KnownLibraryPlacement) {
        self.known_library
            .retain(|entry| entry.placement != placement);
        self.known_library.push(KnownLibraryEntry {
            card,
            placement,
            active_handle: None,
        });
    }
}

/// Reference belief tracker verifying hash-chained `StreamCursor` continuity
/// and folding `RedactedEvent`s + `SeatObservation`s into per-seat beliefs.
#[derive(Clone, Debug)]
pub struct BeliefTracker {
    viewer: Option<SeatId>,
    last_cursor: Option<StreamCursor>,
    turn: u32,
    active_seat: Option<SeatId>,
    phase: PhaseKind,
    step: StepKind,
    seats: BTreeMap<SeatId, SeatBelief>,
}

impl BeliefTracker {
    /// Creates a new tracker scoped to `viewer` (`None` for public spectators).
    #[must_use]
    pub fn new(viewer: Option<SeatId>, num_seats: u8) -> Self {
        let mut seats = BTreeMap::new();
        for idx in 0..num_seats {
            seats.insert(SeatId(idx), SeatBelief::new(SeatId(idx)));
        }
        Self {
            viewer,
            last_cursor: None,
            turn: 0,
            active_seat: None,
            phase: PhaseKind::Pregame,
            step: StepKind::Pregame,
            seats,
        }
    }

    /// Viewing seat bound to this tracker (`None` for public spectators).
    #[must_use]
    pub const fn viewer(&self) -> Option<SeatId> {
        self.viewer
    }

    /// Most recently verified [`StreamCursor`], if any.
    #[must_use]
    pub const fn last_cursor(&self) -> Option<&StreamCursor> {
        self.last_cursor.as_ref()
    }

    /// Current turn number.
    #[must_use]
    pub const fn turn(&self) -> u32 {
        self.turn
    }

    /// Current active seat, if turn 1 has started.
    #[must_use]
    pub const fn active_seat(&self) -> Option<SeatId> {
        self.active_seat
    }

    /// Current phase.
    #[must_use]
    pub const fn phase(&self) -> PhaseKind {
        self.phase
    }

    /// Current step.
    #[must_use]
    pub const fn step(&self) -> StepKind {
        self.step
    }

    /// Returns the tracked belief state for `seat`.
    #[must_use]
    pub fn seat_belief(&self, seat: SeatId) -> Option<&SeatBelief> {
        self.seats.get(&seat)
    }

    /// Verifies `cursor` continuity and its domain-separated SHA-256 chain
    /// digest over `events`, then folds all events and optional `observation`
    /// into per-seat beliefs.
    ///
    /// # Errors
    /// Returns [`BeliefError`] if the cursor viewer, sequence continuity,
    /// batch length, or SHA-256 chain digest is invalid.
    pub fn verify_and_apply_batch(
        &mut self,
        cursor: &StreamCursor,
        events: &[RedactedEvent],
        observation: Option<&SeatObservation>,
    ) -> Result<(), BeliefError> {
        self.verify_cursor(cursor, events)?;

        let mut hand_cast_consumed: Vec<(SeatId, CardRef)> = Vec::new();
        for (offset, event) in events.iter().enumerate() {
            let event_seq = cursor
                .prev_seq
                .saturating_add(u64::try_from(offset).unwrap_or(u64::MAX))
                .saturating_add(1);
            self.apply_event(event_seq, event, &mut hand_cast_consumed);
        }

        if let Some(obs) = observation {
            self.reconcile_observation(obs);
        }

        self.last_cursor = Some(cursor.clone());
        Ok(())
    }

    /// Re-anchors the tracker after a ring-evicted reconnect resync snapshot
    /// (`design/spec.md` §3.1).
    ///
    /// # Errors
    /// Returns [`BeliefError::CursorViewerMismatch`] if the cursor belongs to a
    /// different viewer.
    pub fn resync_from_observation(
        &mut self,
        cursor: &StreamCursor,
        observation: &SeatObservation,
    ) -> Result<(), BeliefError> {
        if cursor.viewer != self.viewer {
            return Err(BeliefError::CursorViewerMismatch {
                expected: self.viewer,
                actual: cursor.viewer,
            });
        }
        self.last_cursor = Some(cursor.clone());
        self.reconcile_observation(observation);
        Ok(())
    }

    fn verify_cursor(
        &self,
        cursor: &StreamCursor,
        events: &[RedactedEvent],
    ) -> Result<(), BeliefError> {
        if cursor.viewer != self.viewer {
            return Err(BeliefError::CursorViewerMismatch {
                expected: self.viewer,
                actual: cursor.viewer,
            });
        }

        let expected_len = u64::try_from(events.len()).unwrap_or(u64::MAX);
        if cursor.seq.checked_sub(cursor.prev_seq) != Some(expected_len) {
            return Err(BeliefError::CursorLengthMismatch {
                prev_seq: cursor.prev_seq,
                seq: cursor.seq,
                event_count: events.len(),
            });
        }

        let prev_digest = match &self.last_cursor {
            None => {
                if cursor.prev_seq != 0 {
                    return Err(BeliefError::CursorSequenceGap {
                        expected_prev: 0,
                        actual_prev: cursor.prev_seq,
                    });
                }
                GENESIS_CURSOR_DIGEST
            }
            Some(prev) => {
                if cursor.prev_seq != prev.seq {
                    return Err(BeliefError::CursorSequenceGap {
                        expected_prev: prev.seq,
                        actual_prev: cursor.prev_seq,
                    });
                }
                // Re-delivery of an unchanged prompt with 0 new events keeps digest stable.
                if events.is_empty() && cursor.digest == prev.digest {
                    return Ok(());
                }
                prev.digest.as_str()
            }
        };

        let expected = compute_cursor_digest(prev_digest, cursor.viewer, cursor.seq, events)?;
        if cursor.digest != expected {
            return Err(BeliefError::CursorDigestMismatch {
                seq: cursor.seq,
                expected,
                actual: cursor.digest.clone(),
            });
        }
        Ok(())
    }

    fn seat_mut(&mut self, seat: SeatId) -> &mut SeatBelief {
        self.seats
            .entry(seat)
            .or_insert_with(|| SeatBelief::new(seat))
    }

    fn apply_event(
        &mut self,
        event_seq: u64,
        event: &RedactedEvent,
        hand_cast_consumed: &mut Vec<(SeatId, CardRef)>,
    ) {
        match event {
            RedactedEvent::TurnBegan { turn, active_seat } => {
                self.turn = *turn;
                self.active_seat = Some(*active_seat);
                for belief in self.seats.values_mut() {
                    belief.turn_history = TurnHistoryFacts {
                        land_play_limit: 1,
                        ..TurnHistoryFacts::default()
                    };
                }
            }
            RedactedEvent::StepChanged { phase, step } => {
                self.phase = *phase;
                self.step = *step;
            }
            RedactedEvent::ZoneMove {
                owner,
                from,
                to,
                from_handle: _,
                to_handle: _,
                card,
                reason,
            } => {
                let owner_seat = *owner;
                let from_zone = from.zone;
                let to_zone = to.zone;
                let is_self = self.viewer == Some(owner_seat);

                // Source zone updates
                let popped_top = match from_zone {
                    ZoneKind::Library => {
                        let belief = self.seat_mut(owner_seat);
                        belief.library_count = belief.library_count.saturating_sub(1);
                        if from.position_from_top == Some(0) {
                            belief.pop_exact_top_pin()
                        } else {
                            None
                        }
                    }
                    ZoneKind::Hand => {
                        let belief = self.seat_mut(owner_seat);
                        belief.hand_count = belief.hand_count.saturating_sub(1);
                        if let Some(known_card) = card {
                            if is_self {
                                belief.remove_known_hand_card(known_card);
                            } else {
                                belief.attribute_or_consume_hand_card(known_card);
                                if *reason == MoveReasonTag::Cast {
                                    hand_cast_consumed.push((owner_seat, known_card.clone()));
                                }
                            }
                        }
                        None
                    }
                    ZoneKind::Battlefield => {
                        if to_zone == ZoneKind::Graveyard {
                            let belief = self.seat_mut(owner_seat);
                            belief.turn_history.creatures_died =
                                belief.turn_history.creatures_died.saturating_add(1);
                        }
                        None
                    }
                    ZoneKind::Graveyard
                    | ZoneKind::Stack
                    | ZoneKind::Exile
                    | ZoneKind::Command
                    | ZoneKind::Sideboard => None,
                };

                // Destination zone updates
                match to_zone {
                    ZoneKind::Hand => {
                        let belief = self.seat_mut(owner_seat);
                        belief.hand_count = belief.hand_count.saturating_add(1);
                        if *reason == MoveReasonTag::Draw {
                            belief.turn_history.cards_drawn =
                                belief.turn_history.cards_drawn.saturating_add(1);
                        }
                        if let Some(known_card) = card.clone().or(popped_top) {
                            belief.insert_known_hand_card(known_card);
                        } else if !is_self && from_zone == ZoneKind::Library {
                            belief.pending_hidden_draws.push_back(HiddenDrawRecord {
                                draw_seq: event_seq,
                                from_top_index: from.position_from_top,
                                attributed_card: None,
                            });
                        }
                    }
                    ZoneKind::Library => {
                        let belief = self.seat_mut(owner_seat);
                        belief.library_count = belief.library_count.saturating_add(1);
                        if to.position_from_top == Some(0) {
                            belief.shift_library_push_top(card.clone());
                        } else if to.position_from_bottom == Some(0) {
                            belief.shift_library_push_bottom(card.clone());
                        }
                    }
                    ZoneKind::Battlefield => {
                        let belief = self.seat_mut(owner_seat);
                        if *reason == MoveReasonTag::PlayLand {
                            belief.turn_history.lands_played =
                                belief.turn_history.lands_played.saturating_add(1);
                        } else {
                            belief.turn_history.nonland_permanents_entered = belief
                                .turn_history
                                .nonland_permanents_entered
                                .saturating_add(1);
                        }
                    }
                    ZoneKind::Graveyard
                    | ZoneKind::Stack
                    | ZoneKind::Exile
                    | ZoneKind::Command
                    | ZoneKind::Sideboard => {}
                }
            }
            RedactedEvent::CardsObserved {
                observer_scope: _,
                entries,
            } => {
                // Count multiplicities per `(owner, card)` inside this single observation so
                // revealing e.g. two copies of Lightning Bolt via Thoughtseize records both
                // copies even before `reconcile_observation` populates `hand_count`.
                let mut observed_hand_counts: Vec<(SeatId, CardRef, usize)> = Vec::new();
                for entry in entries {
                    match entry.zone_pos.zone {
                        ZoneKind::Hand => {
                            if let Some((_, _, cnt)) = observed_hand_counts
                                .iter_mut()
                                .find(|(s, c, _)| *s == entry.owner && cards_match(c, &entry.card))
                            {
                                *cnt += 1;
                            } else {
                                observed_hand_counts.push((entry.owner, entry.card.clone(), 1));
                            }
                        }
                        ZoneKind::Library => {
                            let belief = self.seat_mut(entry.owner);
                            if let Some(top_idx) = entry.zone_pos.position_from_top {
                                belief.set_library_pin(
                                    entry.card.clone(),
                                    KnownLibraryPlacement::ExactFromTop { index: top_idx },
                                );
                            } else if let Some(bot_idx) = entry.zone_pos.position_from_bottom {
                                belief.set_library_pin(
                                    entry.card.clone(),
                                    KnownLibraryPlacement::ExactFromBottom { index: bot_idx },
                                );
                            }
                        }
                        ZoneKind::Battlefield
                        | ZoneKind::Graveyard
                        | ZoneKind::Stack
                        | ZoneKind::Exile
                        | ZoneKind::Command
                        | ZoneKind::Sideboard => {}
                    }
                }
                for (owner, card, observed_count) in observed_hand_counts {
                    let belief = self.seat_mut(owner);
                    let existing_count = belief
                        .known_hand_cards
                        .iter()
                        .filter(|known| cards_match(known, &card))
                        .count();
                    for _ in existing_count..observed_count {
                        belief.insert_known_hand_card(card.clone());
                    }
                }
            }
            RedactedEvent::LibraryShuffled { owner } => {
                self.seat_mut(*owner).on_shuffle();
            }
            RedactedEvent::LibraryReordered {
                owner,
                chooser: _,
                top_count,
                bottom_count,
                known_top,
                known_bottom,
            } => {
                let belief = self.seat_mut(*owner);
                let top_n = *top_count;
                let bot_n = *bottom_count;
                let total_looked = top_n.saturating_add(bot_n);

                // Invalidate exact pins inside the affected top window and shift remaining top pins.
                let mut kept = Vec::new();
                for mut entry in belief.known_library.drain(..) {
                    match entry.placement {
                        KnownLibraryPlacement::ExactFromTop { index } => {
                            if index >= total_looked {
                                entry.placement = KnownLibraryPlacement::ExactFromTop {
                                    index: index.saturating_sub(bot_n),
                                };
                                kept.push(entry);
                            }
                        }
                        KnownLibraryPlacement::ExactFromBottom { index } => {
                            entry.placement = KnownLibraryPlacement::ExactFromBottom {
                                index: index.saturating_add(bot_n),
                            };
                            kept.push(entry);
                        }
                        KnownLibraryPlacement::InTopRange { .. } => kept.push(entry),
                    }
                }
                belief.known_library = kept;

                if let Some(top_cards) = known_top {
                    for (idx, card) in top_cards.iter().enumerate() {
                        belief.set_library_pin(
                            card.clone(),
                            KnownLibraryPlacement::ExactFromTop {
                                index: u32::try_from(idx).unwrap_or(u32::MAX),
                            },
                        );
                    }
                }
                if let Some(bottom_cards) = known_bottom {
                    let count = bottom_cards.len();
                    for (idx, card) in bottom_cards.iter().enumerate() {
                        // Index 0 of `known_bottom` is closest to bottom (0 = very bottom).
                        let bot_idx =
                            u32::try_from(count.saturating_sub(1).saturating_sub(idx)).unwrap_or(0);
                        belief.set_library_pin(
                            card.clone(),
                            KnownLibraryPlacement::ExactFromBottom { index: bot_idx },
                        );
                    }
                }
            }
            RedactedEvent::SpellCastCommitted {
                caster,
                stack_handle: _,
                card,
                face_down: _,
                cast_method: _,
                from_zone,
            } => {
                let is_self = self.viewer == Some(*caster);
                let belief = self.seat_mut(*caster);
                belief.turn_history.spells_cast = belief.turn_history.spells_cast.saturating_add(1);
                if *from_zone == ZoneKind::Hand
                    && !is_self
                    && let Some(cast_card) = card
                {
                    if let Some(pos) = hand_cast_consumed
                        .iter()
                        .position(|(s, c)| s == caster && cards_match(c, cast_card))
                    {
                        hand_cast_consumed.remove(pos);
                    } else {
                        belief.attribute_or_consume_hand_card(cast_card);
                    }
                }
            }
            RedactedEvent::LifeChanged {
                seat,
                delta,
                new_life: _,
                is_damage,
                is_combat_damage,
            } => {
                let belief = self.seat_mut(*seat);
                if *delta > 0 {
                    belief.turn_history.life_gained = belief
                        .turn_history
                        .life_gained
                        .saturating_add(delta.unsigned_abs());
                } else if *delta < 0 {
                    let lost = delta.unsigned_abs();
                    belief.turn_history.life_lost =
                        belief.turn_history.life_lost.saturating_add(lost);
                    if *is_damage {
                        belief.turn_history.total_damage_taken =
                            belief.turn_history.total_damage_taken.saturating_add(lost);
                    }
                    if *is_combat_damage {
                        belief.turn_history.combat_damage_taken =
                            belief.turn_history.combat_damage_taken.saturating_add(lost);
                    }
                }
            }
            RedactedEvent::AttackersDeclared {
                active_seat,
                attacks,
            } => {
                let belief = self.seat_mut(*active_seat);
                let count = u32::try_from(attacks.len()).unwrap_or(u32::MAX);
                belief.turn_history.attackers_declared_count = belief
                    .turn_history
                    .attackers_declared_count
                    .saturating_add(count);
            }
            RedactedEvent::AbilityActivatedCommitted { .. }
            | RedactedEvent::AbilityTriggeredPutOnStack { .. }
            | RedactedEvent::DamageDealt { .. }
            | RedactedEvent::CountersChanged { .. }
            | RedactedEvent::PermanentTappedChanged { .. }
            | RedactedEvent::FaceTurned { .. }
            | RedactedEvent::BlockersDeclared { .. }
            | RedactedEvent::ShieldOrDelayedEffectCreated { .. }
            | RedactedEvent::ChanceOutcome { .. }
            | RedactedEvent::PlayerEliminated { .. } => {}
        }
    }

    fn reconcile_observation(&mut self, obs: &SeatObservation) {
        self.turn = obs.turn;
        self.active_seat = Some(obs.active_seat);
        self.phase = obs.phase;
        self.step = obs.step;

        for player in &obs.players {
            self.reconcile_player(player);
        }
    }

    fn reconcile_player(&mut self, player: &PlayerView) {
        let belief = self.seat_mut(player.seat);
        belief.hand_count = player.hand_count;
        belief.library_count = player.library_count;
        belief.turn_history = player.turn_history;

        if let Some(full_hand) = &player.hand {
            let mut cards: Vec<CardRef> = full_hand
                .iter()
                .filter_map(|obj| obj.card.clone())
                .collect();
            cards.sort();
            belief.known_hand_cards = cards;
            belief.pending_hidden_draws.clear();
        } else if !player.known_hand_cards.is_empty() {
            // Merge authoritative revealed cards from snapshot with event-tracked reveals.
            for card in &player.known_hand_cards {
                if !belief
                    .known_hand_cards
                    .iter()
                    .any(|known| cards_match(known, card))
                {
                    belief.insert_known_hand_card(card.clone());
                }
            }
            let max_hand = usize::try_from(player.hand_count).unwrap_or(usize::MAX);
            if belief.known_hand_cards.len() > max_hand {
                belief.known_hand_cards.truncate(max_hand);
            }
        } else if player.hand_count == 0 {
            belief.known_hand_cards.clear();
            belief.pending_hidden_draws.clear();
        }

        if !player.known_library.is_empty() {
            for entry in &player.known_library {
                if !belief.known_library.iter().any(|existing| {
                    existing.placement == entry.placement
                        && cards_match(&existing.card, &entry.card)
                }) {
                    belief.known_library.push(entry.clone());
                }
            }
        }
    }
}

fn cards_match(a: &CardRef, b: &CardRef) -> bool {
    if let (Some(oa), Some(ob)) = (&a.oracle_id, &b.oracle_id) {
        oa == ob && a.face_index == b.face_index
    } else {
        a.full_name == b.full_name && a.face_index == b.face_index
    }
}

#[cfg(test)]
mod tests {
    use magic_table_proto::{CastMethodTag, ObservedCardEntry, ObserverScope, ZonePositionRef};

    use super::*;

    fn make_cursor(
        prev_digest: &str,
        viewer: Option<SeatId>,
        prev_seq: u64,
        events: &[RedactedEvent],
    ) -> StreamCursor {
        let seq = prev_seq + u64::try_from(events.len()).expect("len");
        let digest = compute_cursor_digest(prev_digest, viewer, seq, events).expect("digest");
        StreamCursor {
            viewer,
            prev_seq,
            seq,
            digest,
        }
    }

    #[test]
    fn tracks_reveals_library_pins_shuffles_and_hidden_draw_attribution() {
        let mut tracker = BeliefTracker::new(Some(SeatId(0)), 2);
        let bolt = CardRef::normal("Lightning Bolt", Some("oid-bolt".to_owned()));
        let bears = CardRef::normal("Grizzly Bears", Some("oid-bears".to_owned()));

        // Batch 1: Turn 1, opponent draws 1 unknown card, then opponent reveals Bears in hand,
        // and we observe Bolt on top of opponent's library.
        let batch1 = vec![
            RedactedEvent::TurnBegan {
                turn: 1,
                active_seat: SeatId(1),
            },
            RedactedEvent::ZoneMove {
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
            },
            RedactedEvent::CardsObserved {
                observer_scope: ObserverScope::PublicReveal,
                entries: vec![
                    ObservedCardEntry {
                        owner: SeatId(1),
                        zone_pos: ZonePositionRef {
                            zone: ZoneKind::Hand,
                            position_from_top: None,
                            position_from_bottom: None,
                        },
                        handle: None,
                        card: bears.clone(),
                    },
                    ObservedCardEntry {
                        owner: SeatId(1),
                        zone_pos: ZonePositionRef {
                            zone: ZoneKind::Library,
                            position_from_top: Some(0),
                            position_from_bottom: None,
                        },
                        handle: None,
                        card: bolt.clone(),
                    },
                ],
            },
        ];
        let c1 = make_cursor(GENESIS_CURSOR_DIGEST, Some(SeatId(0)), 0, &batch1);
        tracker
            .verify_and_apply_batch(&c1, &batch1, None)
            .expect("apply batch 1");

        let opp = tracker.seat_belief(SeatId(1)).expect("seat 1");
        assert_eq!(opp.turn_history.cards_drawn, 1);
        assert_eq!(opp.pending_hidden_draws.len(), 1);
        assert_eq!(opp.known_hand_cards, vec![bears.clone()]);
        assert_eq!(opp.known_library.len(), 1);
        assert_eq!(
            opp.known_library[0].placement,
            KnownLibraryPlacement::ExactFromTop { index: 0 }
        );

        // Batch 2: Opponent casts an unrevealed Shock from hand -> attributes hidden draw!
        let shock = CardRef::normal("Shock", Some("oid-shock".to_owned()));
        let batch2 = vec![
            RedactedEvent::ZoneMove {
                owner: SeatId(1),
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
                from_handle: None,
                to_handle: None,
                card: Some(shock.clone()),
                reason: MoveReasonTag::Cast,
            },
            RedactedEvent::SpellCastCommitted {
                caster: SeatId(1),
                stack_handle: magic_table_proto::ObjHandle::from_raw(1),
                card: Some(shock.clone()),
                face_down: false,
                cast_method: CastMethodTag::Normal,
                from_zone: ZoneKind::Hand,
            },
        ];
        let c2 = make_cursor(&c1.digest, Some(SeatId(0)), c1.seq, &batch2);
        tracker
            .verify_and_apply_batch(&c2, &batch2, None)
            .expect("apply batch 2");

        let opp = tracker.seat_belief(SeatId(1)).expect("seat 1");
        assert_eq!(opp.turn_history.spells_cast, 1);
        assert!(opp.pending_hidden_draws.is_empty());
        assert_eq!(opp.attributed_draws.len(), 1);
        assert_eq!(opp.attributed_draws[0].attributed_card, Some(shock));
        assert_eq!(opp.known_hand_cards, vec![bears]);

        // Batch 3: Opponent shuffles library -> ExactFromTop(0) degrades to InTopRange.
        tracker.seat_mut(SeatId(1)).library_count = 40;
        let batch3 = vec![RedactedEvent::LibraryShuffled { owner: SeatId(1) }];
        let c3 = make_cursor(&c2.digest, Some(SeatId(0)), c2.seq, &batch3);
        tracker
            .verify_and_apply_batch(&c3, &batch3, None)
            .expect("apply batch 3");

        let opp = tracker.seat_belief(SeatId(1)).expect("seat 1");
        assert_eq!(
            opp.known_library[0].placement,
            KnownLibraryPlacement::InTopRange {
                start_inclusive: 0,
                end_exclusive: 40,
            }
        );
    }

    #[test]
    fn detects_tampered_cursor_digest_sequence_gap_and_viewer_mismatch() {
        let mut tracker = BeliefTracker::new(Some(SeatId(0)), 2);
        let events = vec![RedactedEvent::TurnBegan {
            turn: 1,
            active_seat: SeatId(0),
        }];
        let mut cursor = make_cursor(GENESIS_CURSOR_DIGEST, Some(SeatId(0)), 0, &events);

        // Tamper digest
        let mut bad_digest = cursor.clone();
        bad_digest.digest = "sha256:deadbeef".to_owned();
        assert!(matches!(
            tracker.verify_and_apply_batch(&bad_digest, &events, None),
            Err(BeliefError::CursorDigestMismatch { .. })
        ));

        // Tamper event payload while keeping original digest
        let tampered_events = vec![RedactedEvent::TurnBegan {
            turn: 99,
            active_seat: SeatId(0),
        }];
        assert!(matches!(
            tracker.verify_and_apply_batch(&cursor, &tampered_events, None),
            Err(BeliefError::CursorDigestMismatch { .. })
        ));

        // Wrong viewer
        cursor.viewer = Some(SeatId(1));
        assert!(matches!(
            tracker.verify_and_apply_batch(&cursor, &events, None),
            Err(BeliefError::CursorViewerMismatch { .. })
        ));

        // Valid batch 1 succeeds; skipped prev_seq on batch 2 fails
        cursor.viewer = Some(SeatId(0));
        tracker
            .verify_and_apply_batch(&cursor, &events, None)
            .expect("valid batch 1");
        let gap_cursor = make_cursor(&cursor.digest, Some(SeatId(0)), 5, &events);
        assert!(matches!(
            tracker.verify_and_apply_batch(&gap_cursor, &events, None),
            Err(BeliefError::CursorSequenceGap {
                expected_prev: 1,
                actual_prev: 5
            })
        ));
    }
}
