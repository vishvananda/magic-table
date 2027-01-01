# `magic-table` Performance & Systems Specification

Status: normative

## Purpose

This specification defines the performance, resource, framing, concurrency,
and latency obligations for `magic-table/v1` hosts, orchestrators, online
servers, and bot adapters. `MUST`, `MUST NOT`, `SHOULD`, and `MAY` are
normative.

A cross-engine bot protocol succeeds only if the protocol layer never becomes
the bottleneck in high-throughput local tournaments (thousands of games per
hour) AND remains fair, resilient, and bounded when hosting live games online
over wide-area WebSocket connections.

---

## 1. Latency & Round-Trip Budgets

### 1.1 Transport Overhead Budgets
On a modern x86-64 or Arm64 server with a 40-permanent board (~25 KiB JSON
`choose` payload):

| Path | Target p50 | Hard p99 Ceiling | Notes |
|---|---:|---:|---|
| `magic-table-proto` serialize (`choose`) | `< 40 µs` | `< 120 µs` | Single pre-sized buffer, no pretty printing |
| `magic-table-proto` deserialize (`choose`) | `< 60 µs` | `< 180 µs` | Zero intermediate `serde_json::Value` tree for core fields |
| Local stdio NDJSON pipe hop (Host ↔ Runner ↔ Bot) | `< 120 µs` | `< 350 µs` | `BufReader` / `BufWriter` with single `flush()` per frame |
| Remote WebSocket server hop (`table-server`, excl. WAN RTT) | `< 200 µs` | `< 600 µs` | `TCP_NODELAY = true`, zero per-frame lock contention |
| Per-viewer `ObjHandle` derivation | `< 50 ns` | `< 150 ns` | SipHash-2-4 or SplitMix64 keyed hash; no heap alloc |
| `StreamCursor` SHA-256 digest update | `< 15 µs` | `< 50 µs` | Incremental over `events` only, never over full snapshot |

### 1.2 Round-Trip Amplification Rules
Network RTT on remote WebSocket play (`20–150 ms` WAN) makes extra protocol
round-trips dramatically more expensive than local CPU microseconds.

- **Tree search MUST stay strictly local.** `magic-table/v1` MUST NOT expose
  remote `fork`, `clone`, `step_hypothetical`, or `undo` RPCs over stdio or
  WebSocket. Search bots run rollouts inside their own process against local
  hydrated state (`Tier 1`) or local native state (`Tier 2`).
- **`EngineAutopay` MUST be the default `ManaMode`.** Unambiguous land taps
  and pool spends MUST complete on the Host in zero extra round-trips. In
  typical Constructed play, `EngineAutopay` eliminates 3–10× round-trip
  amplification per spell cast compared to manual per-land tapping.
- **Combat & card-arrangement prompts MUST be batched on the wire.**
  `DeclareAttackers`, `DeclareBlockers`, `AssignCombatDamage`, and
  `ArrangeCards` (Scry/Surveil/Dig) MUST execute in **1 round-trip**, not
  $O(\text{creatures})$ or $O(K)$ sequential wire hops. Sequential neural
  bots factor batch prompts locally in zero round-trips.
- **Unpayable priority actions MUST be pre-filtered on the Host.** Hosts MUST
  NOT emit priority actions known to be unpayable only to rely on `Cancel`
  round-trips, which waste both WAN RTT and bot search budgets.
- **Multi-step search bots SHOULD cache cast trajectories (`CastPlanCache`).**
  When a bot plans a full cast sequence (`Cast -> Modes -> X -> Targets`) at
  `Priority`, subsequent CR 601.2 sub-prompts MUST be answered from the cache
  in `< 50 µs` without re-running tree search.

---

## 2. Wire Size, Bandwidth & Framing Controls

### 2.1 Hard Frame Size Limits
Every transport implementation (`StdioNdjsonTransport` and
`WebSocketTransport`) MUST enforce strict upper bounds before JSON parsing so
malformed or hostile remote peers cannot trigger OOM allocations:

| Direction / Frame Kind | Hard Byte Limit | Action on Violation |
|---|---:|---|
| Bot / Client → Host / Server (`answer`, `join_table`, `resume_table`) | `64 KiB` | Close connection / reject frame (`frame_too_large`) |
| Host / Server → Bot (`choose` with full `SeatObservation`) | `2 MiB` | Fault match (`host_frame_limit_exceeded`) |
| Incremental `RedactedEvent` batch (`events`) | `256 KiB` | Fault match or split delivery |
| `validate_deck` / `new_game` / `game_start` setup frame | `512 KiB` | Reject setup (`setup_too_large`) |
| Per-message `extensions` map | `16 KiB` | Reject frame (`extensions_too_large`) |

### 2.2 Compact Wire Discipline
- Wire frames MUST be compact single-line UTF-8 JSON (no indentation or
  insignificant whitespace).
