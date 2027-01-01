#![deny(clippy::wildcard_enum_match_arm)]

//! `table-server` CLI binary hosting a `magic-table/v1` Host engine over HTTP
//! and RFC 6455 WebSocket connections.

use std::net::SocketAddr;
use std::process::ExitCode;
use std::time::Duration;

use clap::Parser;
use magic_table_runner::SubprocessSpec;
use magic_table_server::{HostBackend, ServerConfig, TableServer};

#[derive(Parser)]
#[command(
    name = "table-server",
    about = "Online HTTP + WebSocket match server for magic-table/v1"
)]
struct Cli {
    /// Address and port to bind.
    #[arg(long, default_value = "127.0.0.1:8080")]
    bind: SocketAddr,
    /// Optional Host engine command (split on ASCII whitespace). Uses built-in `MockHost` if omitted.
    #[arg(long)]
    host_cmd: Option<String>,
    /// Maximum concurrent synchronous Host steps on the blocking worker pool.
    #[arg(long, default_value_t = 4)]
    max_host_steps: usize,
    /// WebSocket keepalive `Ping` interval in seconds.
    #[arg(long, default_value_t = 15)]
    ping_interval_secs: u64,
    /// Bounded outbound queue capacity per spectator connection.
    #[arg(long, default_value_t = 32)]
    spectator_queue_cap: usize,
    /// Maximum illegal-action retries per decision before forfeit.
    #[arg(long, default_value_t = 2)]
    max_retries: u8,
}

fn parse_host_cmd(raw: &str) -> Result<SubprocessSpec, String> {
    let mut parts = raw.split_whitespace();
    let program = parts
        .next()
        .ok_or_else(|| "host_cmd must not be empty".to_owned())?
        .to_owned();
    let args = parts.map(ToOwned::to_owned).collect();
    Ok(SubprocessSpec { program, args })
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    let host_backend = match cli.host_cmd {
        Some(cmd) => match parse_host_cmd(&cmd) {
            Ok(spec) => HostBackend::Subprocess(spec),
            Err(err) => {
                eprintln!("table-server error: {err}");
                return ExitCode::FAILURE;
            }
        },
        None => HostBackend::mock_host(),
    };

    let mut config = ServerConfig::new(cli.bind, host_backend);
    config.max_concurrent_host_steps = cli.max_host_steps;
    config.ws_ping_interval = Duration::from_secs(cli.ping_interval_secs);
    config.spectator_queue_cap = cli.spectator_queue_cap;
    config.max_retries_per_decision = cli.max_retries;

    let server = match TableServer::start(config).await {
        Ok(running) => running,
        Err(err) => {
            eprintln!("table-server failed to start: {err}");
            return ExitCode::FAILURE;
        }
    };

    eprintln!(
        "table-server listening on http://{} (WebSocket: ws://{}/v1/tables/{{id}}/ws)",
        server.local_addr(),
        server.local_addr()
    );

    if let Err(err) = tokio::signal::ctrl_c().await {
        eprintln!("signal error: {err}");
    }
    server.shutdown().await;
    ExitCode::SUCCESS
}
