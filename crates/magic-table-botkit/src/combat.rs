#![forbid(clippy::wildcard_enum_match_arm)]

//! Local combat factorizer converting batch `DeclareAttackers` and
//! `DeclareBlockers` prompts into sequential single-creature picks in zero
//! extra IPC round-trips (`design/spec.md` §1.2).

use std::collections::BTreeMap;

use magic_table_proto::decision::{AttackPick, BlockPick};
use magic_table_proto::{
    AnswerSpec, AttackTargetOption, AttackTargetRef, AttackerConstraint, AttackerSpec, BlockerSpec,
    ObjHandle,
};

use crate::error::BotkitError;

/// Single-attacker sequential step exposed by [`SequentialCombatFactorizer`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttackerStep {
    /// Eligible attacking creature handle.
    pub attacker: ObjHandle,
    /// Legal targets for this attacker.
    pub targets: Vec<AttackTargetOption>,
    /// True if this creature must attack if able.
    pub must_attack: bool,
}

/// Single-blocker sequential step exposed by [`SequentialCombatFactorizer`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockerStep {
    /// Eligible blocking creature handle.
    pub blocker: ObjHandle,
    /// Legal attackers this blocker may still block (respecting `max_blockers`).
    pub valid_attackers: Vec<ObjHandle>,
    /// Maximum attackers this blocker may block simultaneously.
    pub max_attackers: u32,
    /// True if this creature must block if able.
    pub must_block: bool,
    /// Relevant attacker constraints (e.g., Menace `min_blockers_if_blocked == 2`).
    pub attacker_constraints: Vec<AttackerConstraint>,
}

/// Stateful sequential factorizer for `PromptSpec::DeclareAttackers`.
#[derive(Clone, Debug)]
pub struct AttackFactorizerState {
    specs: Vec<AttackerSpec>,
    cursor: usize,
    picks: Vec<AttackPick>,
}

impl AttackFactorizerState {
    /// Initializes sequential attacker factorization from batch `specs`.
    #[must_use]
    pub fn new(specs: Vec<AttackerSpec>) -> Self {
        Self {
            specs,
            cursor: 0,
            picks: Vec::new(),
        }
    }

    /// Returns the next attacker step, or `None` once all attackers have been decided.
    #[must_use]
    pub fn next_step(&self) -> Option<AttackerStep> {
        let spec = self.specs.get(self.cursor)?;
        Some(AttackerStep {
            attacker: spec.attacker,
            targets: spec.targets.clone(),
            must_attack: spec.must_attack,
        })
    }

    /// Records the pick for the current attacker (`None` = does not attack).
    ///
    /// # Errors
    /// Returns [`BotkitError::InvalidCombatSelection`] if no step remains, a
    /// `must_attack` creature is left home, or the chosen target is illegal.
    pub fn submit_pick(&mut self, target: Option<AttackTargetRef>) -> Result<(), BotkitError> {
        let spec = self.specs.get(self.cursor).ok_or_else(|| {
            BotkitError::InvalidCombatSelection("no attacker step remaining".to_owned())
        })?;
        match target {
            None => {
                if spec.must_attack && !spec.targets.is_empty() {
                    return Err(BotkitError::InvalidCombatSelection(format!(
                        "attacker {} must attack if able",
                        spec.attacker
                    )));
                }
            }
            Some(chosen) => {
                let Some(opt) = spec.targets.iter().find(|t| t.target == chosen) else {
                    return Err(BotkitError::InvalidCombatSelection(format!(
                        "illegal attack target {chosen:?} for {}",
                        spec.attacker
                    )));
                };
                let has_required_target = spec.targets.iter().any(|t| t.must_attack_target);
                if has_required_target && !opt.must_attack_target {
                    return Err(BotkitError::InvalidCombatSelection(format!(
                        "attacker {} must attack a required target",
                        spec.attacker
                    )));
                }
                self.picks.push(AttackPick {
                    attacker: spec.attacker,
                    target: chosen,
                });
            }
        }
        self.cursor += 1;
        Ok(())
    }

