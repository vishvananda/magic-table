#![forbid(clippy::wildcard_enum_match_arm)]

//! Structured conformance report types shared across all 4 CI gates.

use serde::{Deserialize, Serialize};

/// Pass/skip/fail outcome of a single conformance gate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GateStatus {
    /// Gate passed all checks.
    Passed,
    /// Gate completed without violations, though an optional fixture mechanic did not trigger.
    PassedPartial,
    /// Gate detected one or more protocol/redaction violations.
    Failed,
}

/// Detailed result of running one conformance gate.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GateResult {
    /// Canonical gate name.
    pub gate_name: String,
    /// Pass/fail status.
    pub status: GateStatus,
    /// Number of assertions / permutations / steps checked.
    pub checks_executed: usize,
    /// Human-readable summary line.
    pub summary: String,
    /// Non-empty when `status == GateStatus::Failed`.
    pub violations: Vec<String>,
}

impl GateResult {
    /// Returns `true` iff this gate did not fail.
    #[must_use]
    pub const fn passed(&self) -> bool {
        !matches!(self.status, GateStatus::Failed)
    }
}

/// Aggregated report across all conformance gates run against a Host adapter.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConformanceReport {
    /// Target engine name announced in `hello_host_ack`.
    pub engine_name: String,
    /// Individual gate results.
    pub gates: Vec<GateResult>,
}

impl ConformanceReport {
    /// Returns `true` iff every gate passed.
    #[must_use]
    pub fn all_passed(&self) -> bool {
        self.gates.iter().all(GateResult::passed)
    }
}
