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
- `crates/magic-table-catalog` — Canonical card lookup (`CardCatalog`,
  `CardEntry`), NFC/diacritic name normalization, split/DFC/adventure face
  parsing, `CardRef` enrichment, plain-text decklist parsing, and deck
  validation rules.
- `crates/magic-table-transport` — Hard framing limits from
  [design/spec.md](design/spec.md), `SyncTransport`/`AsyncTransport` traits,
  OOM-safe bounded `StdioNdjsonTransport`/`AsyncNdjsonTransport`, RFC 6455
  `WebSocketTransport` (`TCP_NODELAY`, binary-frame refusal, Ping/Pong
  keepalive), and deterministic in-memory test transports.
- `crates/magic-table-botkit` — Reusable guest-bot utilities:
  `BeliefTracker` (with `StreamCursor` SHA-256 verification and hidden-draw
  lineage), `DeckPosterior` (open-deck exact hypergeometric and closed-deck
  Dirichlet-multinomial inference), `CastPlanCache` (CR 601.2 staged-prompt
  plan matcher & `Cancel` blacklist), `SequentialCombatFactorizer`,
  `BotHandler`, `FirstLegalBot`, and dual-transport `BotClient` (`stdio` &
  WebSocket `join_table` / `resume_table`).
- `crates/magic-table-runner` (`table-runner` binary) — Local stdio NDJSON
  match supervisor, Best-of-3 `DeckPartition` sideboarding, CR 733.2
  `LoopShortcut` helpers, $N \times M$ Host × Bot round-robin tournament
  runner (`table-runner tournament`), per-seat chess clocks, non-mutating
  illegal-action retry loops, archival NDJSON hash-chain
  recording/verification, and deterministic 2–8 seat `MockHost`.
- `crates/magic-table-server` (`table-server` binary) — Online HTTP +
  WebSocket match server (`/healthz`, `/v1/tables`, `/v1/tables/{id}`,
  `/v1/tables/{id}/ws`) with `TCP_NODELAY`, async/blocking Host separation,
  constant-time seat/spectator auth tokens, bounded `StreamCursor` reconnect
  replay/resync ring buffers, disconnect grace timers, 2–8 seat multiplayer
  support, and bounded non-blocking spectator isolation.
- `crates/magic-table-conformance` (`table-conformance` binary) — Automated
  Phase 2 conformance and anti-leak verification gates: Hidden-Twin
  Permutation Invariance Fuzzer (50 permutations), CR 400.7 lifecycle /
  departed-source LKI / face-down peek suite, CR 601.2i mid-announcement
  silence & `Cancel` rollback suite, and `R-OBS-1` Hydration Fidelity Gate.

## Development

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
