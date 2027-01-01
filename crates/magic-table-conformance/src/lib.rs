#![forbid(clippy::wildcard_enum_match_arm)]

//! Automated Phase 2 conformance and anti-leak verification suite for
//! `magic-table/v1` Host adapters and Tier-1 snapshot hydrators
//! (`design/protocol.md` §5 Phase 2 & `design/spec.md` §6).
//!
//! Implements all 4 normative CI gates:
//! 1. **Hidden-Twin Permutation Invariance Fuzzer** ([`hidden_twin`])
//! 2. **CR 400.7 Lifecycle, Departed-Source LKI & Face-Down Peek Suite** ([`cr400_7`])
//! 3. **CR 601.2i Mid-Announcement Silence & `Cancel` Rollback Suite** ([`cr601_2i`])
//! 4. **Hydration Fidelity Gate (`R-OBS-1`)** ([`hydration`])

pub mod cr400_7;
pub mod cr601_2i;
pub mod error;
pub mod hidden_twin;
pub mod hydration;
pub mod report;

pub use cr400_7::{Cr4007Config, run_cr400_7_gate};
pub use cr601_2i::{Cr6012iConfig, run_cr601_2i_gate};
pub use error::ConformanceError;
pub use hidden_twin::{HiddenTwinConfig, run_hidden_twin_gate};
pub use hydration::{
    CanonicalSnapshotHydrator, HydrationDiff, StateHydrator, check_observation_fidelity,
    run_hydration_fidelity_gate,
};
pub use report::{ConformanceReport, GateResult, GateStatus};
