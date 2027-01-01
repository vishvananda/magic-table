#![forbid(clippy::wildcard_enum_match_arm)]

//! Open- and closed-decklist Bayesian posterior inference (`DeckPosterior`)
//! combining exact hypergeometric accounting (`DeckDisclosure::Open`) and
//! Dirichlet-multinomial deck-catalog priors (`DeckDisclosure::Closed`) with
//! [`crate::BeliefTracker`] observations (`design/protocol.md` §5 Phase 3).

use std::collections::BTreeMap;

use magic_table_proto::{
    CardRef, DeckSpec, DisclosedDeck, KnownLibraryPlacement, SeatId, SeatObservation,
};

use crate::belief::SeatBelief;

/// Prior over an opponent's unknown deck composition used under
/// [`magic_table_proto::DeckDisclosure::Closed`].
#[derive(Clone, Debug, PartialEq)]
pub struct DeckPrior {
    /// Human-readable label for the prior (e.g., `"constructed-catalog"`).
    pub label: String,
    /// Expected total main-deck size if not otherwise known.
    pub expected_deck_size: u32,
    /// Dirichlet pseudo-counts keyed by canonical `full_name`.
    pub pseudo_counts: BTreeMap<String, f64>,
    /// Representative [`CardRef`] per canonical `full_name`.
    pub card_refs: BTreeMap<String, CardRef>,
    /// Maximum legal copies per card (e.g., `4` for Constructed, `1` for Commander).
    pub max_copies_per_nonbasic: u32,
}

impl DeckPrior {
    /// Builds a Dirichlet-smoothed prior from a collection of reference
    /// template decklists (e.g., archetype lists in a metagame catalog).
    #[must_use]
    pub fn from_templates(
        label: impl Into<String>,
        templates: &[DeckSpec],
        concentration: f64,
        max_copies_per_nonbasic: u32,
    ) -> Self {
        let mut totals: BTreeMap<String, f64> = BTreeMap::new();
        let mut card_refs: BTreeMap<String, CardRef> = BTreeMap::new();
        let mut total_size: f64 = 0.0;

        let n = templates.len().max(1);
        #[expect(
            clippy::cast_precision_loss,
            reason = "template counts are small metagame decklists well below 2^52"
        )]
        let inv_n = 1.0 / (n as f64);

        for deck in templates {
            let mut deck_total = 0u32;
            for entry in &deck.main {
                deck_total = deck_total.saturating_add(entry.count);
                let name = entry.card.full_name.clone();
                card_refs
                    .entry(name.clone())
                    .or_insert_with(|| entry.card.clone());
                *totals.entry(name).or_insert(0.0) += f64::from(entry.count) * inv_n;
            }
            total_size += f64::from(deck_total) * inv_n;
        }

        let scale = concentration.max(0.01);
        for weight in totals.values_mut() {
            *weight = (*weight * scale).max(0.01);
        }

        let expected_deck_size = if total_size.is_finite() && total_size >= 1.0 {
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "total_size is checked finite and >= 1.0 for standard Magic deck sizes"
            )]
            {
                total_size.round() as u32
            }
        } else {
            60
        };

        Self {
            label: label.into(),
            expected_deck_size,
            pseudo_counts: totals,
            card_refs,
            max_copies_per_nonbasic,
        }
    }

    /// Builds a flat uniform prior over a list of candidate [`CardRef`]s.
    #[must_use]
    pub fn uniform(
        label: impl Into<String>,
        cards: &[CardRef],
        expected_deck_size: u32,
        weight_per_card: f64,
        max_copies_per_nonbasic: u32,
    ) -> Self {
        let mut pseudo_counts = BTreeMap::new();
        let mut card_refs = BTreeMap::new();
        let w = weight_per_card.max(0.01);
        for card in cards {
            pseudo_counts.insert(card.full_name.clone(), w);
            card_refs.insert(card.full_name.clone(), card.clone());
        }
        Self {
            label: label.into(),
            expected_deck_size,
            pseudo_counts,
            card_refs,
            max_copies_per_nonbasic,
        }
    }
}