- `ObjHandle` MUST serialize as an exact 18-byte ASCII hex string
  (`"o_0123456789abcdef"`) written directly into a stack `[u8; 18]` buffer
  with zero intermediate `String` allocation on serialize and zero-alloc
  fixed-length parsing on deserialize.
- **Out-of-band static card data:** Hosts MUST NOT embed full printed Oracle
  text, flavor text, or art metadata on every `PermanentView` or `ZoneObjectView`
  of every `choose` frame. Cards are identified by compact `CardRef`
  (`full_name`, `face_name`, `face_index`, `layout`, `oracle_id`); bots resolve
  static printed characteristics once at startup or `game_start` via
  `magic-table-catalog` or their native card database. Only runtime-granted
  or modified text (`ability_text`, `granted_ability_texts`) is carried on
  live objects.
- **Optional `observation_mode` negotiation (for low-bandwidth WAN & fast local):**
  - `ObservationMode::FullEveryDecision` (default, Phase 1): Every `choose`
    carries both incremental `events` and the full `SeatObservation`. Keeps
    stateless Tier-0 bots trivial and prevents client drift.
  - `ObservationMode::DeltaWithPeriodicFull` (Phase 2 opt-in): For remote
    high-turn games (e.g., 4-player Commander), bots may negotiate
    event-delta-only `choose` frames with full `SeatObservation` sent on
    reconnect, turn boundaries, or explicit `request_resync`.
- **Optional WebSocket compression:** Remote `table-server` endpoints MAY
  negotiate standard RFC 7692 `permessage-deflate` (fast level 1–3) for WAN
  clients; local loopback/stdio MUST NOT compress (compression latency exceeds
  loopback/pipe copy cost).

---

## 3. Memory, Allocation & Process Isolation Bounds

### 3.1 Bounded Adapter State
- **Handle tables MUST NOT grow without bound.** Host adapters MUST purge
  per-viewer handle entries when objects exit visibility to a hidden zone and
  rotate `shuffle_epoch` on `LibraryShuffled` / concealed `LibraryReordered`.
  Memory for `ViewerHandles` MUST remain $O(\text{visible objects} + \text{active LKI})$.
- **Event catchup ring buffer (`table-server`):** To support remote WebSocket
  reconnect via `resume_table { last_seq, last_digest }`, `table-server` MUST
  retain a bounded per-seat event buffer (default cap: `4,096` events or
  `4 MiB` per seat). If a reconnecting remote bot falls behind the ring tail,
  `table-server` MUST send a full `SeatObservation` resync snapshot with the
  current `StreamCursor` rather than growing memory unboundedly.
- **Zero hidden-info retention in `table-server`:** `table-server` MUST store
  only already-redacted per-seat frames for reconnect catchup; authoritative
  unredacted game state MUST remain strictly inside the Host process.

### 3.2 Process Isolation & Recycling
- Each Host engine instance SHOULD run in an isolated subprocess (mandatory
  for engines with process-global atomic ID counters like Ironsmith, and
  strongly recommended for engines with large per-match caches or native C
  dependencies).
- A single Host subprocess MAY serve multiple sequential matches in local
  tournament mode (`reset` / `new_game`) to amortize card-catalog loading
  (`Cantrip` ~25k cards, `Vizier` `CardPack`, `Phase` `card-data.json`,
  `Ironsmith` `ISCCAT01`), subject to a configurable **`max_matches_per_worker`**
  and **RSS ceiling** (default `2 GiB` per host worker, `4 GiB` per search-bot
  worker) after which `table-runner` / `table-server` gracefully recycles the
  worker process between matches.
- **Gaussian `ID_SPACE = 1,023` pool cap:** When hosting or hydrating with
  Gaussian, `validate_deck` runs before match linking so per-game `RealBook`
  linking only compiles cards present in the match decks (plus token/meld
  anchors), keeping memory under `128 KiB` per `Store` fork.

---

## 4. Concurrency, Scheduling & Online Server Fairness

### 4.1 `table-server` Async/Blocking Separation
When hosting games online for remote WebSocket bots:

- Network I/O (TLS termination, WebSocket framing, HTTP table control plane,
  ping/pong heartbeats, spectator fan-out) MUST run on a non-blocking async
  executor.
- Synchronous Host engine stepping (`apply`, projection, redaction) MUST NOT
  execute directly on async network worker threads. Every Host step MUST run
  either over async stdio IPC to a Host subprocess or on a dedicated bounded
  blocking worker pool (`max_concurrent_host_steps`), ensuring a heavy rules
  step (e.g., complex CR 613 layer recomputation) never stalls WebSocket
  heartbeats or unrelated tables.
- Per-table state transitions MUST be serialized by a per-table actor/queue
  so concurrent WebSocket messages from different seats (e.g., simultaneous
  mulligans or a concession racing a prompt answer) never interleave out of
  order.

