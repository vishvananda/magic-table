#![forbid(clippy::wildcard_enum_match_arm)]

//! Reusable guest-bot toolkit for `magic-table/v1` (`design/protocol.md` §5):
//! - [`BeliefTracker`]: hash-chained `StreamCursor` verifier and redacted
//!   event consumer maintaining opponent revealed hands, library pins/intervals,
//!   hidden draw lineage, and `TurnHistoryFacts`.
//! - [`CastPlanCache`]: multi-step CR 601.2 staged-prompt plan matcher and
//!   `Cancel` blacklist helper.
//! - [`SequentialCombatFactorizer`]: converts atomic batch `DeclareAttackers`
//!   and `DeclareBlockers` prompts into sequential single-creature picks.
//! - [`BotClient`], [`BotHandler`], and [`FirstLegalBot`]: unified runner
//!   executing identically over local stdio NDJSON (`--stdio`) or remote
//!   WebSocket (`--connect ws://... --token ...`), including `StreamCursor`
//!   reconnect via `resume_table`.

pub mod belief;
pub mod cast_plan;
pub mod client;
pub mod combat;
pub mod error;
pub mod posterior;

pub use belief::{BeliefError, BeliefTracker, HiddenDrawRecord, SeatBelief};
pub use cast_plan::{CastPlan, CastPlanCache};
pub use client::{
    BotClient, BotHandler, ChooseContext, FirstLegalBot, GameOverInfo, GameStartInfo,
    RejectedContext, RemoteJoinConfig,
};
pub use combat::{
    AttackFactorizerState, AttackerStep, BlockFactorizerState, BlockerStep,
    SequentialCombatFactorizer,
};
pub use error::BotkitError;
pub use posterior::{DeckPosterior, DeckPrior, hypergeometric_at_least_one};