/// Per-seat unknown-zone posterior supporting both exact open-decklist
/// hypergeometric accounting and closed-decklist Dirichlet-multinomial updates.
#[derive(Clone, Debug)]
pub struct DeckPosterior {
    seat: SeatId,
    exact_deck: Option<BTreeMap<String, u32>>,
    card_refs: BTreeMap<String, CardRef>,
    prior: Option<DeckPrior>,
    /// Publicly accounted + known-hand + exact-pinned library copies per card name.
    accounted_copies: BTreeMap<String, u32>,
    /// Total remaining unknown cards across opponent's unknown hand + unpinned library.
    unknown_zone_size: u32,
    /// Exact remaining counts (populated under `DeckDisclosure::Open`).
    exact_remaining: BTreeMap<String, u32>,
    /// Posterior Dirichlet weights over unknown cards (populated under `DeckDisclosure::Closed`).
    closed_weights: BTreeMap<String, f64>,
}

impl DeckPosterior {
    /// Initializes a posterior for `seat` from the `game_start` [`DisclosedDeck`]
    /// and an optional [`DeckPrior`] for closed-decklist inference.
    #[must_use]
    pub fn from_disclosed(
        seat: SeatId,
        disclosed: &DisclosedDeck,
        prior: Option<DeckPrior>,
    ) -> Self {
        let mut card_refs = BTreeMap::new();
        if let Some(p) = &prior {
            card_refs.clone_from(&p.card_refs);
        }

        let (exact_deck, initial_size) = match disclosed {
            DisclosedDeck::Exact { deck } => {
                let mut counts = BTreeMap::new();
                let mut total = 0u32;
                for entry in &deck.main {
                    total = total.saturating_add(entry.count);
                    *counts.entry(entry.card.full_name.clone()).or_insert(0) += entry.count;
                    card_refs
                        .entry(entry.card.full_name.clone())
                        .or_insert_with(|| entry.card.clone());
                }
                (Some(counts), total)
            }
            DisclosedDeck::CountsOnly { main_count, .. } => (None, *main_count),
        };

        let mut posterior = Self {
            seat,
            exact_remaining: exact_deck.clone().unwrap_or_default(),
            exact_deck,
            card_refs,
            prior,
            accounted_copies: BTreeMap::new(),
            unknown_zone_size: initial_size,
            closed_weights: BTreeMap::new(),
        };
        posterior.recompute_closed_weights();
        posterior
    }

    /// Target seat this posterior models.
    #[must_use]
    pub const fn seat(&self) -> SeatId {
        self.seat
    }

    /// Returns `true` if backed by an exact open decklist.
    #[must_use]
    pub const fn is_open_deck(&self) -> bool {
        self.exact_deck.is_some()
    }

    /// Estimated number of unknown cards in this seat's unrevealed hand + unpinned library.
    #[must_use]
    pub const fn unknown_zone_size(&self) -> u32 {
        self.unknown_zone_size
    }

    /// Total accounted copies observed so far for `card_name`.
    #[must_use]
    pub fn accounted_count(&self, card_name: &str) -> u32 {
        self.accounted_copies.get(card_name).copied().unwrap_or(0)
    }

    /// Exact remaining unknown copies of `card_name` (only `Some` under `DeckDisclosure::Open`).
    #[must_use]
    pub fn exact_remaining_count(&self, card_name: &str) -> Option<u32> {
        self.exact_deck
            .as_ref()
            .map(|_| self.exact_remaining.get(card_name).copied().unwrap_or(0))
    }

