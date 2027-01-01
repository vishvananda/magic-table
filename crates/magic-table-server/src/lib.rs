#![forbid(clippy::wildcard_enum_match_arm)]

//! Online HTTP + WebSocket server (`table-server`) hosting a `magic-table/v1`
//! Host engine for remote bots and spectators (`design/protocol.md` §1.1 &
//! `design/spec.md` §4).

pub mod api;
pub mod config;
pub mod error;
pub mod replay;
pub mod server;
pub mod table;

pub use api::{
    CreateTableRequest, CreateTableResponse, HealthResponse, SeatCredential, TableInfoResponse,
};
pub use config::{HostBackend, ServerConfig};
pub use error::ServerError;
pub use replay::{BufferedBatch, ResumePlan, SeatCatchupBuffer};
pub use server::{RunningServer, TableServer};
