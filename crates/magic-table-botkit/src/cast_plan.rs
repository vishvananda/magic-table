#![forbid(clippy::wildcard_enum_match_arm)]

//! Multi-step CR 601.2 staged-prompt plan cache and `Cancel` blacklist helper
//! (`design/protocol.md` §3.2).

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use magic_table_proto::decision::AmountAssignment;
use magic_table_proto::{
    AnswerSpec, ChoiceId, DecisionAnswer, DecisionPrompt, DecisionPurpose, InFlightAnnouncement,
    ManaAnswer, ManaTapStep, ObjHandle, PromptSpec, TargetRef, TargetSlotPick, ValuePick,
};

/// Planned trajectory for a multi-step CR 601.2 cast or activation chosen at a
/// `Priority` decision root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CastPlan {
    /// `DecisionPrompt::decision_seq` of the root `Priority` prompt.
    pub root_decision_seq: u64,
    /// `ChoiceId` chosen at the root `Priority` prompt (blacklisted if canceled).
    pub root_choice_id: ChoiceId,
    /// Planned mode ordinals (for `SelectModes`).
    pub mode_ordinals: Vec<u32>,
    /// Planned numeric choices (for `ChooseNumber`, e.g., `X`).
    pub numbers: Vec<i32>,
    /// Ordered queue of planned targets consumed across one or more `SelectTargets` prompts.
    pub targets: VecDeque<TargetRef>,
    /// Planned amounts per target (for `AssignAmounts`).
    pub amounts: Vec<(TargetRef, u32)>,
    /// Optional explicit mana taps (`None` uses `ManaAnswer::ConfirmAuto` when legal).
    pub mana_steps: Option<Vec<ManaTapStep>>,
    /// Planned object handles (for sacrifice/exile/tap additional costs).
    pub object_handles: VecDeque<ObjHandle>,
    /// Planned scalar values (for `ChooseValue`).
    pub values: VecDeque<String>,
}

impl CastPlan {
    /// Creates an empty cast plan anchored at `(root_decision_seq, root_choice_id)`.
    #[must_use]
    pub fn new(root_decision_seq: u64, root_choice_id: ChoiceId) -> Self {
        Self {
            root_decision_seq,
            root_choice_id,
            mode_ordinals: Vec::new(),
            numbers: Vec::new(),
            targets: VecDeque::new(),
            amounts: Vec::new(),
            mana_steps: None,
            object_handles: VecDeque::new(),
            values: VecDeque::new(),
        }
    }

    /// Appends planned targets in resolution/slot order.
    #[must_use]
    pub fn with_targets(mut self, targets: impl IntoIterator<Item = TargetRef>) -> Self {
        self.targets.extend(targets);
        self
    }

    /// Sets planned mode ordinals.
    #[must_use]
    pub fn with_modes(mut self, ordinals: impl IntoIterator<Item = u32>) -> Self {
        self.mode_ordinals.extend(ordinals);
        self
    }

    /// Sets planned `X`/numeric variable values.
    #[must_use]
    pub fn with_numbers(mut self, numbers: impl IntoIterator<Item = i32>) -> Self {
        self.numbers.extend(numbers);
        self
    }
}

/// Reusable adapter-side cache streaming planned CR 601.2 sub-prompt answers
/// without re-running tree search and tracking `Cancel`-blacklisted root
/// choices (`design/protocol.md` §3.2).
#[derive(Clone, Debug, Default)]
pub struct CastPlanCache {
    active: Option<CastPlan>,
    blacklisted: BTreeMap<u64, BTreeSet<ChoiceId>>,
}

impl CastPlanCache {
    /// Creates an empty cache.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Stores a newly planned cast trajectory.
    pub fn store_plan(&mut self, plan: CastPlan) {
        self.active = Some(plan);
    }

    /// Clears the active cast plan without modifying the blacklist.
    pub fn clear_plan(&mut self) {
        self.active = None;
    }