    /// Consumes the completed state and produces [`AnswerSpec::Attackers`].
    ///
    /// # Errors
    /// Returns [`BotkitError::InvalidCombatSelection`] if undecided attackers remain.
    pub fn finish(self) -> Result<AnswerSpec, BotkitError> {
        if self.cursor < self.specs.len() {
            return Err(BotkitError::InvalidCombatSelection(
                "cannot finish attacker factorization with undecided attackers remaining"
                    .to_owned(),
            ));
        }
        Ok(AnswerSpec::Attackers {
            attacks: self.picks,
            bands: Vec::new(),
        })
    }
}

/// Stateful sequential factorizer for `PromptSpec::DeclareBlockers`.
#[derive(Clone, Debug)]
pub struct BlockFactorizerState {
    specs: Vec<BlockerSpec>,
    constraints: Vec<AttackerConstraint>,
    cursor: usize,
    picks: Vec<BlockPick>,
    counts_by_attacker: BTreeMap<ObjHandle, u32>,
}

impl BlockFactorizerState {
    /// Initializes sequential blocker factorization from batch specs and constraints.
    #[must_use]
    pub fn new(specs: Vec<BlockerSpec>, constraints: Vec<AttackerConstraint>) -> Self {
        Self {
            specs,
            constraints,
            cursor: 0,
            picks: Vec::new(),
            counts_by_attacker: BTreeMap::new(),
        }
    }

    /// Current assigned blocker counts per attacker.
    #[must_use]
    pub const fn blocker_counts(&self) -> &BTreeMap<ObjHandle, u32> {
        &self.counts_by_attacker
    }

    /// Returns the next blocker step with `max_blockers`-saturated attackers filtered out.
    #[must_use]
    pub fn next_step(&self) -> Option<BlockerStep> {
        let spec = self.specs.get(self.cursor)?;
        let valid_attackers: Vec<ObjHandle> = spec
            .valid_attackers
            .iter()
            .copied()
            .filter(|attacker| {
                let current = self.counts_by_attacker.get(attacker).copied().unwrap_or(0);
                let max_allowed = self
                    .constraints
                    .iter()
                    .find(|c| c.attacker == *attacker)
                    .and_then(|c| c.max_blockers);
                max_allowed.is_none_or(|cap| current < cap)
            })
            .collect();
        let attacker_constraints = self
            .constraints
            .iter()
            .copied()
            .filter(|c| valid_attackers.contains(&c.attacker))
            .collect();
        Some(BlockerStep {
            blocker: spec.blocker,
            valid_attackers,
            max_attackers: spec.max_attackers,
            must_block: spec.must_block,
            attacker_constraints,
        })
    }

    /// Records the attackers blocked by the current blocker (empty = does not block).
    ///
    /// # Errors
    /// Returns [`BotkitError::InvalidCombatSelection`] if the selection violates
    /// `max_attackers`, `valid_attackers`, `max_blockers`, or `must_block`.
    pub fn submit_pick(&mut self, attackers: Vec<ObjHandle>) -> Result<(), BotkitError> {
        let spec = self.specs.get(self.cursor).ok_or_else(|| {
            BotkitError::InvalidCombatSelection("no blocker step remaining".to_owned())
        })?;
        let max_att = usize::try_from(spec.max_attackers).unwrap_or(usize::MAX);
        if attackers.len() > max_att {
            return Err(BotkitError::InvalidCombatSelection(format!(
                "blocker {} selected {} attackers (max {})",
                spec.blocker,
                attackers.len(),
                spec.max_attackers
            )));
        }
        if attackers.is_empty() && spec.must_block && !spec.valid_attackers.is_empty() {
            return Err(BotkitError::InvalidCombatSelection(format!(
                "blocker {} must block if able",
                spec.blocker
            )));
        }
        for &attacker in &attackers {
            if !spec.valid_attackers.contains(&attacker) {
                return Err(BotkitError::InvalidCombatSelection(format!(
                    "blocker {} cannot legally block {}",
                    spec.blocker, attacker
                )));
            }
            let current = self.counts_by_attacker.get(&attacker).copied().unwrap_or(0);
            if let Some(cap) = self
                .constraints
                .iter()
                .find(|c| c.attacker == attacker)
                .and_then(|c| c.max_blockers)
                && current >= cap
            {
                return Err(BotkitError::InvalidCombatSelection(format!(
                    "attacker {attacker} already reached max_blockers={cap}"
                )));
            }
        }
        if !attackers.is_empty() {
            for &attacker in &attackers {
                *self.counts_by_attacker.entry(attacker).or_insert(0) += 1;
            }
            self.picks.push(BlockPick {
                blocker: spec.blocker,
                attackers,
            });
        }
        self.cursor += 1;
        Ok(())
    }

