#![forbid(clippy::wildcard_enum_match_arm)]

//! Subprocess and in-process [`BotDriver`] implementations for `table-runner`.

use std::io::{BufReader, BufWriter};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::thread::{self, JoinHandle};

use magic_table_botkit::{BotClient, BotHandler};
use magic_table_proto::{ClientToServerMessage, ServerToClientMessage};
use magic_table_transport::{
    FrameLimits, InMemorySyncTransport, StdioNdjsonTransport, SyncTransport, sync_memory_pair,
};

use crate::error::RunnerError;

/// Transport handle to one seated Bot used by [`crate::MatchRunner`].
pub trait BotDriver: Send {
    /// Sends one [`ServerToClientMessage`] frame to the bot.
    ///
    /// # Errors
    /// Returns [`RunnerError::Transport`] on write or frame-limit failure.
    fn send(&mut self, msg: &ServerToClientMessage) -> Result<(), RunnerError>;

    /// Receives one [`ClientToServerMessage`] frame from the bot.
    ///
    /// # Errors
    /// Returns [`RunnerError::Transport`] on read, EOF, or frame-limit failure.
    fn recv(&mut self) -> Result<ClientToServerMessage, RunnerError>;
}

/// Drives an isolated Bot child subprocess over bounded stdio NDJSON pipes.
pub struct SubprocessBotDriver {
    child: Child,
    transport: StdioNdjsonTransport<BufReader<ChildStdout>, BufWriter<ChildStdin>>,
}

impl SubprocessBotDriver {
    /// Spawns a bot child subprocess with piped stdin/stdout NDJSON framing.
    ///
    /// # Errors
    /// Returns [`RunnerError::Subprocess`] if spawning fails.
    pub fn spawn(role: &str, program: &str, args: &[String]) -> Result<Self, RunnerError> {
        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|err| RunnerError::Subprocess {
                role: role.to_owned(),
                detail: format!("failed to spawn '{program}': {err}"),
            })?;

        let stdin = child.stdin.take().ok_or_else(|| RunnerError::Subprocess {
            role: role.to_owned(),
            detail: "child stdin unavailable".to_owned(),
        })?;
        let stdout = child.stdout.take().ok_or_else(|| RunnerError::Subprocess {
            role: role.to_owned(),
            detail: "child stdout unavailable".to_owned(),
        })?;

        let transport = StdioNdjsonTransport::new(
            BufReader::new(stdout),
            BufWriter::new(stdin),
            FrameLimits::server_to_bot(),
        );
        Ok(Self { child, transport })
    }
}

impl BotDriver for SubprocessBotDriver {
    fn send(&mut self, msg: &ServerToClientMessage) -> Result<(), RunnerError> {
        Ok(self.transport.send_json(msg)?)
    }

    fn recv(&mut self) -> Result<ClientToServerMessage, RunnerError> {
        Ok(self.transport.recv_json()?)
    }
}

impl Drop for SubprocessBotDriver {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Drives any [`BotHandler`] inside a lightweight background thread connected
/// via an in-memory framed JSON channel (`InMemorySyncTransport`), exercising
/// full wire serialization and `FrameLimits` in deterministic tests.
pub struct InProcessBotDriver {
    transport: Option<InMemorySyncTransport>,
    worker: Option<JoinHandle<()>>,
}

impl InProcessBotDriver {
    /// Spawns a background thread running `BotClient::new(handler)` over an
    /// in-memory JSON transport enforcing standard bot/server [`FrameLimits`].
    #[must_use]
    pub fn spawn<H: BotHandler + 'static>(handler: H) -> Self {
        let (runner_end, mut bot_end) = sync_memory_pair(
            FrameLimits::server_to_bot(),
            FrameLimits::bot_to_server(),
            32,
        );
        let worker = thread::spawn(move || {
            let mut client = BotClient::new(handler);
            let _ = client.run_sync(&mut bot_end);
        });
        Self {
            transport: Some(runner_end),
            worker: Some(worker),
        }
    }
}

impl BotDriver for InProcessBotDriver {
    fn send(&mut self, msg: &ServerToClientMessage) -> Result<(), RunnerError> {
        let transport = self
            .transport
            .as_mut()
            .ok_or_else(|| RunnerError::UnexpectedMessage("bot driver closed".to_owned()))?;
        Ok(transport.send_json(msg)?)
    }

    fn recv(&mut self) -> Result<ClientToServerMessage, RunnerError> {
        let transport = self
            .transport
            .as_mut()
            .ok_or_else(|| RunnerError::UnexpectedMessage("bot driver closed".to_owned()))?;
        Ok(transport.recv_json()?)
    }
}

impl Drop for InProcessBotDriver {
    fn drop(&mut self) {
        // Close transport first so the worker thread receives EOF and exits cleanly.
        let _ = self.transport.take();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}