    /// Returns the currently active cast plan, if any.
    #[must_use]
    pub const fn active_plan(&self) -> Option<&CastPlan> {
        self.active.as_ref()
    }

    /// Records a root `ChoiceId` as unplayable/blacklisted for `priority_decision_seq`.
    pub fn blacklist_choice(&mut self, priority_decision_seq: u64, choice_id: ChoiceId) {
        self.blacklisted
            .entry(priority_decision_seq)
            .or_default()
            .insert(choice_id);
    }

    /// Returns `true` if `choice_id` was previously canceled/blacklisted at
    /// `priority_decision_seq` (or any earlier seq still retained for that root).
    #[must_use]
    pub fn is_blacklisted(&self, priority_decision_seq: u64, choice_id: &ChoiceId) -> bool {
        self.blacklisted
            .get(&priority_decision_seq)
            .is_some_and(|set| set.contains(choice_id))
    }

    /// Returns all blacklisted choices recorded for `priority_decision_seq`.
    #[must_use]
    pub fn blacklisted_for_seq(&self, priority_decision_seq: u64) -> Option<&BTreeSet<ChoiceId>> {
        self.blacklisted.get(&priority_decision_seq)
    }

    /// Removes blacklist entries older than `min_decision_seq`.
    pub fn prune_blacklist_before(&mut self, min_decision_seq: u64) {
        self.blacklisted.retain(|&seq, _| seq >= min_decision_seq);
    }

