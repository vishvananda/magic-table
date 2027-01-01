#![forbid(clippy::wildcard_enum_match_arm)]

//! Server configuration and Host backend factory (`Subprocess` or `InProcess`).

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use magic_table_runner::{
    HostDriver, InProcessHostDriver, MockHost, RunnerError, SubprocessHostDriver, SubprocessSpec,
};
use magic_table_transport::DEFAULT_WS_PING_INTERVAL;

/// Factory creating a fresh isolated [`HostDriver`] instance per table.
#[derive(Clone)]
pub enum HostBackend {
    /// Spawns a dedicated Host engine child subprocess over stdio NDJSON per table.
    Subprocess(SubprocessSpec),
    /// Constructs an in-process [`HostDriver`] per table (e.g., `MockHost`).
    InProcess(Arc<dyn Fn() -> Box<dyn HostDriver> + Send + Sync>),
}

impl std::fmt::Debug for HostBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Subprocess(spec) => f.debug_tuple("Subprocess").field(spec).finish(),
            Self::InProcess(_) => f.write_str("InProcess(<factory>)"),
        }
    }
}

impl HostBackend {
    /// Constructs an in-process backend backed by [`MockHost`].
    #[must_use]
    pub fn mock_host() -> Self {
        Self::InProcess(Arc::new(|| {
            Box::new(InProcessHostDriver::new(MockHost::new()))
        }))
    }

    /// Instantiates one isolated [`HostDriver`] for a table or startup probe.
    ///
    /// # Errors
    /// Returns [`RunnerError`] if spawning a subprocess Host fails.
    pub fn create_host(&self) -> Result<Box<dyn HostDriver>, RunnerError> {
        match self {
            Self::Subprocess(spec) => Ok(Box::new(SubprocessHostDriver::spawn(
                &spec.program,
                &spec.args,
            )?)),
            Self::InProcess(factory) => Ok(factory()),
        }
    }
}

/// Configuration for [`crate::TableServer`].
#[derive(Clone, Debug)]
pub struct ServerConfig {
    /// Socket address to bind (`127.0.0.1:0` for ephemeral test ports).
    pub bind_addr: SocketAddr,
    /// Maximum concurrent synchronous Host steps on the blocking worker pool (`design/spec.md` §4.1).
    pub max_concurrent_host_steps: usize,
    /// Periodic WebSocket `Ping` heartbeat interval (`design/spec.md` §4.3).
    pub ws_ping_interval: Duration,
    /// Bounded per-spectator outbound queue capacity (`design/spec.md` §4.3; default `32`).
    pub spectator_queue_cap: usize,
    /// Maximum redacted events retained per seat in the reconnect catchup ring (`design/spec.md` §3.1).
    pub catchup_max_events: usize,
    /// Maximum estimated serialized bytes retained per seat in the reconnect catchup ring (`design/spec.md` §3.1).
    pub catchup_max_bytes: usize,
    /// Maximum illegal-action retries per decision before forfeit (default `2`).
    pub max_retries_per_decision: u8,
    /// Host engine backend factory.
    pub host_backend: HostBackend,
}

impl ServerConfig {
    /// Creates a server configuration with `design/spec.md` normative defaults.
    #[must_use]
    pub fn new(bind_addr: SocketAddr, host_backend: HostBackend) -> Self {
        Self {
            bind_addr,
            max_concurrent_host_steps: 4,
            ws_ping_interval: DEFAULT_WS_PING_INTERVAL,
            spectator_queue_cap: 32,
            catchup_max_events: 4_096,
            catchup_max_bytes: 4 * 1024 * 1024,
            max_retries_per_decision: 2,
            host_backend,
        }
    }

    /// Convenience config binding an ephemeral localhost port with [`MockHost`].
    #[must_use]
    pub fn localhost_mock() -> Self {
        Self::new(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            HostBackend::mock_host(),
        )
    }
}
