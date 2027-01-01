#![forbid(clippy::wildcard_enum_match_arm)]

//! Per-seat chess clock with Fischer increment, network grace, and retry
//! billing (`design/spec.md` §4.2).

use std::collections::BTreeMap;

use magic_table_proto::{ClockSnapshot, SeatId, TimeControl};

/// Reason a seat timed out on its chess clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClockTimeout {
    /// Single-decision wall-time limit (`max_decision_ms`) exceeded.
    DecisionCapExceeded {
        /// Billable elapsed milliseconds.
        billable_ms: u64,
        /// Configured single-decision cap.
        max_decision_ms: u64,
    },
    /// Total per-seat bank (`bank_ms`) exhausted.
    BankExhausted {
        /// Billable elapsed milliseconds.
        billable_ms: u64,
        /// Remaining bank prior to this decision.
        remaining_bank_ms: u64,
    },
}

/// Authoritative per-seat chess clock tracker.
///
/// Enforces `design/spec.md` §4.2:
/// - Host compute time is never charged.
/// - `network_grace_ms` is deducted before charging `bank_ms` or
///   `max_decision_ms`.
/// - Rejected retries charge elapsed time WITHOUT awarding `increment_ms`.
#[derive(Clone, Debug)]
pub struct ChessClock {
    control: TimeControl,
    remaining_ms: BTreeMap<SeatId, u64>,
}

impl ChessClock {
    /// Creates a new chess clock initialized with `control.bank_ms` for seats
    /// `0..num_seats`.
    #[must_use]
    pub fn new(control: TimeControl, num_seats: u8) -> Self {
        let mut remaining_ms = BTreeMap::new();
        for seat in 0..num_seats {
            remaining_ms.insert(SeatId(seat), control.bank_ms);
        }
        Self {
            control,
            remaining_ms,
        }
    }

    /// Returns the underlying [`TimeControl`].
    #[must_use]
    pub const fn control(&self) -> TimeControl {
        self.control
    }

    /// Returns the remaining bank in milliseconds for `seat`.
    #[must_use]
    pub fn remaining_bank_ms(&self, seat: SeatId) -> u64 {
        self.remaining_ms.get(&seat).copied().unwrap_or(0)
    }

    /// Returns the full map of remaining seat banks.
    #[must_use]
    pub const fn all_remaining_ms(&self) -> &BTreeMap<SeatId, u64> {
        &self.remaining_ms
    }

    /// Builds a [`ClockSnapshot`] for an outgoing `choose` message.
    #[must_use]
    pub fn snapshot(&self, seat: SeatId) -> ClockSnapshot {
        ClockSnapshot {
            remaining_bank_ms: self.remaining_bank_ms(seat),
            max_decision_ms: self.control.max_decision_ms,
        }
    }

    /// Charges `elapsed_ms` for a decision submitted by `seat`.
    ///
    /// Deducts `network_grace_ms` first. If `accepted == true`, awards
    /// `increment_ms` after verifying the seat did not flag. If `accepted == false`
    /// (illegal-action retry), charges time without awarding `increment_ms`.
    ///
    /// # Errors
    /// Returns [`ClockTimeout`] if the seat exceeded `max_decision_ms` or
    /// exhausted its remaining bank.
    pub fn charge_decision(
        &mut self,
        seat: SeatId,
        elapsed_ms: u64,
        accepted: bool,
    ) -> Result<ClockSnapshot, ClockTimeout> {
        let billable_ms = elapsed_ms.saturating_sub(self.control.network_grace_ms);
        if billable_ms > self.control.max_decision_ms {
            if let Some(bank) = self.remaining_ms.get_mut(&seat) {
                *bank = bank.saturating_sub(billable_ms);
            }
            return Err(ClockTimeout::DecisionCapExceeded {
                billable_ms,
                max_decision_ms: self.control.max_decision_ms,
            });
        }

        let current = self.remaining_bank_ms(seat);
        if billable_ms > current {
            self.remaining_ms.insert(seat, 0);
            return Err(ClockTimeout::BankExhausted {
                billable_ms,
                remaining_bank_ms: current,
            });
        }

        let mut next_bank = current - billable_ms;
        if accepted {
            next_bank = next_bank.saturating_add(self.control.increment_ms);
        }
        self.remaining_ms.insert(seat, next_bank);
        Ok(self.snapshot(seat))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_applies_network_grace_fischer_increment_and_retry_penalty() {
        let control = TimeControl {
            bank_ms: 1000,
            increment_ms: 100,
            max_decision_ms: 500,
            network_grace_ms: 50,
            reconnect_grace_ms: 0,
        };
        let mut clock = ChessClock::new(control, 2);

        // 200ms elapsed - 50ms grace = 150ms billed; accepted -> +100ms increment => 950ms
        let snap = clock
            .charge_decision(SeatId(0), 200, true)
            .expect("within budget");
        assert_eq!(snap.remaining_bank_ms, 950);

        // Retry: 250ms elapsed - 50ms grace = 200ms billed; rejected -> NO increment => 750ms
        let snap = clock
            .charge_decision(SeatId(0), 250, false)
            .expect("within budget");
        assert_eq!(snap.remaining_bank_ms, 750);

        // Single-decision cap: 600ms elapsed - 50ms grace = 550ms > 500ms => DecisionCapExceeded
        let err = clock
            .charge_decision(SeatId(0), 600, true)
            .expect_err("exceeds single-decision cap");
        assert_eq!(
            err,
            ClockTimeout::DecisionCapExceeded {
                billable_ms: 550,
                max_decision_ms: 500,
            }
        );
    }
}