    /// Attempts to answer `prompt` from the active [`CastPlan`] while an
    /// uncommitted CR 601.2 `in_flight` announcement is active.
    ///
    /// - If `prompt.cancel_only && prompt.can_cancel`, blacklists the active
    ///   plan's `root_choice_id`, clears the plan, and returns
    ///   `Some(DecisionAnswer::Cancel)`.
    /// - If `in_flight.is_none()` and `prompt.purpose == DecisionPurpose::Priority`,
    ///   clears any completed/stale plan and returns `None`.
    /// - If a planned target/mode cannot be matched and `prompt.can_cancel`,
    ///   blacklists the root choice and returns `Some(DecisionAnswer::Cancel)`.
    pub fn try_answer(
        &mut self,
        prompt: &DecisionPrompt,
        in_flight: Option<&InFlightAnnouncement>,
    ) -> Option<DecisionAnswer> {
        if prompt.cancel_only && prompt.can_cancel {
            self.blacklist_active_and_clear();
            return Some(DecisionAnswer::Cancel {
                interaction_id: prompt.interaction_id.clone(),
            });
        }

        if in_flight.is_none() && prompt.purpose == DecisionPurpose::Priority {
            self.active = None;
            return None;
        }

        in_flight?;
        let plan = self.active.as_mut()?;

        let matched = match &prompt.spec {
            PromptSpec::SelectModes {
                modes,
                min_total,
                max_total,
                budget: _,
            } => {
                let mut picks = Vec::new();
                for &ordinal in &plan.mode_ordinals {
                    if let Some(mode) = modes.iter().find(|m| m.ordinal == ordinal) {
                        picks.push(mode.choice_id.clone());
                    }
                }
                let picked = u32::try_from(picks.len()).unwrap_or(u32::MAX);
                (picked >= *min_total && picked <= *max_total)
                    .then_some(AnswerSpec::Modes { picks })
            }
            PromptSpec::ChooseNumber { variables } => {
                if plan.numbers.len() < variables.len() {
                    None
                } else {
                    let values: Vec<i32> = variables
                        .iter()
                        .enumerate()
                        .map(|(idx, spec)| plan.numbers[idx].clamp(spec.min, spec.max))
                        .collect();
                    Some(AnswerSpec::Numbers { values })
                }
            }
            PromptSpec::SelectTargets {
                slots,
                relations: _,
            } => {
                let mut slot_picks = Vec::with_capacity(slots.len());
                let mut all_satisfied = true;
                for slot in slots {
                    let mut picks = Vec::new();
                    let want = usize::try_from(slot.min).unwrap_or(usize::MAX);
                    let cap = usize::try_from(slot.max).unwrap_or(usize::MAX);
                    while picks.len() < cap {
                        let Some(&planned_target) = plan.targets.front() else {
                            break;
                        };
                        if let Some(candidate) =
                            slot.candidates.iter().find(|c| c.target == planned_target)
                        {
                            picks.push(candidate.choice_id.clone());
                            plan.targets.pop_front();
                            if picks.len() >= want && want > 0 {
                                break;
                            }
                        } else {
                            break;
                        }
                    }
                    if picks.len() < want {
                        all_satisfied = false;
                        break;
                    }
                    slot_picks.push(TargetSlotPick {
                        slot_id: slot.slot_id,
                        picks,
                    });
                }
                all_satisfied.then_some(AnswerSpec::Targets { slots: slot_picks })
            }
            PromptSpec::AssignAmounts {
                purpose: _,
                receivers,
                min_total,
                max_total,
            } => {
                let mut assignments = Vec::with_capacity(receivers.len());
                let mut total: u32 = 0;
                for receiver in receivers {
                    let planned = plan
                        .amounts
                        .iter()
                        .find(|(target, _)| *target == receiver.target)
                        .map_or(receiver.min, |(_, amt)| {
                            (*amt).clamp(receiver.min, receiver.max)
                        });
                    total = total.saturating_add(planned);
                    assignments.push(AmountAssignment {
                        choice_id: receiver.choice_id.clone(),
                        amount: planned,
                    });
                }
                (total >= *min_total && total <= *max_total)
                    .then_some(AnswerSpec::Amounts { assignments })
            }
            PromptSpec::PayMana {
                can_confirm_auto,
                cost_remaining: _,
                suggested_plan: _,
                sources: _,
                pool_units: _,
                pip_options: _,
            } => {
                if let Some(steps) = plan.mana_steps.clone() {
                    Some(AnswerSpec::Mana(ManaAnswer::ActivateSources { steps }))
                } else if *can_confirm_auto {
                    Some(AnswerSpec::Mana(ManaAnswer::ConfirmAuto))
                } else {
                    None
                }
            }
            PromptSpec::SelectObjects {
                candidates,
                constraint,
                fail_to_find_allowed: _,
            } => {
                let (min_pick, max_pick) = match constraint {
                    magic_table_proto::SelectionConstraint::Count { min, max } => (*min, *max),
                    magic_table_proto::SelectionConstraint::Aggregate { .. }
                    | magic_table_proto::SelectionConstraint::EngineValidated { .. } => {
                        return None;
                    }
                };
                let mut choice_ids = Vec::new();
                while u32::try_from(choice_ids.len()).unwrap_or(u32::MAX) < max_pick {
                    let Some(&next_handle) = plan.object_handles.front() else {
                        break;
                    };
                    if let Some(cand) = candidates.iter().find(|c| c.handle == Some(next_handle)) {
                        choice_ids.push(cand.choice_id.clone());
                        plan.object_handles.pop_front();
                        if u32::try_from(choice_ids.len()).unwrap_or(u32::MAX) >= min_pick
                            && min_pick > 0
                        {
                            break;
                        }
                    } else {
                        break;
                    }
                }
                let picked = u32::try_from(choice_ids.len()).unwrap_or(u32::MAX);
                (picked >= min_pick && picked <= max_pick)
                    .then_some(AnswerSpec::Objects { choice_ids })
            }
            PromptSpec::ChooseValue {
                domain: _,
                options,
                allow_arbitrary_in_domain,
            } => {
                let wanted = plan.values.pop_front()?;
                if let Some(opt) = options
                    .iter()
                    .find(|opt| opt.value.eq_ignore_ascii_case(&wanted))
                {
                    Some(AnswerSpec::Value {
                        choice: ValuePick::ChoiceId {
                            choice_id: opt.choice_id.clone(),
                        },
                    })
                } else if *allow_arbitrary_in_domain {
                    Some(AnswerSpec::Value {
                        choice: ValuePick::Text { value: wanted },
                    })
                } else {
                    None
                }
            }
            PromptSpec::SelectAction { .. }
            | PromptSpec::ArrangeCards { .. }
            | PromptSpec::OrderObjects { .. }
            | PromptSpec::DeclareAttackers { .. }
            | PromptSpec::DeclareBlockers { .. }
            | PromptSpec::AssignCombatDamage { .. }
            | PromptSpec::MatchControl { .. } => None,
        };

        if let Some(payload) = matched {
            return Some(DecisionAnswer::Submit {
                interaction_id: prompt.interaction_id.clone(),
                payload,
            });
        }

        if prompt.can_cancel {
            self.blacklist_active_and_clear();
            return Some(DecisionAnswer::Cancel {
                interaction_id: prompt.interaction_id.clone(),
            });
        }

        None
    }

