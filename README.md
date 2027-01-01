# magic-table

A clean-room, Apache-2.0 cross-engine wire protocol (`magic-table/v1`) and
match-hosting toolkit for Magic: The Gathering bot play across independent
rules engines (**Vizier**, **Cantrip**, **Gaussian**, **Ironsmith**, and
**Phase**).

Any supported engine can act as the authoritative **Table Host**, and bots
from any other engine can play as **Seated Bots**—either **locally over stdio
NDJSON pipes** or **remotely over WebSocket** against an online hosted table.

## Design Goals

1. **Any-Host × Any-Bot Interoperability:** Decouple authoritative rules
   execution from bot decision-making behind a leak-proof redacted observation
   and decision contract.
2. **Local Stdio & Remote Client-Server Parity:** One identical JSON message
   schema runs over both local stdio NDJSON pipes (one JSON object per line)
   and remote WebSocket connections (one JSON object per text frame), allowing
   local bot tournaments, online hosted tables with remote bots, or hybrid
   local+remote seats.
3. **Zero Core Engine Rewrites:** Every engine integrates via an isolated
   edge adapter crate without rewriting its core rules loop, `no_std` store,
   undo journal, or search engine.
4. **Clean-Room Apache-2.0:** Zero copyleft protocol dependencies, forward-
   compatible wire structs, and exhaustive enum boundaries enforced via
   `clippy::wildcard_enum_match_arm`.

## Architecture

```text
Local Mode (stdio NDJSON pipes):
  Bot Subprocess (Seat 0) ◄── stdio NDJSON ──► table-runner ◄── stdio NDJSON ──► Host Subprocess
  Bot Subprocess (Seat 1) ◄── stdio NDJSON ──►   (local)

Remote Client-Server Mode (online host + remote bots over WebSocket):
  Remote Bot (Seat 0) ◄── wss://.../v1/tables/{id}/ws ──► table-server ◄── stdio / in-proc ──► Host Engine
  Remote Bot (Seat 1) ◄── wss://.../v1/tables/{id}/ws ──►   (HTTP+WS)
  Spectator  (Public) ◄── wss://.../v1/tables/{id}/ws ──►
```

## Documentation

- [design/protocol.md](design/protocol.md) — Normative `magic-table/v1` wire
  protocol, redacted observation & event stream contract, remote WebSocket
  and local stdio transports, 14 typed decision shapes, and zero-rewrite
  adapter blueprints for Vizier, Cantrip, Gaussian, Ironsmith, and Phase.
- [design/spec.md](design/spec.md) — Normative performance, latency, framing,
  memory, concurrency, and remote-hosting specification.

## Workspace Layout

- `crates/magic-table-proto` — Clean-room `magic-table/v1` wire types,
  `ObjHandle` (`o_<16hex>`), `CardRef`, `StreamCursor`, `RedactedEvent`,
  `SeatObservation`, 14 `PromptSpec`/`AnswerSpec` shapes, local and remote
  session envelopes, and canonical SHA-256 stream digesting.
- Planned Phase 0–1 crates (see [design/protocol.md](design/protocol.md)):
  `magic-table-catalog`, `magic-table-transport`, `magic-table-runner`,
  `magic-table-server`, `magic-table-botkit`, and `magic-table-conformance`.

## Development

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