    /// Removes blocks against attackers that failed `min_blockers_if_blocked`
    /// (such as a single blocker assigned to a Menace attacker) so greedy
    /// sequential policies always produce a rules-legal batch.
    pub fn repair_min_blockers(&mut self) {
        let under_blocked: Vec<ObjHandle> = self
            .constraints
            .iter()
            .filter_map(|constraint| {
                let count = self
                    .counts_by_attacker
                    .get(&constraint.attacker)
                    .copied()
                    .unwrap_or(0);
                (count > 0 && count < constraint.min_blockers_if_blocked)
                    .then_some(constraint.attacker)
            })
            .collect();
        if under_blocked.is_empty() {
            return;
        }
        for pick in &mut self.picks {
            pick.attackers.retain(|att| !under_blocked.contains(att));
        }
        self.picks.retain(|pick| !pick.attackers.is_empty());
        for att in under_blocked {
            self.counts_by_attacker.remove(&att);
        }
    }

    /// Validates all attacker `min_blockers_if_blocked` constraints and
    /// produces [`AnswerSpec::Blockers`].
    ///
    /// # Errors
    /// Returns [`BotkitError::InvalidCombatSelection`] if undecided blockers
    /// remain or any blocked attacker fails `min_blockers_if_blocked`.
    pub fn finish(self) -> Result<AnswerSpec, BotkitError> {
        if self.cursor < self.specs.len() {
            return Err(BotkitError::InvalidCombatSelection(
                "cannot finish blocker factorization with undecided blockers remaining".to_owned(),
            ));
        }
        for constraint in &self.constraints {
            let count = self
                .counts_by_attacker
                .get(&constraint.attacker)
                .copied()
                .unwrap_or(0);
            if count > 0 && count < constraint.min_blockers_if_blocked {
                return Err(BotkitError::InvalidCombatSelection(format!(
                    "attacker {} requires at least {} blockers if blocked (got {count})",
                    constraint.attacker, constraint.min_blockers_if_blocked
                )));
            }
        }
        Ok(AnswerSpec::Blockers { blocks: self.picks })
    }
}

/// Stateless helper namespace for driving batch combat prompts sequentially.
pub struct SequentialCombatFactorizer;

impl SequentialCombatFactorizer {
    /// Drives `DeclareAttackers` sequentially via `pick_fn` and returns an
    /// atomic [`AnswerSpec::Attackers`].
    ///
    /// # Errors
    /// Returns [`BotkitError::InvalidCombatSelection`] if `pick_fn` emits an
    /// illegal attack.
    pub fn factor_attackers<F>(
        attackers: &[AttackerSpec],
        mut pick_fn: F,
    ) -> Result<AnswerSpec, BotkitError>
    where
        F: FnMut(&AttackerStep) -> Option<AttackTargetRef>,
    {
        let mut state = AttackFactorizerState::new(attackers.to_vec());
        while let Some(step) = state.next_step() {
            let chosen = pick_fn(&step);
            state.submit_pick(chosen)?;
        }
        state.finish()
    }

    /// Drives `DeclareBlockers` sequentially via `pick_fn`. If
    /// `repair_underblocked` is `true`, any attacker left under its
    /// `min_blockers_if_blocked` threshold (e.g., Menace) has its lone blocker
    /// stripped before assembling [`AnswerSpec::Blockers`].
    ///
    /// # Errors
    /// Returns [`BotkitError::InvalidCombatSelection`] if `pick_fn` emits an
    /// illegal block or violates `min_blockers_if_blocked` when
    /// `repair_underblocked` is `false`.
    pub fn factor_blockers<F>(
        blockers: &[BlockerSpec],
        constraints: &[AttackerConstraint],
        repair_underblocked: bool,
        mut pick_fn: F,
    ) -> Result<AnswerSpec, BotkitError>
    where
        F: FnMut(&BlockerStep, &BTreeMap<ObjHandle, u32>) -> Vec<ObjHandle>,
    {
        let mut state = BlockFactorizerState::new(blockers.to_vec(), constraints.to_vec());
        while let Some(step) = state.next_step() {
            let chosen = pick_fn(&step, state.blocker_counts());
            state.submit_pick(chosen)?;
        }
        if repair_underblocked {
            state.repair_min_blockers();
        }
        state.finish()
    }
}