    /// Synchronizes the posterior against the latest authoritative
    /// [`SeatObservation`] and incremental [`SeatBelief`], deducting all
    /// publicly visible cards (battlefield, graveyard, exile, command, stack),
    /// known hand cards, and exact/range-known library entries.
    pub fn sync_from_state(&mut self, obs: &SeatObservation, belief: &SeatBelief) {
        self.accounted_copies.clear();

        let mut add_card = |card: &CardRef| {
            self.card_refs
                .entry(card.full_name.clone())
                .or_insert_with(|| card.clone());
            *self
                .accounted_copies
                .entry(card.full_name.clone())
                .or_insert(0) += 1;
        };

        // Count all cards owned by `self.seat` across all public zones of all players + stack.
        for player in &obs.players {
            for perm in &player.battlefield {
                if perm.owner == self.seat
                    && !perm.is_token
                    && let Some(card) = &perm.card
                {
                    add_card(card);
                }
            }
            for obj in player
                .graveyard
                .iter()
                .chain(player.exile.iter())
                .chain(player.command.iter())
            {
                if obj.owner == self.seat
                    && let Some(card) = &obj.card
                {
                    add_card(card);
                }
            }
        }
        for item in &obs.stack {
            if item.owner == self.seat
                && let Some(card) = &item.card
            {
                add_card(card);
            }
        }

        // Add revealed hand cards tracked by `BeliefTracker` (e.g. Thoughtseize, Courser draw).
        for card in &belief.known_hand_cards {
            add_card(card);
        }

        // Count exact-positioned library pins (`ExactFromTop` / `ExactFromBottom`) as accounted
        // (range-known cards remain in the unknown-position pool, though their multiset is known).
        let mut exact_pinned_library: u32 = 0;
        let mut range_cards: Vec<CardRef> = Vec::new();
        for entry in &belief.known_library {
            match entry.placement {
                KnownLibraryPlacement::ExactFromTop { .. }
                | KnownLibraryPlacement::ExactFromBottom { .. } => {
                    exact_pinned_library = exact_pinned_library.saturating_add(1);
                    add_card(&entry.card);
                }
                KnownLibraryPlacement::InTopRange { .. } => {
                    range_cards.push(entry.card.clone());
                }
            }
        }
        for card in range_cards {
            self.card_refs.entry(card.full_name.clone()).or_insert(card);
        }

        let known_hand_u32 = u32::try_from(belief.known_hand_cards.len()).unwrap_or(u32::MAX);
        let unknown_hand = belief.hand_count.saturating_sub(known_hand_u32);
        let unknown_lib = belief.library_count.saturating_sub(exact_pinned_library);
        self.unknown_zone_size = unknown_hand.saturating_add(unknown_lib);

        if let Some(exact) = &self.exact_deck {
            self.exact_remaining.clear();
            for (name, &total_copies) in exact {
                let seen = self.accounted_copies.get(name).copied().unwrap_or(0);
                let left = total_copies.saturating_sub(seen);
                if left > 0 {
                    self.exact_remaining.insert(name.clone(), left);
                }
            }
        } else {
            self.recompute_closed_weights();
        }
    }

    /// Posterior probability that a single uniformly sampled unknown card is `card_name`.
    #[must_use]
    pub fn single_card_probability(&self, card_name: &str) -> f64 {
        if self.unknown_zone_size == 0 {
            return 0.0;
        }
        if self.exact_deck.is_some() {
            let rem = self.exact_remaining.get(card_name).copied().unwrap_or(0);
            let total: u32 = self.exact_remaining.values().copied().sum();
            let denom = total.max(self.unknown_zone_size);
            if denom == 0 {
                return 0.0;
            }
            return (f64::from(rem) / f64::from(denom)).clamp(0.0, 1.0);
        }

        let total_weight: f64 = self.closed_weights.values().sum();
        if total_weight <= 0.0 {
            return 0.0;
        }
        let weight = self.closed_weights.get(card_name).copied().unwrap_or(0.0);
        (weight / total_weight).clamp(0.0, 1.0)
    }