    fn blacklist_active_and_clear(&mut self) {
        if let Some(plan) = self.active.take() {
            self.blacklist_choice(plan.root_decision_seq, plan.root_choice_id);
        }
    }
}

#[cfg(test)]
mod tests {
    use magic_table_proto::{InteractionId, PromptSlotKind, SeatId, TargetOption, TargetSlotSpec};

    use super::*;

    #[test]
    fn streams_staged_targets_and_blacklists_on_cancel_only() {
        let mut cache = CastPlanCache::new();
        let target_player = TargetRef::Player { seat: SeatId(1) };
        cache.store_plan(
            CastPlan::new(10, ChoiceId("c_cast_bolt".to_owned())).with_targets([target_player]),
        );

        let in_flight = InFlightAnnouncement {
            announcement_id: "if_1".to_owned(),
            source_handle: None,
            card: None,
            cast_method: None,
        };
        let target_prompt = DecisionPrompt {
            decision_seq: 11,
            interaction_id: InteractionId("int_11".to_owned()),
            affected_seat: SeatId(0),
            controller_seat: SeatId(0),
            slot_kind: PromptSlotKind::Normal,
            purpose: DecisionPurpose::AnnounceTargets,
            source_handle: None,
            source_card: None,
            can_cancel: true,
            cancel_only: false,
            spec: PromptSpec::SelectTargets {
                slots: vec![TargetSlotSpec {
                    slot_id: 0,
                    intent: None,
                    min: 1,
                    max: 1,
                    candidates: vec![
                        TargetOption {
                            choice_id: ChoiceId("t_0".to_owned()),
                            target: TargetRef::Player { seat: SeatId(0) },
                        },
                        TargetOption {
                            choice_id: ChoiceId("t_1".to_owned()),
                            target: target_player,
                        },
                    ],
                }],
                relations: Vec::new(),
            },
            extensions: BTreeMap::new(),
        };

        let answer = cache
            .try_answer(&target_prompt, Some(&in_flight))
            .expect("cached target answer");
        assert_eq!(
            answer,
            DecisionAnswer::Submit {
                interaction_id: InteractionId("int_11".to_owned()),
                payload: AnswerSpec::Targets {
                    slots: vec![TargetSlotPick {
                        slot_id: 0,
                        picks: vec![ChoiceId("t_1".to_owned())],
                    }],
                },
            }
        );

        // Next staged step hits cancel_only -> must emit Cancel and blacklist root choice!
        let mut cancel_prompt = target_prompt;
        cancel_prompt.decision_seq = 12;
        cancel_prompt.interaction_id = InteractionId("int_12".to_owned());
        cancel_prompt.cancel_only = true;

        let cancel_answer = cache
            .try_answer(&cancel_prompt, Some(&in_flight))
            .expect("cancel answer");
        assert_eq!(
            cancel_answer,
            DecisionAnswer::Cancel {
                interaction_id: InteractionId("int_12".to_owned()),
            }
        );
        assert!(cache.is_blacklisted(10, &ChoiceId("c_cast_bolt".to_owned())));
        assert!(cache.active_plan().is_none());
    }
}
