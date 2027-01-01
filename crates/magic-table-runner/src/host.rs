#![forbid(clippy::wildcard_enum_match_arm)]

//! Host engine trait and subprocess / in-process [`HostDriver`] implementations.

use std::io::{BufReader, BufWriter};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use magic_table_proto::{HostToRunnerMessage, RunnerToHostMessage};
use magic_table_transport::{FrameLimits, StdioNdjsonTransport, SyncTransport};

use crate::error::RunnerError;

/// Synchronous trait implemented by any in-process authoritative Host engine
/// (such as [`crate::MockHost`]).
pub trait HostEngine: Send {
    /// Handles one [`RunnerToHostMessage`] and produces its authoritative
    /// [`HostToRunnerMessage`] reply.
    fn handle(&mut self, msg: RunnerToHostMessage) -> HostToRunnerMessage;
}

/// Abstract Host transport/driver used by [`crate::MatchRunner`] and
/// `magic-table-server`.
pub trait HostDriver: Send {
    /// Sends one [`RunnerToHostMessage`] and waits for the authoritative
    /// [`HostToRunnerMessage`] reply.
    ///
    /// # Errors
    /// Returns [`RunnerError`] on transport or subprocess errors.
    fn request(&mut self, msg: RunnerToHostMessage) -> Result<HostToRunnerMessage, RunnerError>;
}

/// Runs any [`HostEngine`] directly in-process with zero IPC overhead.
pub struct InProcessHostDriver<H: HostEngine> {
    engine: H,
}

impl<H: HostEngine> InProcessHostDriver<H> {
    /// Wraps `engine` as an in-process [`HostDriver`].
    #[must_use]
    pub const fn new(engine: H) -> Self {
        Self { engine }
    }

    /// Borrows the wrapped engine.
    #[must_use]
    pub const fn engine(&self) -> &H {
        &self.engine
    }

    /// Mutably borrows the wrapped engine.
    pub fn engine_mut(&mut self) -> &mut H {
        &mut self.engine
    }
}

impl<H: HostEngine> HostDriver for InProcessHostDriver<H> {
    fn request(&mut self, msg: RunnerToHostMessage) -> Result<HostToRunnerMessage, RunnerError> {
        Ok(self.engine.handle(msg))
    }
}

/// Drives an isolated Host engine child subprocess over bounded stdio NDJSON
/// pipes (`design/protocol.md` §1.1).
pub struct SubprocessHostDriver {
    child: Child,
    transport: StdioNdjsonTransport<BufReader<ChildStdout>, BufWriter<ChildStdin>>,
}

impl SubprocessHostDriver {
    /// Spawns `program` with `args`, piping `stdin`/`stdout` for NDJSON and
    /// inheriting `stderr` for unframed diagnostics.
    ///
    /// # Errors
    /// Returns [`RunnerError::Subprocess`] if spawning or pipe capture fails.
    pub fn spawn(program: &str, args: &[String]) -> Result<Self, RunnerError> {
        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|err| RunnerError::Subprocess {
                role: "host".to_owned(),
                detail: format!("failed to spawn '{program}': {err}"),
            })?;

        let stdin = child.stdin.take().ok_or_else(|| RunnerError::Subprocess {
            role: "host".to_owned(),
            detail: "child stdin unavailable".to_owned(),
        })?;
        let stdout = child.stdout.take().ok_or_else(|| RunnerError::Subprocess {
            role: "host".to_owned(),
            detail: "child stdout unavailable".to_owned(),
        })?;

        let transport = StdioNdjsonTransport::new(
            BufReader::new(stdout),
            BufWriter::new(stdin),
            FrameLimits::runner_to_host(),
        );
        Ok(Self { child, transport })
    }
}

impl HostDriver for SubprocessHostDriver {
    fn request(&mut self, msg: RunnerToHostMessage) -> Result<HostToRunnerMessage, RunnerError> {
        self.transport.send_json(&msg)?;
        Ok(self.transport.recv_json()?)
    }
}

impl Drop for SubprocessHostDriver {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