    /// Probability of seeing at least one copy of `card_name` in `draws` draws
    /// without replacement from the unknown pool (exact hypergeometric under
    /// `Open`, Dirichlet-expected hypergeometric under `Closed`).
    #[must_use]
    pub fn probability_at_least_one(&self, card_name: &str, draws: u32) -> f64 {
        if draws == 0 || self.unknown_zone_size == 0 {
            return 0.0;
        }
        if self.exact_deck.is_some() {
            let k = self.exact_remaining.get(card_name).copied().unwrap_or(0);
            let n = self
                .exact_remaining
                .values()
                .copied()
                .sum::<u32>()
                .max(self.unknown_zone_size);
            return hypergeometric_at_least_one(n, k, draws);
        }

        let p = self.single_card_probability(card_name);
        if p <= 0.0 {
            return 0.0;
        }
        if p >= 1.0 {
            return 1.0;
        }
        let expected_copies = (p * f64::from(self.unknown_zone_size)).round();
        let k = if expected_copies >= f64::from(self.unknown_zone_size) {
            self.unknown_zone_size
        } else if expected_copies <= 0.0 {
            0
        } else {
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "expected_copies is clamped to [1, unknown_zone_size]"
            )]
            {
                expected_copies as u32
            }
        };
        if k == 0 {
            // Smooth fallback when expected copies rounds below 1.
            return 1.0 - (1.0 - p).powi(i32::try_from(draws).unwrap_or(i32::MAX));
        }
        hypergeometric_at_least_one(self.unknown_zone_size, k, draws)
    }

    /// Deterministically samples `count` cards without replacement from the
    /// current posterior for Tier-1 search determinization.
    #[must_use]
    pub fn sample_unknown_cards(&self, seed: u64, count: usize) -> Vec<CardRef> {
        let mut rng = splitmix64(seed ^ 0x6265_6c69_6566_0001 ^ u64::from(self.seat.0));
        if self.exact_deck.is_some() {
            let mut pool = Vec::new();
            for (name, &rem) in &self.exact_remaining {
                let card = self
                    .card_refs
                    .get(name)
                    .cloned()
                    .unwrap_or_else(|| CardRef::normal(name.clone(), None));
                for _ in 0..rem {
                    pool.push(card.clone());
                }
            }
            for i in (1..pool.len()).rev() {
                rng = splitmix64(rng);
                let j = usize::try_from(rng % u64::try_from(i + 1).unwrap_or(1)).unwrap_or(0);
                pool.swap(i, j);
            }
            pool.truncate(count);
            return pool;
        }

        let mut weights: Vec<(String, f64)> = self
            .closed_weights
            .iter()
            .filter(|&(_, &w)| w > 0.0)
            .map(|(k, &w)| (k.clone(), w))
            .collect();
        let mut sampled = Vec::with_capacity(count);
        for _ in 0..count {
            let total: f64 = weights.iter().map(|(_, w)| *w).sum();
            if total <= 0.0 {
                break;
            }
            rng = splitmix64(rng);
            #[expect(
                clippy::cast_precision_loss,
                reason = "53-bit uniform mantissa extraction is exact"
            )]
            let u = ((rng >> 11) as f64) / ((1u64 << 53) as f64);
            let mut target = u * total;
            let mut chosen_idx = weights.len() - 1;
            for (idx, (_, w)) in weights.iter().enumerate() {
                if target <= *w {
                    chosen_idx = idx;
                    break;
                }
                target -= *w;
            }
            let (name, w) = &mut weights[chosen_idx];
            let card = self
                .card_refs
                .get(name)
                .cloned()
                .unwrap_or_else(|| CardRef::normal(name.clone(), None));
            sampled.push(card);
            // Soft depletion for non-basic sampling without replacement.
            *w = (*w - 1.0).max(0.05);
        }
        sampled
    }

    fn recompute_closed_weights(&mut self) {
        if self.exact_deck.is_some() {
            return;
        }
        self.closed_weights.clear();
        let max_nonbasic = self
            .prior
            .as_ref()
            .map_or(4, |prior| prior.max_copies_per_nonbasic);

        // Start from prior pseudo-counts.
        if let Some(prior) = &self.prior {
            for (name, &alpha) in &prior.pseudo_counts {
                let seen = self.accounted_copies.get(name).copied().unwrap_or(0);
                let basic = is_basic_land(name);
                if !basic && seen >= max_nonbasic {
                    continue;
                }
                // Dirichlet posterior update: observing a card in a closed deck raises
                // confidence that remaining copies exist (up to cap - seen)!
                let posterior_weight = if basic {
                    alpha + f64::from(seen)
                } else {
                    let remaining_room = f64::from(max_nonbasic.saturating_sub(seen));
                    (alpha + f64::from(seen) * 1.5) * (remaining_room / f64::from(max_nonbasic))
                };
                if posterior_weight > 0.0 {
                    self.closed_weights.insert(name.clone(), posterior_weight);
                }
            }
        }

        // Also incorporate any newly observed card not present in the initial prior.
        for (name, &seen) in &self.accounted_copies {
            if self.closed_weights.contains_key(name) {
                continue;
            }
            let basic = is_basic_land(name);
            if !basic && seen >= max_nonbasic {
                continue;
            }
            let remaining_room = if basic {
                f64::from(seen.max(1))
            } else {
                f64::from(max_nonbasic.saturating_sub(seen))
            };
            if remaining_room > 0.0 {
                self.closed_weights.insert(name.clone(), remaining_room);
            }
        }
    }
}

/// Exact hypergeometric probability `P(X >= 1)` for `draws` draws without
/// replacement from population `n` containing `k` successes.
#[must_use]
pub fn hypergeometric_at_least_one(n: u32, k: u32, draws: u32) -> f64 {
    if k == 0 || draws == 0 || n == 0 {
        return 0.0;
    }
    if k >= n || draws > n.saturating_sub(k) {
        return 1.0;
    }
    let mut prob_zero = 1.0_f64;
    for i in 0..draws {
        let num = f64::from(n - k - i);
        let den = f64::from(n - i);
        prob_zero *= num / den;
    }
    (1.0 - prob_zero).clamp(0.0, 1.0)
}