### 4.2 Chess Clocks, Network Grace & Disconnects
- Every match configures explicit `TimeControl`:
  - `bank_ms`: total per-seat game clock (e.g., `120_000 ms` for online play,
    `30_000 ms` for fast local tournaments),
  - `increment_ms`: per-decision Fischer increment,
  - `max_decision_ms`: hard single-decision cap,
  - `network_grace_ms`: per-decision RTT allowance deducted *before* charging
    `bank_ms` on remote WebSocket seats (default `0 ms` on local stdio,
    `150–500 ms` configurable on WAN),
  - `reconnect_grace_ms`: maximum time a disconnected remote WebSocket seat
    may reconnect and send `resume_table` before technical forfeit (default
    `15_000 ms` online, `0 ms` local).
- **Host compute time MUST NEVER be charged to any Bot's clock.** The seat
  clock starts only after the `choose` frame is flushed to the seat's
  transport and stops as soon as the `answer` frame is received by the
  orchestrator/server.
- **Retry charges:** Rejected illegal actions (`step_rejected`) DO charge
  elapsed time against the offending Bot's clock and decrement
  `retries_left` (default `2`), preventing clock-stalling via invalid spam.

### 4.3 Backpressure & Spectator Isolation
- Slow or stalled remote `spectator` WebSocket connections MUST be bounded by
  a small outbound queue (e.g., `32` frames) and dropped (`slow_consumer`)
  rather than applying backpressure to active `player` seats or Host stepping.
- Active `player` seats MUST have exclusive per-seat outbound queues with
  `TCP_NODELAY` enabled and WebSocket keepalive `Ping` intervals (`15 s`
  default) to detect half-open TCP drops promptly.

---

## 5. Bot Hydration & Search Performance Contracts

### 5.1 Pre-Derived State to Avoid Redundant Work
- Hosts MUST populate `derived: CharacteristicsView` (post-CR-613 P/T, types,
  colors, keywords) on every `PermanentView` so Tier-0 neural/heuristic bots
  can score boards in `< 1 ms` without running any rules layer engine.
- Hosts SHOULD populate `TurnHistoryFacts` and `play_permissions` directly on
  `SeatObservation` so Tier-1 hydrating bots do not need to replay the entire
  match event log from turn 1 on every decision.

### 5.2 Hydration Cost Targets for Tier-1 Guest Bots
- Incremental `BeliefTracker` update per `choose` frame: `< 100 µs` (O(new events)).
- Staging `SeatObservation` + sampling 1 determinized world into a local
  native engine (`Gaussian` `n4::Store`, `Vizier` `SemanticSetup`, `Phase`
  `GameState`, `Ironsmith` `GameState`): target `< 2 ms` per world so a
  `100 ms` decision budget spends `> 90%` of its time in actual tree search.
- Mid-resolution fallback (`choice_eval`, `VizierChoiceFallback`,
  `ForgeController`, `phase-ai` tactical scorer): `< 5 ms` per prompt using
  `CandidateSemantic` directly without prose regex scanning.

### 5.3 Zero-Alloc Hot Paths in `magic-table-proto`
- Boundary matchers over `PromptSpec`, `AnswerSpec`, `RedactedEvent`,
  `DecisionPurpose`, `ActionCode`, and `IntentCode` MUST be exhaustive
  (`#![forbid(clippy::wildcard_enum_match_arm)]`) so dispatch compiles to dense
  jump tables rather than string comparisons.
- `ObjHandle` comparisons and hash-map lookups MUST operate on raw `u64`
  internally (never `String` keys in hot loops).

---

## 6. Conformance & Performance Regression Gates

Every Host and Server implementation MUST satisfy these automated CI gates:

1. **Serialization & Framing Benchmark (`magic-table-proto`):** Measures
   serialize/deserialize latency and byte size on a canonical 40-permanent
   mid-game `choose` fixture; fails CI if p99 exceeds §1.1 or frame bytes
   exceed `64 KiB` on the 40-permanent fixture.
2. **Local Stdio Throughput Gate (`table-runner`):** Runs 100 scripted
   back-to-back games between stub/Tier-0 bots over stdio NDJSON to verify
   protocol+IPC overhead remains `< 1 ms` per turn and RSS stays flat across
   100 games (no handle or event leaks).
3. **Remote WebSocket Reconnect & Latency Gate (`table-server`):** Runs two
   remote WebSocket bots over loopback, forcibly drops and reconnects Seat 0
   mid-turn and mid-announcement (`in_flight`), verifies lossless
   `resume_table` catchup via `StreamCursor.digest`, verifies spectator slow-
   consumer dropping does not stall players, and verifies server hop overhead
   stays under §1.1.
4. **Hidden-Twin Invariance Gate (`magic-table-conformance`):** Runs 50
   hidden-zone permutations per fixture to guarantee leak-proof redaction at
   zero correctness compromise.