#[cfg(test)]
mod tests {
    use magic_table_proto::SeatId;

    use super::*;

    #[test]
    fn factors_attackers_and_enforces_must_attack() {
        let a1 = ObjHandle::from_raw(1);
        let a2 = ObjHandle::from_raw(2);
        let defender = AttackTargetRef::Player { seat: SeatId(1) };
        let specs = vec![
            AttackerSpec {
                attacker: a1,
                targets: vec![AttackTargetOption {
                    target: defender,
                    must_attack_target: false,
                }],
                must_attack: true,
                has_banding: false,
            },
            AttackerSpec {
                attacker: a2,
                targets: vec![AttackTargetOption {
                    target: defender,
                    must_attack_target: false,
                }],
                must_attack: false,
                has_banding: false,
            },
        ];

        let ans = SequentialCombatFactorizer::factor_attackers(&specs, |step| {
            step.must_attack.then_some(step.targets[0].target)
        })
        .expect("valid attack batch");
        assert_eq!(
            ans,
            AnswerSpec::Attackers {
                attacks: vec![AttackPick {
                    attacker: a1,
                    target: defender,
                }],
                bands: Vec::new(),
            }
        );

        let err = SequentialCombatFactorizer::factor_attackers(&specs, |_| None)
            .expect_err("skipping must_attack must fail");
        assert!(matches!(err, BotkitError::InvalidCombatSelection(_)));
    }

    #[test]
    fn factors_blockers_and_handles_menace_repair_and_rejection() {
        let menace_attacker = ObjHandle::from_raw(10);
        let b1 = ObjHandle::from_raw(20);
        let b2 = ObjHandle::from_raw(21);
        let specs = vec![
            BlockerSpec {
                blocker: b1,
                valid_attackers: vec![menace_attacker],
                max_attackers: 1,
                must_block: false,
            },
            BlockerSpec {
                blocker: b2,
                valid_attackers: vec![menace_attacker],
                max_attackers: 1,
                must_block: false,
            },
        ];
        let constraints = vec![AttackerConstraint {
            attacker: menace_attacker,
            min_blockers_if_blocked: 2,
            max_blockers: None,
        }];

        // Only b1 blocks -> strict mode fails, repair mode strips lone blocker.
        let strict_err =
            SequentialCombatFactorizer::factor_blockers(&specs, &constraints, false, |step, _| {
                if step.blocker == b1 {
                    vec![menace_attacker]
                } else {
                    Vec::new()
                }
            })
            .expect_err("lone blocker against menace fails strict check");
        assert!(matches!(strict_err, BotkitError::InvalidCombatSelection(_)));

        let repaired =
            SequentialCombatFactorizer::factor_blockers(&specs, &constraints, true, |step, _| {
                if step.blocker == b1 {
                    vec![menace_attacker]
                } else {
                    Vec::new()
                }
            })
            .expect("repaired batch succeeds");
        assert_eq!(repaired, AnswerSpec::Blockers { blocks: Vec::new() });

        // Both b1 and b2 block -> satisfies Menace cleanly!
        let double_block =
            SequentialCombatFactorizer::factor_blockers(&specs, &constraints, false, |_, _| {
                vec![menace_attacker]
            })
            .expect("double block satisfies menace");
        assert_eq!(
            double_block,
            AnswerSpec::Blockers {
                blocks: vec![
                    BlockPick {
                        blocker: b1,
                        attackers: vec![menace_attacker],
                    },
                    BlockPick {
                        blocker: b2,
                        attackers: vec![menace_attacker],
                    },
                ],
            }
        );
    }
}