fn is_basic_land(name: &str) -> bool {
    matches!(
        name,
        "Plains"
            | "Island"
            | "Swamp"
            | "Mountain"
            | "Forest"
            | "Wastes"
            | "Snow-Covered Plains"
            | "Snow-Covered Island"
            | "Snow-Covered Swamp"
            | "Snow-Covered Mountain"
            | "Snow-Covered Forest"
            | "Snow-Covered Wastes"
    )
}

const fn splitmix64(x: u64) -> u64 {
    let mut z = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

#[cfg(test)]
mod tests {
    use magic_table_proto::{
        CastMethodTag, DayNightState, DeckCardEntry, ManaPoolView, MoveReasonTag, ObjHandle,
        ObservedCardEntry, ObserverScope, PhaseKind, PlayerStatus, PlayerView, RedactedEvent,
        StepKind, StreamCursor, TurnHistoryFacts, ZoneKind, ZoneObjectView, ZonePositionRef,
        compute_cursor_digest,
    };

    use crate::belief::{BeliefTracker, GENESIS_CURSOR_DIGEST};

    use super::*;

    fn cursor_for(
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

    fn base_obs(opp_hand: u32, opp_lib: u32, opp_gy: Vec<CardRef>) -> SeatObservation {
        let graveyard = opp_gy
            .into_iter()
            .enumerate()
            .map(|(i, card)| ZoneObjectView {
                handle: ObjHandle::from_raw(u64::try_from(i + 100).unwrap_or(100)),
                owner: SeatId(1),
                card: Some(card),
                face_down: false,
                counters: BTreeMap::new(),
                play_permissions: Vec::new(),
                commander_cast_count: None,
            })
            .collect();
        SeatObservation {
            viewer: Some(SeatId(0)),
            turn: 2,
            active_seat: SeatId(1),
            priority_seat: Some(SeatId(0)),
            phase: PhaseKind::PrecombatMain,
            step: StepKind::PrecombatMain,
            passed_priority_seats: Vec::new(),
            day_night: DayNightState::Neither,
            extra_turns_queued: Vec::new(),
            in_flight: None,
            players: vec![
                PlayerView {
                    seat: SeatId(0),
                    status: PlayerStatus::Active,
                    controlled_by: SeatId(0),
                    life: 20,
                    starting_life: 20,
                    counters: BTreeMap::new(),
                    designations: Vec::new(),
                    mana_pool: ManaPoolView::default(),
                    hand_count: 5,
                    library_count: 50,
                    sideboard_count: 0,
                    hand: Some(Vec::new()),
                    known_hand_cards: Vec::new(),
                    known_library: Vec::new(),
                    battlefield: Vec::new(),
                    graveyard: Vec::new(),
                    exile: Vec::new(),
                    command: Vec::new(),
                    commander_damage_taken: BTreeMap::new(),
                    turn_history: TurnHistoryFacts::default(),
                },
                PlayerView {
                    seat: SeatId(1),
                    status: PlayerStatus::Active,
                    controlled_by: SeatId(1),
                    life: 20,
                    starting_life: 20,
                    counters: BTreeMap::new(),
                    designations: Vec::new(),
                    mana_pool: ManaPoolView::default(),
                    hand_count: opp_hand,
                    library_count: opp_lib,
                    sideboard_count: 0,
                    hand: None,
                    known_hand_cards: Vec::new(),
                    known_library: Vec::new(),
                    battlefield: Vec::new(),
                    graveyard,
                    exile: Vec::new(),
                    command: Vec::new(),
                    commander_damage_taken: BTreeMap::new(),
                    turn_history: TurnHistoryFacts::default(),
                },
            ],
            stack: Vec::new(),
            lki_objects: Vec::new(),
            global_effects: Vec::new(),
            extensions: BTreeMap::new(),
        }
    }

    #[test]
    fn thoughtseize_brainstorm_courser_fetchland_and_hidden_draw_posterior_stress_test() {
        let bolt = CardRef::normal("Lightning Bolt", Some("oid-bolt".to_owned()));
        let brainstorm = CardRef::normal("Brainstorm", Some("oid-bs".to_owned()));
        let mountain = CardRef::normal("Mountain", Some("oid-mtn".to_owned()));
        let island = CardRef::normal("Island", Some("oid-isl".to_owned()));

        let opp_deck = DeckSpec {
            main: vec![
                DeckCardEntry {
                    card: bolt.clone(),
                    count: 4,
                },
                DeckCardEntry {
                    card: brainstorm.clone(),
                    count: 4,
                },
                DeckCardEntry {
                    card: mountain.clone(),
                    count: 6,
                },
                DeckCardEntry {
                    card: island.clone(),
                    count: 6,
                },
            ],
            sideboard: Vec::new(),
            commanders: Vec::new(),
            companion: None,
        };

        let mut open_post = DeckPosterior::from_disclosed(
            SeatId(1),
            &DisclosedDeck::Exact {
                deck: opp_deck.clone(),
            },
            None,
        );
        let prior = DeckPrior::from_templates("ur-meta", &[opp_deck], 2.0, 4);
        let mut closed_post = DeckPosterior::from_disclosed(
            SeatId(1),
            &DisclosedDeck::CountsOnly {
                main_count: 20,
                sideboard_count: 0,
                commanders: Vec::new(),
            },
            Some(prior),
        );

        let mut tracker = BeliefTracker::new(Some(SeatId(0)), 2);

        // 1. Thoughtseize reveals 2 Lightning Bolts in opponent's hand + Courser reveals Island on library top!
        let e1 = vec![RedactedEvent::CardsObserved {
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
                    card: bolt.clone(),
                },
                ObservedCardEntry {
                    owner: SeatId(1),
                    zone_pos: ZonePositionRef {
                        zone: ZoneKind::Hand,
                        position_from_top: None,
                        position_from_bottom: None,
                    },
                    handle: None,
                    card: bolt.clone(),
                },
                ObservedCardEntry {
                    owner: SeatId(1),
                    zone_pos: ZonePositionRef {
                        zone: ZoneKind::Library,
                        position_from_top: Some(0),
                        position_from_bottom: None,
                    },
                    handle: None,
                    card: island.clone(),
                },
            ],
        }];
        let obs1 = base_obs(4, 16, Vec::new());
        let c1 = cursor_for(GENESIS_CURSOR_DIGEST, Some(SeatId(0)), 0, &e1);
        tracker
            .verify_and_apply_batch(&c1, &e1, Some(&obs1))
            .expect("batch 1");
        let b1 = tracker.seat_belief(SeatId(1)).expect("seat 1");
        assert_eq!(b1.known_hand_cards.len(), 2);

        open_post.sync_from_state(&obs1, b1);
        closed_post.sync_from_state(&obs1, b1);
        // 2 Bolts known in hand -> only 2 left in 17 unknown cards!
        assert_eq!(open_post.exact_remaining_count("Lightning Bolt"), Some(2));
        assert_eq!(open_post.unknown_zone_size(), 17);
        assert!(open_post.probability_at_least_one("Lightning Bolt", 1) > 0.11);
        assert!(closed_post.single_card_probability("Lightning Bolt") > 0.0);

        // 2. Courser draw: opponent draws the revealed Island from library top -> enters known_hand_cards directly (0 pending hidden draws).
        // Followed by 1 unknown draw + Brainstorm cast from hand + Fetchland LibraryShuffled!
        let e2 = vec![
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
            RedactedEvent::SpellCastCommitted {
                caster: SeatId(1),
                stack_handle: ObjHandle::from_raw(55),
                card: Some(brainstorm.clone()),
                face_down: false,
                cast_method: CastMethodTag::Normal,
                from_zone: ZoneKind::Hand,
            },
            RedactedEvent::LibraryShuffled { owner: SeatId(1) },
        ];
        let obs2 = base_obs(5, 14, vec![brainstorm.clone()]);
        let c2 = cursor_for(&c1.digest, Some(SeatId(0)), c1.seq, &e2);
        tracker
            .verify_and_apply_batch(&c2, &e2, Some(&obs2))
            .expect("batch 2");
        let b2 = tracker.seat_belief(SeatId(1)).expect("seat 1");

        // Island from Courser top pin moved into known_hand_cards; Brainstorm attributed the unknown draw!
        assert!(b2.known_hand_cards.contains(&island));
        assert_eq!(b2.attributed_draws.len(), 1);
        assert_eq!(b2.attributed_draws[0].attributed_card, Some(brainstorm));

        open_post.sync_from_state(&obs2, b2);
        closed_post.sync_from_state(&obs2, b2);
        assert_eq!(open_post.exact_remaining_count("Brainstorm"), Some(3));
        assert_eq!(open_post.exact_remaining_count("Island"), Some(5));

        let sampled_open = open_post.sample_unknown_cards(99, 5);
        assert_eq!(sampled_open.len(), 5);
        let sampled_closed = closed_post.sample_unknown_cards(99, 5);
        assert_eq!(sampled_closed.len(), 5);
    }
}
