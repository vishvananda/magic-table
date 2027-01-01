#![forbid(clippy::wildcard_enum_match_arm)]

//! Local match supervisor (`table-runner`), deterministic seeding, chess clock,
//! archival NDJSON hash-chain recorder, subprocess/in-process Host & Bot
//! drivers, and deterministic `MockHost` for `magic-table/v1`.

pub mod archive;
pub mod bo3;
pub mod bot;
pub mod clock;
pub mod error;
pub mod host;
pub mod mock_host;
pub mod runner;
pub mod seed;
pub mod tournament;

pub use archive::{
    ArchiveRecord, ArchiveVerificationSummary, ArchiveWriter, verify_archive_ndjson,
};
pub use bo3::{
    Bo3Config, Bo3Outcome, DeckPartitionAnswerPayload, DeckPartitionPromptPayload,
    LoopShortcutProposal, LoopShortcutReply, apply_deck_partition_answer,
    build_deck_partition_prompt, build_loop_shortcut_reply_prompt, run_best_of_three,
};
pub use bot::{BotDriver, InProcessBotDriver, SubprocessBotDriver};
pub use clock::{ChessClock, ClockTimeout};
pub use error::RunnerError;
pub use host::{HostDriver, HostEngine, InProcessHostDriver, SubprocessHostDriver};
pub use mock_host::{
    MockHost, sample_deck_blue_red, sample_deck_commander, sample_deck_mechanics_torture,
    sample_deck_red_aggro,
};
pub use runner::{MatchConfig, MatchOutcome, MatchRunner, SubprocessSpec};
pub use seed::{derive_bot_seed, derive_host_seed, splitmix64};
pub use tournament::{
    HostBotCellStats, NamedBotSpec, NamedHostSpec, TournamentConfig, TournamentReport,
    run_round_robin_tournament,
};
