# Cross-Engine Magic Bot-Play Protocol (`magic-table/v1`)
**Architectural Specification & Zero-Core-Rewrite Adapter Plan across Vizier, Cantrip, Gaussian, Ironsmith, and Phase**

---

## 0. Design Mandate, License Hygiene & Architectural Thesis

### 0.1 Core Constraints
1. **Any-Host $\times$ Any-Bot Interoperability ($5 \times 5$ Matrix)**: Any of **Vizier**, **Cantrip**, **Gaussian**, **Ironsmith**, or **Phase** can act as the authoritative **Table Host**, and bots from any of the five ecosystems can play as **Guest Bots** under strict hidden-information redaction.
2. **Zero Core Engine Rewrites**: Every engine integrates via a thin, standalone edge adapter crate (`~1,200–2,800 LOC`) wrapping its existing public state, visibility, and decision APIs. No core rules loop, `no_std` store (`Gaussian`), undo journal (`Cantrip`, `Gaussian`), CoW state (`Ironsmith`, `Phase`), or semantic checkpoint (`Vizier`) is rewritten.
3. **Permissive Clean-Room Licensing (`Apache-2.0`)**:
   - `manabrew-protocol` is **AGPL-3.0-or-later** and uses a closed wire contract (`#[serde(deny_unknown_fields)]`, no `#[non_exhaustive]`, prose-only prompt headers, 98 documented gaps in Phase's `manabrew-compat`, and missing history/search facts in Vizier's `player-view-manabrew-ledger.json`).
   - `magic-table-proto` (`"magic-table/v1"`) is a **fresh, clean-room `Apache-2.0` specification and Rust data crate** (`serde` + `serde_json` only). It synthesizes the strongest battle-tested patterns from:
     - **Gaussian** (`gx-spellbench`, `gx-sbagent` / `gx-server::shadow`, `ViewerHandles`, `PlayMode`, `28-rl-interface-spec.md`),
     - **Phase** (`ViewerInteraction`'s 13 closed response schemas + semantic `ActionCode`/`IntentCode`/`RoleCode` enums + simultaneous/controlled-seat slots),
     - **Vizier** (`PlayerView`, `ObservationCursor` hash-chained knowledge batches, `DeckDisclosure`, `SemanticReferenceGraph` evaluation facts, and `#![forbid(clippy::wildcard_enum_match_arm)]` adapter boundary discipline),
     - **Cantrip** (`cantrip-host` per-seat `HandleSpace`, `ZoneKindView::Gone` LKI objects, `RestrictedMana`, `cantrip-obs::factor::Machine`), and
     - **Ironsmith** (`WasmGame` checkpoint-replay host loop, `ManaPaymentPlanner` suggested plans, `library_knowledge` `[lo, hi]` intervals).
4. **Forward-Compatible Wire, Exhaustive Engine Boundaries**:
   - Wire structs in `magic-table-proto` **never** set `deny_unknown_fields`, default optional fields with `#[serde(default)]`, and expose `extensions: BTreeMap<String, serde_json::Value>` for experimental vendor keys (`x_*`). Rust enum definitions remain directly exhaustively matchable (no `#[non_exhaustive]` forcing `_ =>` arms).
   - Inside `magic-table-proto` and each engine's adapter crate, mappings over protocol and engine enums enforce `#![forbid(clippy::wildcard_enum_match_arm)]` (mandatory in Vizier; workspace-enforced here) so new protocol variants trigger explicit compile-time review and structured refusals rather than silent misinterpretation.

### 0.2 The Central Architectural Thesis
Prior cross-engine efforts failed when they either:
- treated a **human UI display snapshot** as sufficient for search bots (losing transient reveals, library knowledge intervals, continuous-effect durations, turn tallies, prevention shields, and departed LKI sources), **or**
- forced all engines onto **one engine's internal execution grain** (either monolithic atomic casting—which forces 4 of 5 staged engines to build speculative combinatorial unrollers—or raw single-pip/sentinel micro-loops for scry/combat—which causes $O(K)$ IPC round-trips and leaks engine quirks like Vizier's `stack_object` scry sentinel onto the wire).

`magic-table/v1` resolves this through four architectural invariants:
1. **Dual-Transport Topology (Local Stdio NDJSON & Remote WebSocket Client-Server)**: One identical JSON message schema runs over both local stdio NDJSON pipes (`table-runner` orchestrating local Host + Bot subprocesses) and remote WebSocket connections (`table-server` hosting an online engine that remote bots connect to over `wss://`, with seat tokens, `StreamCursor` reconnect/resume, and optional spectators). Subprocess isolation cleanly encapsulates Ironsmith's global atomic IDs, Gaussian's per-match `RealBook` (`1,023`-card table), and Cantrip's `.NET` (`TacticalPlay`) or GPU neural runtimes.
2. **Dual Observation Stream (`SeatEventBatch` + `SeatObservation` + `SemanticFacts`)**: Every decision delivers both a hash-chained per-viewer redacted event delta (for belief tracking, transient reveals, library shifts, and turn tallies) and a self-contained CR 400.7 handle-redacted board snapshot enriched with structured rules facts (derived characteristics, parameterized keywords, modifier duration summaries, exile play permissions, LKI objects, and turn history).
3. **Hybrid Canonical Grain**:
   - **Staged CR 601.2 Casting/Activation with `in_flight` Transaction & `Cancel`** (matching all 5 engines' native pause points without combinatorial host rewrites, while multi-step search bots plan full cast edges locally and stream answers from an adapter-side plan cache).
   - **Negotiated Two-Tier Mana (`EngineAutopay` default + `InteractiveTap` opt-in)** (wrapping Cantrip's `cantrip_ai::pay` in its host adapter and buffering piecemeal taps in Vizier's host adapter into atomic `Pay(PaymentSelection)`).
   - **Atomic Batch `DeclareAttackers`, `DeclareBlockers`, Post-Foundations `AssignCombatDamage`, and Multi-Bucket `ArrangeCards` (Scry/Surveil/Dig)** (encapsulating Vizier's scry sentinel loop, Ironsmith's `Partition -> Order` + legacy blocker-order step, and Gaussian's sequential picks cleanly inside thin adapter loops, while sequential neural bots factor batch prompts locally in zero IPC round-trips).
4. **Honest 3-Tier Guest Bot Model**: Separates pure redacted-state policies (**Tier 0**), top-level snapshot-hydrating search + mid-resolution semantic fallback (**Tier 1**), and native-host-only search (**Tier 2**, e.g. `cantrip-ai::search`), eliminating impossible mid-bytecode continuation hydration requirements while maximizing real playing strength across foreign hosts.

---

## 1. Architecture & Dual-Transport Topology (Local Stdio & Remote WebSocket)

### 1.1 Local Mode vs. Remote Client-Server Mode

`magic-table/v1` separates **transport framing** from **protocol semantics**. The exact same JSON message types (`ClientToServerMessage` / `ServerToClientMessage` and `RunnerToHostMessage` / `HostToRunnerMessage`) run over two first-class transports:

```text
Mode A — Local Process-Isolated Mode (stdio NDJSON pipes, `table-runner`):
┌─────────────────────────┐                           ┌─────────────────────────────────┐
│ Bot Subprocess (Seat 0) │◄── stdio NDJSON (Bot) ───►│                                 │
├─────────────────────────┤                           │       Table Orchestrator        │
│ Bot Subprocess (Seat 1) │◄── stdio NDJSON (Bot) ───►│         (table-runner)          │
└─────────────────────────┘                           │  • Capability & card-pool match │
                                                      │  • Scryfall CardRef enrichment  │
                                                      │  • Chess clocks & retry budgets │
                                                      │  • Leak firewall & archival log │
                                                      └────────────────┬────────────────┘
                                                                       │ stdio NDJSON (Host)
                                                                       ▼
                                                      ┌─────────────────────────────────┐
                                                      │     Host Engine Subprocess      │
                                                      │  (Authoritative CR + Redactor)  │
                                                      └─────────────────────────────────┘

Mode B — Remote Client-Server Mode (online WebSocket host + remote bots, `table-server`):
┌─────────────────────────┐
│ Remote Bot (Seat 0)     │◄── wss://host/v1/tables/{id}/ws ──┐
└─────────────────────────┘      (1 JSON msg / WS text frame) │
┌─────────────────────────┐                                   ▼
│ Remote Bot (Seat 1)     │◄── wss://host/v1/tables/{id}/ws ──► ┌──────────────────────┐     ┌──────────────┐
└─────────────────────────┘                                     │     table-server     │◄───►│ Host Engine  │
┌─────────────────────────┐                                     │  • HTTP table CRUD   │stdio│ Subprocess   │
│ Spectator (Public View) │◄── wss://host/v1/tables/{id}/ws ──► │  • WS seat auth/mux  │/ipc │ (any engine) │
└─────────────────────────┘                                     │  • Reconnect catchup │     └──────────────┘
                                                                └──────────────────────┘
```

Hybrid combinations work identically with zero bot changes: `table-server` can seat one local bot (over stdio) against one remote bot (over WebSocket), or bridge a remote online Host engine into a local tournament runner.

#### Transport Framing Parity
- **Local Stdio NDJSON (`StdioNdjsonTransport`):** UTF-8 Newline-Delimited JSON — exactly one compact JSON object per `\n` (`0x0A`), flushed after every message; `stderr` is reserved for unframed diagnostics.
- **Remote WebSocket (`WebSocketTransport`):** RFC 6455 WebSocket — exactly one compact UTF-8 JSON object per **Text** frame (`opcode = 0x1`). Binary frames are rejected (`unsupported_frame_type`). Standard WebSocket `Ping`/`Pong` frames provide connection liveness (`15 s` default interval).
- **Hard frame caps & performance budgets:** See [design/spec.md](spec.md) (`64 KiB` inbound bot frame, `2 MiB` outbound `choose` frame, `TCP_NODELAY = true`, bounded spectator queues, async I/O separated from blocking host stepping).

#### Online Client-Server Lifecycle (`table-server`)
1. **HTTP Control Plane (optional; CLI-created tables also supported):**
   - `GET /healthz` → `200 OK` (`{ "status": "ok", "protocol": "magic-table/v1", "host_engine": "..." }`).
   - `POST /v1/tables` → creates a table with format, `DeckDisclosure`, `ManaMode`, `TimeControl`, `match_seed` (optional), and seat deck specs; returns `{ table_id, ws_url, seats: [{ seat, seat_token }], spectator_token }`.
   - `GET /v1/tables/{table_id}` → public table status (`waiting_for_players | in_progress | finished`, connected seats, turn, outcome).
2. **WebSocket Seat Join (`join_table`):**
   - A remote bot opens `wss://<host>/v1/tables/{table_id}/ws` and sends `hello` followed by `join_table { table_id, seat_token, role: "player" | "spectator", capabilities: BotCapabilities, preferred_observation_mode }`.
   - `table-server` authenticates `seat_token`, binds the socket exclusively to that `SeatId` (never trusting any client-claimed seat in subsequent messages), replies `table_joined { table_id, seat, host_capabilities, negotiated_mana_mode, negotiated_observation_mode }`, and once all player seats have joined starts the match and sends `game_start` + the first `choose`.
3. **Lossless Reconnect & Catchup (`resume_table`):**
   - If a remote bot's WebSocket drops mid-match, `table-server` pauses only up to `TimeControl.reconnect_grace_ms` (default `15,000 ms` online) before forfeiting the seat.
   - Upon reconnecting, the bot sends `resume_table { table_id, seat_token, last_seq, last_digest }`.
   - If `last_seq` is within `table-server`'s bounded per-seat redacted event ring (`design/spec.md` §3.1) and `last_digest` matches, `table-server` replays missed `RedactedEvent`s plus the current active `choose` prompt; otherwise it sends a full `SeatObservation` resync snapshot anchored at the current `StreamCursor`.
4. **Why Subprocess Isolation Remains Essential Behind `table-server` Too:**
   - Ironsmith uses process-global atomic counters (`ironsmith-core/src/ids.rs`); Gaussian links a dense per-game `RealBook` (`ID_SPACE = 1,023`); Vizier pins a `CardPack` memory map; Cantrip's `TacticalPlay` runs on `.NET`. Subprocess isolation keeps multiple simultaneous tables and mirror matches 100% collision-free while enforcing strict hidden-information boundaries.

### 1.2 Simultaneous Decisions & Mindslaver Seat Redirection (CR 103.5, CR 720)
A subtle flaw in SpellBench v2 is assuming `acting_seat == affected_seat` and at most one open decision. In real Magic:
1. **Simultaneous Pregame Decisions** (London Mulligan keep/mulligan, Opening-Hand Bottom, Companion/Leyline): Multiple seats may have active prompts concurrently (Phase `ActiveInteractionSlot`, Cantrip `pending: Vec<Request>`). Even if resolved in APNAP order on wire, each prompt has a distinct `slot_kind` and `interaction_id`.
2. **Turn/Player Control Redirection (Mindslaver CR 720, Worst Fears, Opposition Agent)**: Seat 0 controls Seat 1 during Seat 1's turn.
   - Every `SeatPrompt` explicitly distinguishes:
     - `affected_seat: SeatId` (the player object making the game action, e.g. Seat 1), and
     - `controller_seat: SeatId` (the agent process authorized to submit the decision, e.g. Seat 0, per Phase's `authorized_submitters` and Gaussian's `decision.answerer` CR 724.5).
   - When `controller_seat = 0` answers for `affected_seat = 1`, the Host projects `SeatObservation` for **`viewer = 0`**, which under CR 720.4 automatically includes Seat 1's currently visible hand and inspection rights (excluding sideboard/outside-game rules exceptions where CR 720.4 restricts them) without giving Seat 1's subprocess any authority to answer!

### 1.3 Canonical Card Identity (`CardRef`) — Bridging Name-Only and `oracle_id` Engines
The five engines split sharply on card identity:
- **Cantrip** & **Ironsmith**: Keyed strictly by **English card/face name** (no Scryfall `oracle_id` UUIDs in Rust structs).
- **Vizier**: `CardPack` requires **Scryfall `oracle_id` AND canonical English `name`**.
- **Gaussian**: `RealCatalog` / `CardTemplates` resolves **Scryfall `oracle_id` OR English name**, and `gx-server::shadow` previously suffered friction parsing `"Bonecrusher Giant // Stomp"` or `"Embalmed Token"` strings.
- **Phase**: Tracks `name`, `oracle_id`, and `PrintedCardRef { oracle_id, face_name }`.

**Resolution**: `magic-table-proto` defines an explicit, structured `CardRef` AND bundles a lightweight static Scryfall index (`magic-table-catalog`, generated from Scryfall Oracle Cards bulk JSON, ~2.5 MB compressed / O(1) FNV hash lookup) used by `table-runner` and any name-only adapter:

```rust
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct CardRef {
    /// Canonical Scryfall full card name, NFC-normalized (e.g. "Bonecrusher Giant // Stomp", "Lightning Bolt").
    /// For pure emblems or non-copy tokens (e.g. "Treasure"), holds the canonical token name ("Treasure").
    pub full_name: String,
    /// Canonical active face name (e.g. "Stomp", "Bonecrusher Giant", "Lightning Bolt", "Treasure").
    pub face_name: String,
    /// 0 = primary/front/left face; 1 = back/adventure/omen/right/secondary face; 2+ = specialize/room/etc.
    pub face_index: u8,
    /// Explicit layout so no bot ever splits strings on " // " or guesses token lineage.
    pub layout: CardLayout,
    /// Lowercase hyphenated Scryfall Oracle UUID ("f7a21b16-...").
    /// Present for all real Magic cards; populated via `magic-table-catalog` for Cantrip & Ironsmith hosts!
    /// `None` only for synthetic/custom test cards or pure non-card emblems.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oracle_id: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum CardLayout {
    Normal,
    Split,           // Fire // Ice, Wear // Tear (Fuse)
    Adventure,       // Bonecrusher Giant // Stomp
    Omen,            // Tarkir Dragonstorm Omen spells
    ModalDfc,        // Shatterskull Smashing // Shatterskull, the Hammer Pass
    TransformingDfc, // Delver of Secrets // Insectile Aberration
    Flip,            // Nezumi Shortfang // Stabwhisker the Odious
    Room,            // Duskmourn two-door Enchantment Rooms
    Meld,            // Urza, Lord Protector
    Aftermath,       // Commit // Memory
    Prepare,         // Strixhaven/future prepared face layout
    Token,           // Standard created token (not a copy of a printed card)
    TokenCopy,       // Token that is a copy of a real card (e.g. Embalm, Offspring, Fable reflection); `oracle_id` names the copied card!
    Emblem,
}
```
**Why `TokenCopy` + `face_index` + `magic-table-catalog` eliminates 100% of card-identity friction**:
1. Cantrip and Ironsmith adapters call `magic_table_catalog::lookup_by_face_or_full_name(&name)` on outbound serialization—enriching every card with its exact `oracle_id`, `full_name`, `face_name`, `face_index`, and `layout` with **zero changes** to `cantrip-cards` or `ironsmith-core::Card`.
2. Vizier receives exact `oracle_id` + `face_index` on every card and deck entry.
3. Gaussian's `shadow` rehydrator no longer guesses `"A // B"` or whether a token has a printed card's base P/T (`CardLayout::TokenCopy` carries the copied card's `oracle_id` directly!).

### 1.4 Handshake, Capability Negotiation, Deck Validation & Match Setup

#### Step 1: `hello` & Capability Discovery (Orchestrator $\to$ Host & Bots)
```json
{"type":"hello","protocol":"magic-table/v1","minor":0,"request_id":"init-1"}
```
Host replies `hello_host_ack`; each Bot replies `hello_bot_ack`:
```rust
#[derive(Clone, Debug, Serialize, Deserialize)]
#[non_exhaustive]
pub struct HostCapabilities {
    pub engine_name: String,           // "vizier" | "cantrip" | "gaussian" | "ironsmith" | "phase"
    pub engine_version: String,        // git sha / semver
    pub rules_edition: String,         // e.g. "2026-04-cr"
    pub card_catalog_digest: String,   // sha256 of supported oracle_ids
    pub min_seats: u8,                 // 2
    pub max_seats: u8,                 // 2 (Vizier MVP / Gaussian n2) or 4..8 (Cantrip, Gaussian n4, Ironsmith, Phase)
    pub supported_formats: Vec<String>,// ["standard", "pioneer", "modern", "commander", "freeform"]
    pub deck_disclosures: Vec<DeckDisclosure>, // [Open, Closed]
    pub mana_modes: Vec<ManaMode>,     // [EngineAutopay, InteractiveTap]
    pub combat_damage_modes: Vec<CombatDamageMode>, // [Manual, AutoDefaultLethal]
    pub supports_modifier_facts: bool, // true = emits structured ActiveModifierFact durations
    pub supports_loop_shortcuts: bool, // true in Phase (CR 733.2)
    pub legacy_blocker_order: bool,    // true ONLY on Ironsmith until Ironsmith updates to post-Foundations
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[non_exhaustive]
pub struct BotCapabilities {
    pub bot_name: String,              // e.g. "gaussian-sbagent-ismcts", "vizier-belief-mcts", "cantrip-tacticalplay"
    pub engine_family: String,
    pub bot_tier: BotTier,             // Tier0RedactedPolicy | Tier1SnapshotSearch | Tier2NativeHostOnly
    pub requires_open_decklist: bool,  // true ONLY for Ironsmith `Opponent` without deck-catalog prior
    pub max_seats: u8,                 // 2 for Ironsmith `Opponent`; 4..8 for ForgeController / Gaussian n4 / Phase
    pub preferred_mana_mode: ManaMode, // EngineAutopay (default) or InteractiveTap
}
```

#### Step 2: `validate_deck` Pre-Flight Gate (Orchestrator $\to$ Host & Tier-1 Bots)
Before launching a game, `table-runner` sends `validate_deck` for each seat's `DeckSpec` (`main: Vec<DeckCardEntry>`, `sideboard: Vec<DeckCardEntry>`, `commanders: Vec<CardRef>`, `companion: Option<CardRef>`):
- Host returns `{ valid: bool, card_statuses: Vec<{ card: CardRef, status: Ok | UnknownCard | UnsupportedMechanics(Vec<String>) }> }`.
- Tier-1 hydrating bots optionally report `stubbed_cards: Vec<CardRef>` (cards they don't have compiled locally and will treat via printed-stats stubbing, as Gaussian `shadow` already tracks via `ShadowStats::stubbed_cards`, or refuse in Vizier if outside `CardPack`).
- **Result**: Unsupported-card games are cleanly classified (`SkippedUnsupportedCard`) before turn 1, never crashing mid-game.

#### Step 3: `new_game` (Host) & `game_start` (Bots) — Open vs. Closed Decklists & Seeding
- **Deterministic Seeding**:
  - Orchestrator generates `match_seed: u64`.
  - Host receives `host_seed = splitmix64(match_seed ^ 0x484f_5354_5345_4544)` (never disclosed to any bot!).
  - Bot $s$ receives `bot_seed = splitmix64(match_seed ^ ((s as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15)))`.
- **Decklist Disclosure (`DeckDisclosure`)**:
  - `DeckDisclosure::Open`: `game_start` to Bot $s$ carries `own_deck: DeckSpec` AND `other_decks: BTreeMap<SeatId, DisclosedDeck::Exact(DeckSpec)>` (standard tournament top-8 / Ironsmith `Opponent` / Vizier `MatchDeckContext { exact: true }`).
  - `DeckDisclosure::Closed`: `game_start` carries `own_deck: DeckSpec` and `other_decks: BTreeMap<SeatId, DisclosedDeck::CountsOnly { main_count: u32, sideboard_count: u32, commanders: Vec<CardRef> }>` (commanders in Command zone are public per CR 903.3, while 99/60-card maindeck and companion remain concealed!).

### 1.5 Timeouts, Illegal-Action Refusal & Retry Semantics
1. **Atomic Non-Mutating Refusal**: Every `DecisionPrompt` carries `(decision_seq: u64, interaction_id: String)`. If a Bot submits an answer with a mismatched `interaction_id`, malformed schema, or unsatisfied engine constraint (e.g., an illegal multi-target combination or Menace-violating blocker batch), the Host **MUST NOT mutate game state** and responds to the Orchestrator with:
   ```json
   {
     "type": "step_rejected",
     "decision_seq": 42,
     "interaction_id": "int_0042_s0",
     "reason_code": "constraint_unsatisfied",
     "detail": "Attacker o_91a0f32b11004c01 has menace and cannot be blocked by a single creature"
   }
   ```
2. **Bounded Retry Budget**:
   - The Orchestrator forwards `action_rejected` (including `reason_code`, `detail`, and remaining `retries_left`) + the unchanged `DecisionPrompt` back to the offending Bot, charging elapsed wall time against its clock (`TimeControl { bank_ms, increment_ms, max_decision_ms }`).
   - Default `max_retries_per_decision = 2`. On receipt of `action_rejected`, a Guest Bot masks out the failed candidate or invokes its Tier-0 heuristic fallback.
3. **Forfeit vs. Concede Classification**:
   - If a bot sends `DecisionAnswer::Concede`, the Host executes in-game concession (`CR 104.3a`, `CR 800.4a` in multiplayer) with `TerminalReason::Conceded`.
   - If a bot exhausts `max_retries_per_decision`, exceeds `max_decision_ms` / `bank_ms`, or exits/crashes, the Orchestrator sends `force_forfeit { seat, reason }` to the Host, recording `TerminalClassification::TechnicalForfeit { IllegalActionLimit | Timeout | ProcessCrash }` separately from `GameplayOutcome` so adapter bugs never silently masquerade as tactical losses.

---

## 2. Shared State & Redacted Observation Contract

### 2.1 Envelope & Hash-Chained Incremental Event Stream (`StreamCursor` + `SeatEventBatch`)
Snapshots alone are provably insufficient for rigorous Magic bot play:
- **Transient reveals disappear between snapshots**: If Seat 1 resolves *Brainstorm*, *Courser of Kruphix* + *Fetchland*, or *Thoughtseize* + *Draw* while Seat 0 auto-passes or lacks priority, a pre/post board diff erases the revealed card identity (`vizier/design/recipient-observation-contract.md`).
- **Hidden hand & library lineage requires ordered transitions**: Attributing a newly cast spell back to an earlier undisclosed library draw (so the bot removes that card from its remaining library posterior rather than double-counting it) requires ordered `Withdraw` / `Enter` / `Shuffle` / `ForgetRange` records (`Vizier` `HiddenLineage`, `Gaussian` `shadow::belief` `x_public_history_v1`).
- **Turn tallies & temporary shields**: Cards like *Tendrils of Agony*, *Fatal Push*, *Sheoldred*, or protection/prevention shields depend on events within the turn.

Every `choose` message delivered to Seat $v$ therefore bundles a **hash-chained `StreamCursor`**, the **contiguous `events: Vec<RedactedEvent>`** since Seat $v$'s last delivery, and the **current `observation: SeatObservation`**:

```rust
#[derive(Clone, Debug, Serialize, Deserialize)]
#[non_exhaustive]
pub struct StreamCursor {
    pub viewer: SeatId,
    /// Monotonic sequence number of the last event delivered to `viewer` (0 at game start).
    pub prev_seq: u64,
    /// New sequence number after applying `events` (`seq == prev_seq + events.len() as u64`).
    pub seq: u64,
    /// Domain-separated SHA-256 hex digest chaining `(prev_digest, seq, canonical_json(events))`.
    /// Excludes all private host RNG state, private event numbers, and hidden no-ops!
    pub digest: String,
}
```

#### Closed Redacted Event Vocabulary (`RedactedEvent`)
Events are emitted in exact CR occurrence order, **strictly held back during uncommitted announcements (CR 601.2i)** until the spell/ability commits:
```rust
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum RedactedEvent {
    TurnBegan { turn: u32, active_seat: SeatId },
    StepChanged { phase: PhaseKind, step: StepKind },
    /// Emitted for every zone transition observable in count or identity by `viewer`.
    /// When `card` is unknown to `viewer` (e.g. opponent draws from unrevealed top of library),
    /// `card`, `from_handle`, and `to_handle` are `None`, while `from` and `to` record zone + top/bottom index!
    ZoneMove {
        owner: SeatId,
        from: ZonePositionRef,
        to: ZonePositionRef,
        from_handle: Option<ObjHandle>,
        to_handle: Option<ObjHandle>,
        card: Option<CardRef>,
        reason: MoveReasonTag, // Draw, Mill, Cast, Resolve, Discard, Destroy, Sacrifice, Exile, Bounce, Put, ...
    },
    /// Explicit reveal or private look granted to `viewer` (e.g. Thoughtseize, Courser, Scry look, Miracle reveal).
    CardsObserved {
        observer_scope: ObserverScope, // PublicReveal | PrivateToViewer
        entries: Vec<ObservedCardEntry>, // { owner, zone_pos, handle: Option<ObjHandle>, card: CardRef }
    },
    /// Uniform shuffle of a library (CR 701.24a). Invalidates all positional knowledge; preserves multiset membership!
    LibraryShuffled { owner: SeatId },
    /// Partial or chosen library reorder (Scry bottom/top, Ponder, Surveil top).
    /// Non-choosers receive `known_order: None` (forgetting positions in `affected_range` without assuming uniform shuffle!).
    LibraryReordered {
        owner: SeatId,
        chooser: SeatId,
        top_count: u32,
        bottom_count: u32,
        /// Populated ONLY when `viewer == chooser` (or public).
        known_top: Option<Vec<CardRef>>,
        known_bottom: Option<Vec<CardRef>>,
    },
    SpellCastCommitted {
        caster: SeatId,
        stack_handle: ObjHandle,
        card: Option<CardRef>, // None if cast face-down (Morph/Disguise) and viewer cannot peek
        face_down: bool,
        cast_method: CastMethodTag,
        from_zone: ZoneKind,
    },
    AbilityActivatedCommitted { activator: SeatId, stack_handle: ObjHandle, source_handle: ObjHandle, ability_ordinal: Option<u32> },
    AbilityTriggeredPutOnStack { controller: SeatId, stack_handle: ObjHandle, source_handle: ObjHandle, ability_ordinal: Option<u32> },
    LifeChanged { seat: SeatId, delta: i32, new_life: i32, is_damage: bool, is_combat_damage: bool },
    DamageDealt { source_handle: ObjHandle, target: TargetRef, amount: u32, is_combat: bool, deathtouch: bool },
    CountersChanged { target: TargetRef, counter_type: String, delta: i32, new_count: u32 },
    PermanentTappedChanged { handle: ObjHandle, tapped: bool },
    FaceTurned { handle: ObjHandle, face_down: bool, card: Option<CardRef> },
    AttackersDeclared { active_seat: SeatId, attacks: Vec<DeclaredAttackFact> },
    BlockersDeclared { defending_seat: SeatId, blocks: Vec<DeclaredBlockFact> },
    ShieldOrDelayedEffectCreated {
        controller: SeatId,
        source_handle: Option<ObjHandle>,
        summary: GlobalEffectFact,
    },
    ChanceOutcome { seat: SeatId, chance_kind: ChanceKind, result: String }, // CoinFlip("heads"), DieRoll("14")
    PlayerEliminated { seat: SeatId, reason: LossReasonTag },
}
```

### 2.2 Object Identity: CR 400.7 Per-Viewer Opaque Handles (`ObjHandle`) & LKI
Raw engine slot indices, sequential global counters, and physical-card UUIDs **never** cross the wire.

#### Handle Representation & Lifecycle Rules
- **Wire Type**: `ObjHandle` is an 8-byte `u64` in Rust serialized on JSON as a fixed 18-char lowercase hex string `"o_0123456789abcdef"` (avoiding IEEE-754 $2^{53}$ precision truncation in Python/JS/jq while parsing in 10ns into `u64` in Rust/C#).
- **Rule 1 (Within-Zone Stability)**: While an object stays in a public zone (`Battlefield`, `Stack`, `Graveyard`, face-up `Exile`, `Command`) or a viewer-visible private slot (viewer's own `Hand`, or a continuously revealed card), its `ObjHandle` never changes.
- **Rule 2 (CR 400.7 Zone-Change Rotation)**: Every zone transition mints a **brand-new `ObjHandle`**. If `viewer` observes both endpoints (e.g., `Hand -> Stack` for viewer's own cast, or `Battlefield -> Graveyard` for any permanent), `RedactedEvent::ZoneMove` carries both `from_handle: Some(h_old)` and `to_handle: Some(h_new)`. If an object enters an opponent's hidden `Hand` or `Library`, `to_handle` is `None`.
- **Rule 3 (Shuffle & Concealed-Reorder Epoch Rotation)**: Every `LibraryShuffled` or unrevealed `LibraryReordered` increments the per-zone `shuffle_epoch`, invalidating all prior temporary handles for cards looked at in that zone so a card bounced, shuffled, and later looked at again receives an unlinkable handle (`H(K_viewer, engine_obj, incarnation, shuffle_epoch)`).
- **Rule 4 (Stack Abilities & Departed LKI Sources — CR 400.7 / CR 609.7a)**:
  - Stack abilities (`ActivatedAbility`, `TriggeredAbility`) receive their own `ObjHandle` on `Stack` plus `source_handle: ObjHandle`.
  - Whenever an active stack item, active continuous/prevention effect, or current `DecisionPrompt` references a `source_handle` whose object has already left its zone (e.g. *Mogg Fanatic* sacrificed to ping, or choosing a departed source for a damage prevention shield), the Host populates that `source_handle` in `observation.lki_objects: Vec<LkiObject>` with its frozen last-known characteristics, types, colors, controller, and power/toughness!

#### Zero-Core-Rewrite Handle Mapping Across All 5 Engines
| Engine | Internal Identity Model | Host Adapter Handle Derivation (Zero Core Rewrite) |
|---|---|---|
| **Vizier** | `ObjectId { slot, generation }` + `ViewerProjection` (`ViewHandle(u64)`, `projection_epoch`) | Keyed SipHash-2-4 `H(K_v, projection_epoch, ViewHandle)`. `LastKnownStore` populates `lki_objects`. |
| **Cantrip** | Strict CR 400.7 `ObjectId(u32)` (new `Obj` per zone move; `became` & `last_known`) | Reuses `cantrip_host::handles::HandleSpace` with **UI `rebind` disabled** (so visible zone moves mint fresh handles, linked via `ZoneMove`). `ZoneKindView::Gone` maps 1-to-1 to `lki_objects`. |
| **Gaussian** | `ObjRef { slot: u16, incarnation: u16 }` (`ZoneMove` increments `incarnation`) | Direct reuse of `gx_encode::view::ViewerHandles` (`H(K_v, slot, incarnation, shuffle_epoch)`), already built and verified (`#5359`). |
| **Ironsmith** | Strict CR 400.7 `ObjectId(u64)` + synthetic `ability_id >= 1 << 52` | Adapter-local table `H(K_v, ObjectId, shuffle_epoch[zone])` gated by `HiddenCardMemory` / `library_knowledge`, purged on hidden exit. |
| **Phase** | **Reuses `ObjectId(u64)` across zone changes**, incrementing `GameObject::incarnation: u64`! | Adapter keys handles by **`H(K_v, ObjectId, incarnation, shuffle_epoch)`** (`ObjectIncarnationRef`), **never** bare `ObjectId`! |

### 2.3 Hidden-Information Redaction & Anti-Leak Guarantees
1. **Opponent Hands**: Never emit per-slot objects for unrevealed opponent hand cards. Emit `hand_count: u32` plus `known_hand_cards: Vec<CardRef>` (sorted canonically by `(full_name, count)`—never by internal hand slot order!—for cards currently revealed to `viewer`).
2. **Libraries (Exact Positions + `[lo, hi]` Unordered Intervals)**:
   - Emit `library_count: u32` plus `known_library: Vec<KnownLibraryEntry>`:
     ```rust
     pub struct KnownLibraryEntry {
         pub card: CardRef,
         pub placement: KnownLibraryPlacement,
         /// Temporary handle populated ONLY while actively looking at/arranging this card or continuous top-of-library reveal.
         pub active_handle: Option<ObjHandle>,
     }
     pub enum KnownLibraryPlacement {
         /// 0 = very top card, 1 = second from top, ...
         ExactFromTop(u32),
         /// 0 = very bottom card, 1 = second from bottom, ...
         ExactFromBottom(u32),
         /// Unordered slice `[top_start, top_end)` from top (e.g. scry-bottom group or Ironsmith `[lo, hi]` `library_knowledge`,
         /// or `[0, library_count)` for Vizier `minimum_multiplicity` after a shuffle of revealed cards!).
         InTopRange { start_inclusive: u32, end_exclusive: u32 },
     }
     ```
   - Notice how `InTopRange` cleanly unifies Vizier's `minimum_multiplicity` (`[0, library_count)`), Ironsmith's `[lo, hi]` `library_knowledge`, and Gaussian/Cantrip's exact `FromTop` / `FromBottom` pins!
3. **Face-Down Permanents/Spells vs. Face-Down Exile**:
   - Battlefield/Stack (`CR 708`): `face_down: true`, `derived` shows only public face-down characteristics (`2/2` colorless creature, `Ward {2}` for Disguise/Cloak, etc.), `card: None` for opponents and `card: Some(true_card)` **iff** `viewer` has legal peek permission. Entry order (`timestamp_ordinal`) remains public per CR 708.6.
   - Exile (`CR 406.3`): `face_down: true`, `derived` empty, `card: Some(true_card)` **iff** `viewer` has inspection permission (e.g. own Foretold/Plotted card; `None` for *Bomat Courier* exile).
4. **CR 601.2i Announcement Freeze & Secret Prompt Silence**:
   - Uncommitted casts/activations (`in_flight.is_some()`) are visible **only** to `controller_seat` of the announcement.
   - Secret triggers/Inspections (e.g., deciding whether to reveal a drawn *Miracle* card, or pregame *Chancellor* reveal) never advance other seats' `StreamCursor` or expose a wait reason if declined (`"Silent"`).
5. **Mandatory Hidden-Twin Invariance Gate**:
   - For any two host states $S_1, S_2$ identical on public zones and `viewer`-entitled facts, permuting unknown library/hand cards or host RNG state MUST yield byte-identical canonical JSON for `(StreamCursor, Vec<RedactedEvent>, SeatObservation, DecisionPrompt)`.

### 2.4 Tiered State Richness (`SeatObservation`: Core Display + Semantic Rules Facts)
To enable Tier-1 snapshot-hydrating search bots (`Gaussian` `shadow`, `Vizier` `SemanticSetup`, `Phase` `phase-ai`, `Ironsmith` `Opponent`/`ForgeController`) without forcing hosts to export internal bytecode/ASTs, `SeatObservation` provides both **Core Display** and **Structured Semantic Facts**:

```rust
#[derive(Clone, Debug, Serialize, Deserialize)]
#[non_exhaustive]
pub struct SeatObservation {
    pub viewer: SeatId,
    pub turn: u32,
    pub active_seat: SeatId,
    pub priority_seat: Option<SeatId>,
    pub phase: PhaseKind,
    pub step: StepKind,
    pub passed_priority_seats: Vec<SeatId>,
    pub day_night: DayNightState,              // Neither | Day | Night
    pub extra_turns_queued: Vec<SeatId>,       // Known queued extra turns (top-first)
    /// Present ONLY for the acting controller while announcing a spell/ability (CR 601.2a-h).
    pub in_flight: Option<InFlightAnnouncement>,
    pub players: Vec<PlayerView>,
    /// Ordered TOP-FIRST (`stack[0]` resolves next!). Explicit `position_from_bottom` on each item prevents reversal bugs.
    pub stack: Vec<StackItemView>,
    /// Departed objects still referenced by stack abilities, prevention shields, or prompts (CR 400.7 / 609.7a).
    pub lki_objects: Vec<LkiObjectView>,
    /// Active global continuous/prevention/delayed-trigger facts visible to `viewer`.
    pub global_effects: Vec<GlobalEffectFact>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extensions: BTreeMap<String, serde_json::Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[non_exhaustive]
pub struct PlayerView {
    pub seat: SeatId,
    pub status: PlayerStatus,                  // Active | Lost(LossReasonTag) | Conceded
    pub controlled_by: SeatId,                 // Usually `seat`; differs under Mindslaver (CR 720)!
    pub life: i32,
    pub starting_life: i32,                    // Preserved explicitly (Vizier audit: never guess 20 vs 40!)
    pub counters: BTreeMap<String, u32>,       // "poison", "energy", "experience", "rad", "ticket"
    pub designations: Vec<PlayerDesignation>,  // Monarch, Initiative, CitysBlessing, Speed(u8), MaxSpeed, RingTemptCount(u8)
    pub mana_pool: ManaPoolView,               // Unrestricted counts + Vec<RestrictedManaUnit> with provenance/grants!
    pub hand_count: u32,
    pub library_count: u32,
    pub sideboard_count: u32,
    /// Populated ONLY when `viewer` has full hand visibility for `seat` (`seat == viewer`, Telepathy, or Mindslaver).
    pub hand: Option<Vec<ZoneObjectView>>,
    /// Canonical-sorted revealed hand cards when `hand` is `None`.
    pub known_hand_cards: Vec<CardRef>,
    pub known_library: Vec<KnownLibraryEntry>,
    pub battlefield: Vec<PermanentView>,
    pub graveyard: Vec<ZoneObjectView>,        // Bottom-to-top order (`last()` = top of graveyard)
    pub exile: Vec<ZoneObjectView>,
    pub command: Vec<ZoneObjectView>,          // Commanders (with `commander_cast_count`), Emblems, Companions
    pub commander_damage_taken: BTreeMap<ObjHandle, u32>,
    pub turn_history: TurnHistoryFacts,        // Closed CR turn-tally struct!
}
```

#### Key Semantic Fact Carriers on Objects & Stack (Why Each Exists)
1. **`PermanentView` & `ZoneObjectView`**:
   - `handle: ObjHandle`, `owner: SeatId`, `controller: SeatId`, `controlled_since_turn: u32`.
   - `card: Option<CardRef>` (printed identity if visible) + **`copiable_card: Option<CardRef>`** (if `is_copy: true`, e.g. *Clone* or *Embalm* token—lets hydrators pull true copiable base P/T & abilities!).
   - `derived: CharacteristicsView`: post-CR-613 types, supertypes, subtypes, colors, `mana_cost`, `mana_value`, `power`, `toughness`, `loyalty`, `defense`, and **parameterized `keywords: Vec<KeywordInstance>`** (`Simple("flying")` | `WithCost { name: "ward", cost: "{2}" }` | `WithQuality { name: "protection", quality: "red" }` | `WithAmount { name: "annihilator", amount: 2 }` — directly closing Gaussian `shadow::observed`'s `unstaged` parameterized-keyword gap!).
   - `modifiers_summary: Vec<ActiveModifierFact>` *(populated by Vizier, Phase, Gaussian; optional for Cantrip/Ironsmith)*: `{ layer: LayerTag, duration: DurationTag (UntilEndOfTurn | UntilNextTurnOf(SeatId) | WhileSourceOnBattlefield | ThisCombat | Perpetual), pt_delta: Option<(i32, i32)>, added_keywords: Vec<KeywordInstance>, removed_keywords: Vec<String>, granted_ability_texts: Vec<String>, source: Option<ObjHandle> }`.
     - **Graceful fallback**: When a host omits `modifiers_summary`, hydrators use Gaussian `shadow::observed`'s proven algorithm—diffing `derived` against `printed + counters + static_auras` and staging an `UntilEndOfTurn` delta! When `modifiers_summary` *is* present, multi-turn effects (*Until your next turn*, *Perpetual*) survive end-of-turn cleanup in tree search accurately!
   - `relationships`: `attached_to: Option<ObjHandle>`, `paired_with: Option<ObjHandle>`, **`linked_objects: Vec<LinkedObjectFact>`** (`ExiledWith` [Banishing Light], `Imprinted`, `ChosenPermanent` [Dauntless Bodyguard], `EncodedCipher`), `chosen_values: Vec<ChosenValueFact>` (e.g. *Cavern of Souls* `"Human"`, *Pithing Needle* `"Teferi, Time Raveler"`).
   - `combat`: `attacking: Option<AttackTargetRef>` (`Player(SeatId)` | `Planeswalker(ObjHandle)` | `Battle(ObjHandle)`), **`became_blocked: bool`** (persists after blockers die, CR 509.1h!), `blocked_by: Vec<ObjHandle>`, `blocking: Vec<ObjHandle>`, `dealt_first_strike_damage: bool`, `band_id: Option<u32>`.
   - `flags`: `tapped`, `summoning_sick`, `face_down`, `is_token`, `is_copy`, `phased_out`, `transformed`, `flipped`, `monstrous`, `renowned`, `suspected`, `saddled`, `ring_bearer`, `class_level: Option<u8>`, `unlocked_doors: Vec<u8>`, `damage_marked: u32`, `deathtouch_damage_marked: bool`.
   - **`play_permissions: Vec<PlayPermissionFact>`** on Graveyard / Exile / Library-top cards: `{ holder: SeatId, action: Cast | PlayLand | PlayOrCast, expires: DurationTag, cost_kind: Normal | Free | AltCost(String), cast_method: CastMethodTag }` — directly solving impulse-draw (*Light Up the Stage*), *Plot*, *Foretell*, *Adventure*, *Flashback*, and *Escape* visibility for hydrating bots!
2. **`StackItemView`**:
   - `handle: ObjHandle`, `position_from_top: u32`, `position_from_bottom: u32`, `kind: StackItemKind` (`Spell`, `ActivatedAbility`, `TriggeredAbility`).
   - `controller: SeatId`, `owner: SeatId`, `card: Option<CardRef>`, `source_handle: Option<ObjHandle>`, `ability_ordinal: Option<u32>`, `ability_text: Option<String>`.
   - `cast_method: Option<CastMethodTag>`, **`modes_chosen: Vec<u32>`** (ordered list preserving repeated-mode multiplicity!), `x_value: Option<u32>`, `targets: Vec<TargetBinding>`, `divisions: Vec<DivisionBinding>`, `paid_choices: Vec<PaidChoiceFact>` (`Kicked`, `Bargained`, `Offspring`, `Gift(SeatId)`, `SpreeModes`, `ConvokedWith(Vec<ObjHandle>)`).
3. **`TurnHistoryFacts` (Per-Player Closed Struct)**:
   - `lands_played: u32`, `land_play_limit: u32`, `cards_drawn: u32`, `spells_cast: u32`, `noncreature_spells_cast: u32`, `creatures_died: u32`, `nonland_permanents_entered: u32`, `life_gained: u32`, `life_lost: u32`, `combat_damage_taken: u32`, `total_damage_taken: u32`, `attackers_declared_count: u32`, `descended: bool`, `committed_crime: bool`.

---

## 3. The Decision & Action Protocol (Resolving Every Granularity Mismatch)

### 3.1 Resolution Matrix of the 7 Cross-Engine Mismatches

| Hard Conflict | Engine Landscape | Canonical `magic-table/v1` Resolution | Why Zero Core Rewrites Are Needed |
|---|---|---|---|
| **1. Staged CR 601.2 Casting vs. Atomic** | **All 5 engines** pause sequentially across modes/X/targets/costs/payment (`Vizier` 5 stages, `Cantrip` ~6, `Gaussian` 8, `Ironsmith` 24, `Phase` ~10); Vizier/Gaussian search plans whole cast edges internally. | **Staged CR 601.2 prompts** inside an `in_flight` transaction + explicit **`DecisionAnswer::Cancel`**. Multi-step search bots plan full casts locally and stream answers from a **Bot Adapter Plan Cache**. | Every host emits its natural stage prompts as-is! Bot plan cache matches `Modes`/`X`/`Targets`/`Payment` sub-prompts in $O(1)$ regardless of whether the host batches target slots (Vizier) or asks 1 slot at a time (Phase/Cantrip/Gaussian). |
| **2. Mana Payment & Auto-Pay** | `Cantrip` core has no autotapper (`PayCosts` loop, but `cantrip_ai::pay` exists!); `Ironsmith` has `ManaPaymentPlanner`; `Vizier` requires atomic `Pay`/`AutoPay`; `Phase` defaults to `Auto`; `Gaussian` has `PlayMode` (`Autopay` / `Manual`). | **Negotiated `ManaMode`**:<br>• `EngineAutopay` (default): raw priority `{T}` mana elided; engine auto-pays locked mana costs.<br>• `InteractiveTap` (opt-in): unified `Prompt::PayMana` (`ConfirmAuto` OR `ActivateSources`). | • **Cantrip Host** calls `cantrip_ai::pay` inside `cantrip-table-host` to auto-complete `PayCosts`!<br>• **Ironsmith Host** auto-confirms top `ManaPaymentPlan` (or exposes it as `suggested_plan`).<br>• **Vizier Host** buffers piecemeal `ActivateSources` in the adapter and submits one atomic `Pay(PaymentSelection)`! |
| **3. Unpayable Priority Offers** | `Cantrip` offers unpayable casts at `Priority` and cancels back; `Vizier`, `Gaussian`, `Ironsmith`, `Phase` pre-filter. | **Mandatory Host Pre-Filter** + **`CancelOnly` Rollback Safety Net**. | **Cantrip Host** filters `Priority` options through Cantrip's existing `looks_payable` helper! Rare NP-hard false positives hit `CancelOnly` -> bot adapter auto-cancels and blacklists `choice_id` for that `Priority` window. |
| **4. Combat Declarations (Batch vs. Sequential)** | `Vizier`, `Cantrip`, `Ironsmith`, `Phase` use atomic whole-combat batches; `Gaussian` core uses extendable pairs (`D16`) and **already supports both batch (`gx-server::session`) and sequential (`spellbench::combat`)**. | **Atomic Batch `DeclareAttackers` & `DeclareBlockers`** on wire, carrying full pairwise eligibility + Menace/Lure/Requirement constraints + non-mutating `step_rejected` retry. | 4 of 5 hosts are natively batch; **Gaussian Host** replays the batch under its `CR 508.1a/509.1a` undo mark (`CALLER_OVER_MARK`). Factorized neural bots (`Cantrip` `factor::Machine`, `Gaussian` `plan_combat`) factor locally and submit in **1 IPC round-trip**! |
| **5. Combat Damage (Post-Foundations vs. Blocker Order)** | `Vizier`, `Cantrip`, `Gaussian`, `Phase` use **post-Foundations CR 510.1c direct damage division**; `Ironsmith` still poses `OrderContext(blocker_order)` + `DistributeContext`. | **Post-Foundations Direct `AssignCombatDamage`** (with per-receiver `min`/`max`/`lethal_hint`/`requires_previous_lethal`), plus `OrderObjects(LegacyBlockerDamageOrder)` when `legacy_blocker_order: true`. | **Ironsmith Host** poses standard `OrderObjects` for blocker order, then sets `requires_previous_lethal: true` on `AssignCombatDamage` so every guest bot submits legal damage; **Ironsmith Bot** maps foreign `AssignCombatDamage` straight to `DistributeContext`! |
| **6. Scry / Surveil / Library Look & Dig** | `Cantrip` `DistributeCards`; `Phase` `LibraryTopArrangement`; `Ironsmith` `Partition -> Order -> Order`; `Vizier` `ChooseObject` + `stack_object` sentinel loop; `Gaussian` sequential `arrange_card`. | **Single Atomic Multi-Bucket `Prompt::ArrangeCards`** (`buckets` with ordered `top` / `bottom` / `graveyard` / `hand`). | **Vizier Host** encapsulates its `stack_object` sentinel loop inside `vizier-table-host`; **Ironsmith Host** synchronously drives `Partition -> Order(top) -> Order(bottom)` from one `ArrangeCards` answer; **Gaussian Host** replays `CHOOSE` + `DONE`. |
| **7. 153+ Prompt Kinds & Prose Labels** | `Phase` has 153 `WaitingFor`s (collapsed to 13 schemas in `ViewerInteraction`); `Cantrip` 28 `RequestKind`s; `Vizier` 18 `TypedDecision`s; `Ironsmith` 18 `DecisionContext`s; `Gaussian` 6x10 `Topic`s. | **14 Closed Typed Prompt/Answer Shapes** + **Finite Semantic Enums (`DecisionPurpose`, `ActionCode`, `IntentCode`, `RoleCode`)** + opaque `ChoiceId`s. **Zero prose parsing!** | Direct structural alignment with Phase `ViewerInteraction`, Vizier `TypedDecision`, Cantrip `PromptPayload`, Ironsmith `DecisionView`, and Gaussian `DecisionKind`. Unfamiliar card-specific mechanics still carry valid shape + `CandidateSemantic` tags! |

---

### 3.2 Deep Dive: How Multi-Step Search Bots Execute Over Staged CR 601.2 Prompts
Consider Seat 0 (running **Vizier `vizier-search`** or **Gaussian `gx-sbagent --policy search`**) playing against **Phase** or **Ironsmith** as Host. Seat 0 wants to cast *Bonecrusher Giant*'s Adventure face (*Stomp*, `{1}{R}`) targeting opponent's *Grizzly Bears* (`o_bear`):

1. **At `Priority` (`decision_seq = 10`)**:
   - Host emits `Prompt::SelectAction` (`purpose: Priority`) containing `Candidate { choice_id: "c_4", semantic: { action: CastSpell, source: Some("o_bcg"), card: Some(Stomp_CardRef), face_index: 1, cast_method: Adventure } }`.
   - Bot hydrates its local search root (`MagicEngine::from_semantic_graph` or `shadow::stage_observation`), runs multi-determinization MCTS, and picks the full cast trajectory:
     `Plan = [Cast(source="o_bcg", face=1, method=Adventure), Targets([o_bear]), Mana(AutoPay)]`.
   - Bot Adapter stores `CachedCastPlan { root_seq: 10, root_choice: "c_4", modes: [], x_values: [], targets: [TargetRef::Object("o_bear")], ... }` and immediately replies `Choose { choice_id: "c_4" }`.
2. **At `SelectTargets` (`decision_seq = 11`, `in_flight = Some("if_7")`, `can_cancel = true`)**:
   - Phase/Cantrip/Gaussian poses `Prompt::SelectTargets` with 1 slot; Vizier poses `Prompt::SelectTargets` with all slots.
   - Bot Adapter sees `in_flight == Some("if_7")`, matches `TargetCandidate` whose `target_ref == Object("o_bear")` (`choice_id: "c_1"`), and replies `Targets { slots: [{ slot_id: 0, picks: ["c_1"] }] }` **in <0.05ms with zero re-search**!
3. **At `PayMana` (only if `InteractiveTap` or ambiguous sacrificial mana; skipped completely under `EngineAutopay`!)**:
   - Bot Adapter replies `ManaPayment(ConfirmAuto)` (or matches its planned mana sources).
   - If the cast unexpectedly hits `only_cancel_legal: true` (e.g. an unpayable edge case), Bot Adapter sends `DecisionAnswer::Cancel`, adds `"c_4"` to `blacklisted_choices[seq_10]`, and re-picks at `Priority`!

---

### 3.3 The Complete Closed Prompt & Answer Schema (14 Variants)

Every prompt envelope has the exact same outer structure:
```rust
#[derive(Clone, Debug, Serialize, Deserialize)]
#[non_exhaustive]
pub struct DecisionPrompt {
    pub decision_seq: u64,
    pub interaction_id: String,
    /// Player object whose game decision this is (CR 102.1).
    pub affected_seat: SeatId,
    /// Agent seat authorized to submit the answer (differs from `affected_seat` under Mindslaver CR 720!).
    pub controller_seat: SeatId,
    pub slot_kind: PromptSlotKind,          // Normal | SimultaneousMulligan | SimultaneousOpeningBottom
    /// Machine-readable rules reason for this prompt — NEVER prose!
    pub purpose: DecisionPurpose,
    /// Originating spell/permanent/ability handle (looked up in `observation` or `observation.lki_objects`).
    pub source_handle: Option<ObjHandle>,
    pub source_card: Option<CardRef>,
    /// True during uncommitted CR 601.2a-h announcements (before irreversible reveal/shuffle).
    pub can_cancel: bool,
    /// True when no forward completion exists and the bot MUST submit `DecisionAnswer::Cancel`.
    pub cancel_only: bool,
    pub spec: PromptSpec,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extensions: BTreeMap<String, serde_json::Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "answer_kind", content = "data", rename_all = "snake_case")]
#[non_exhaustive]
pub enum DecisionAnswer {
    Submit {
        interaction_id: String,
        payload: AnswerSpec,
    },
    /// Rolls back current `in_flight` announcement (valid iff `prompt.can_cancel == true`).
    Cancel {
        interaction_id: String,
    },
    /// Immediate game concession by `controller_seat` (for itself, never for a Mindslaver-controlled opponent per CR 720.5b!).
    Concede,
}
```

#### The 14 Closed `PromptSpec` $\leftrightarrow$ `AnswerSpec` Variants

| # | `PromptSpec` Variant | Key Fields & Constraints | Matching `AnswerSpec` | Primary `DecisionPurpose`s Covered |
|---|---|---|---|---|
| **1** | **`SelectAction`** | `options: Vec<ActionOption>` (`choice_id`, `semantic: CandidateSemantic`) | `Choose { choice_id }` | `Priority`, `MulliganKeepOrToss`, `PlayOrDraw`, `OptionalMayTrigger`, `OptionalMayEffect`, `OptionalCost` (`Kicker`/`Bargain`/`Splice`/`Miracle`/`Madness`), `UnlessPayChoice`, `ChooseReplacement` (apply 1 next, CR 616.1), `ChooseCastVariant` |
| **2** | **`SelectModes`** | `modes: Vec<ModeOption>` (`choice_id`, `ordinal`, `max_picks`, `cost_delta`, `intents`), `min_total`, `max_total`, `budget: Option<u32>` | `Modes { picks: Vec<ChoiceId> }` | `AnnounceModes` (CR 601.2b, Escalate, Spree, Entwine, Confluence repeated modes, Pawprint budget) |
| **3** | **`ChooseNumber`** | `variables: Vec<NumberVarSpec>` (`var_id`, `role`, `min: i32`, `max: i32`, `suggested`) | `Numbers { values: Vec<i32> }` | `AnnounceX` (single `{X}` or multi-X `{X}{Y}`), `PayLifeAmount`, `ChooseNumberEffect` |
| **4** | **`SelectTargets`** | `slots: Vec<TargetSlotSpec>` (`slot_id`, `intent: IntentCode`, `min`, `max`, `candidates: Vec<TargetOption>`), `relations: Vec<TargetRelationRule>` | `Targets { slots: Vec<TargetSlotPick> }` | `AnnounceTargets` (CR 601.2c, 1-slot-at-a-time OR multi-slot batch), `RetargetSpell`, `TriggerTargets` |
| **5** | **`AssignAmounts`** | `purpose: AmountPurpose`, `receivers: Vec<AmountReceiverSpec>` (`choice_id`, `target`, `min`, `max`), `min_total`, `max_total`, `exact_total` | `Amounts { assignments: Vec<{ choice_id, amount }> }` | `DivideDamage` (CR 601.2d), `DivideCounters`, `RemoveCountersCost`, `DistributeLife`, `PayEnergy` |
| **6** | **`PayMana`** | `cost_remaining`, `suggested_plan: Option<Vec<ManaTapStep>>`, `sources: Vec<ManaSourceOption>`, `pool_units`, `pip_options`, `can_confirm_auto` | `Mana(ManaAnswer)` (`ConfirmAuto` \| `ActivateSources` \| `SpendPool` \| `ChoosePip`) | `PayManaCost` (`InteractiveTap` mode, sacrificial mana confirmation, hybrid/Phyrexian pip election) |
| **7** | **`SelectObjects`** | `candidates: Vec<ObjectOption>` (`choice_id`, `handle`, `zone`, `card`, `role`), `constraint: SelectionConstraint` (`Count` \| `Aggregate` \| `EngineValidated`), `fail_to_find_allowed: bool` | `Objects { choice_ids: Vec<ChoiceId> }` | `OpeningHandBottom`, `CleanupDiscard`, `EffectDiscard`, `SacrificeCost`, `SacrificeEffect`, `ExileCost` (Delve/Escape/Craft), `TapCost` (Convoke/Crew/Saddle/Harmonize), `SearchLibrary`, `KeepLegend`, `Proliferate`, `Behold`, `ChooseAsEnters`, `SoulbondPair` |
| **8** | **`ArrangeCards`** | `cards: Vec<LookedCard>` (`handle`, `card`), `buckets: Vec<ArrangeBucketSpec>` (`bucket_id`, `destination`, `ordered: bool`, `min`, `max`), `partition_all: bool` | `Arrange { buckets: Vec<{ bucket_id, cards: Vec<ObjHandle> }> }` | `Scry`, `Surveil`, `ReorderLibraryTop` (Ponder), `LookAndDistribute` (Impulse/Anticipate/Collected Company), `SplitIntoPiles` (Fact or Fiction) |
| **9** | **`OrderObjects`** | `items: Vec<OrderItem>` (`choice_id`, `handle`, `source_handle`, `intents`, `summary`), **`convention: FirstResolvesFirst`** | `Order { choice_ids: Vec<ChoiceId> }` | `OrderSimultaneousTriggers` (CR 603.3b — index 0 resolves **first**!), `OrderReplacements`, `OrderCostReductions`, `LegacyBlockerDamageOrder`, `OrderGraveyard` |
| **10** | **`DeclareAttackers`** | `attackers: Vec<AttackerSpec>` (`attacker`, `targets: Vec<AttackTargetOption>`, `must_attack`, `has_banding`), `requirements`, `allow_bands: bool` | `Attackers { attacks: Vec<{ attacker, target }>, bands: Vec<Vec<ObjHandle>> }` | `DeclareAttackers` (CR 508.1 — supports Players, Planeswalkers, Battles, combat taxes, and Bands) |
| **11** | **`DeclareBlockers`** | `blockers: Vec<BlockerSpec>` (`blocker`, `valid_attackers`, `max_attackers`, `must_block`), `attacker_constraints` (`min_blockers` for Menace, `max_blockers`) | `Blockers { blocks: Vec<{ blocker, attackers: Vec<ObjHandle> }> }` | `DeclareBlockers` (CR 509.1) |
| **12** | **`AssignCombatDamage`** | `sources: Vec<CombatDamageSourceSpec>` (`source`, `total_damage`, `deathtouch`, `trample`, `can_assign_unblocked`, `receivers` with `min`/`max`/`lethal_hint`/`requires_previous_lethal`) | `CombatDamage { sources: Vec<SourceDamageSplit> }` | `AssignCombatDamage` (Post-Foundations CR 510.1c + Ironsmith constrained compatibility) |
| **13** | **`ChooseValue`** | `domain: ValueDomain` (`Color`, `ManaColor`, `BasicLandType`, `CreatureType`, `CardType`, `CardName`, `CounterType`, `DungeonRoom`, `PileIndex`, `OddOrEven`, `CoinCall`), `options: Vec<ValueOption>`, `allow_arbitrary_in_domain: bool` | `Value { choice: ValuePick }` (`ChoiceId(id)` \| `Text(String)`) | `ChooseColor` (Protection/Shields!), `ChooseCreatureType` (Cavern of Souls), `NameACard` (Pithing Needle / Meddling Mage — `options` pre-populated with relevant visible + decklist names!), `VentureRoom`, `ChoosePile` |
| **14** | **`DeckPartition` & `LoopShortcut`** *(Phase 2/3)* | `DeckPartition { pool, min_main, max_main }` (Bo3 Sideboarding); `LoopShortcut` / `LoopShortcutReply` (CR 733.2, gated by capability) | `Sideboard { main_counts }` \| `Shortcut { ... }` | `BetweenGamesSideboard` (CR 100.4a), `ProposeLoopShortcut` / `RespondToLoopShortcut` (CR 733.2) |

#### Machine-Readable `CandidateSemantic` (Zero Prose Parsing Guarantee)
Every `ActionOption`, `ModeOption`, `TargetOption`, `ObjectOption`, and `ValueOption` carries structured semantic metadata modeled on Phase's `InteractionActionCode` + `InteractionIntentCode` and SpellBench v2's `semantic`:
```rust
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct CandidateSemantic {
    pub action: Option<ActionCode>,           // PassPriority, PlayLand, CastSpell, ActivateAbility, Crew, Equip, TurnFaceUp, UnlockDoor, Foretell, Plot, ...
    pub cast_method: Option<CastMethodTag>,   // Normal,BackFace,Adventure,Omen,Flashback,Escape,Foretell,Plot,Madness,Miracle,Ninjutsu,FreeCopy, ...
    pub source_handle: Option<ObjHandle>,
    pub card: Option<CardRef>,
    pub ability_ordinal: Option<u32>,
    pub target: Option<TargetRef>,
    pub intents: Vec<IntentCode>,             // Damage, Destroy, Counter, Draw, Discard, Buff, Debuff, GainLife, LoseLife, Mill, Sacrifice, Return, Exile, Tap, Untap, Attach, Copy, GainControl, PreventDamage
    pub boolean_value: Option<bool>,          // true = Yes/Keep/Accept/Pay, false = No/Mulligan/Decline
    pub destination: Option<ZoneDestination>, // LibraryTop, LibraryBottom, Hand, Graveyard, Exile, Battlefield
    pub mana_cost_hint: Option<String>,
    pub life_cost_hint: Option<i32>,
    /// Strictly for human debugging/logs; bots MUST NOT read or regex-match `debug_label`!
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub debug_label: Option<String>,
}
```
Even on a novel card mechanic (`purpose = Other("x_custom_mechanic")`), `PromptSpec` defines the exact legal combinatorial response, and `CandidateSemantic` tells any Tier-0 or Tier-1 bot whether each option destroys, buffs, draws, sacrifices, pays life, or declines!

---

### 3.4 Mid-Resolution Prompts & Honest Guest-Bot Capability Tiers

No Magic engine in existence can deserialize a foreign engine's mid-resolution stack closure (e.g. step 3 of *Cryptic Command* or mid-*Warp World* resolution) into its own native execution interpreter (`Cantrip` `agenda: Vec<Frame>`, `Gaussian` bytecode `FrameResolve` PC, `Vizier` closure continuations, `Phase` `ResolutionFrame`, `Ironsmith` `ExecutionStack`). Pretending otherwise leads to massive, brittle rewrites.

Instead, `magic-table/v1` explicitly defines **three Guest Bot Capability Tiers**, leveraging the pattern **already proven in production by Gaussian's `gx-sbagent` (`gx-server::shadow`)**:

| Tier | Architecture | How Top-Level Decisions (`Priority`, `DeclareAttackers`, `DeclareBlockers`, `Mulligan`) Run | How Mid-Resolution / Sub-Prompts (`ArrangeCards`, `SelectObjects`, `ChooseValue`, `OrderObjects`) Run | Concrete Bots Across the 5 Repos |
|---|---|---|---|---|
| **Tier 0: Pure Redacted-State Bot** | Consumes `(SeatObservation, SeatEventBatch, DecisionPrompt)` directly (or via a stateless feature encoder + local factorizer). Zero engine simulation required! | Direct neural policy/value forward pass, LLM prompt evaluation, or fast tactical heuristic over `SeatObservation` + `PromptSpec`. | Handled natively by the **exact same** neural factorizer / heuristic scorer across all 14 `PromptSpec`s! | • **Cantrip** Neural Policy-Only (`cantrip-obs` + `factor::Machine` + `Evaluator`)<br>• **Cantrip** C# `TacticalPlay` (`dotnet`)<br>• **Gaussian** `Hbot`, `Heuristic`, `gxnet/2` policy-only<br>• **Phase** `phase-llm`<br>• **Ironsmith** `Basilisk`/`Reader` feature-only |
| **Tier 1: Snapshot-Hydrating Search + Semantic Fallback** | Folds `RedactedEvent`s into a persistent per-game Belief Tracker (`BeliefState` / `RecipientKnowledge`); at clean decision roots (`in_flight == None`, no mid-resolution frame), stages `1..N` determinized worlds into its native engine and runs tree search! | **Full native IS-MCTS / Minimax / Beam Search** (`gx-search`, `vizier-search`, `phase-ai`, `ironsmith::Opponent`/`ForgeController`) + cached multi-step cast plan streamed across CR 601.2 sub-prompts! | Detects mid-resolution prompt (`purpose` not a top-level root and not matching `CachedCastPlan`) $\to$ runs **1-step synthetic mutation + value head (`shadow::choice_eval` / `MaterialEvaluator`) or native tactical heuristic** over `CandidateSemantic` + `LookedCard`s! Also records chosen protection colors (`shields::note`)! | • **Gaussian** `gx-sbagent` (`gx-server::shadow` + `SearchDecider` IS-MCTS) — **already built!**<br>• **Vizier** `vizier-search` (`belief_mcts` / `belief_minimax` via `SemanticSetup` + `VizierChoiceFallback`)<br>• **Phase** `phase-ai` (hydrated `GameState` + `determinize_opponents` + existing tactical sub-evaluators)<br>• **Ironsmith** `ForgeController` (all modes) & `Opponent` (2-seat `DeckDisclosure::Open`, or catalog-inferred deck) |
| **Tier 2: Native Host-Coupled Search** | Directly forks live authoritative host memory (`Game::fork_for_search` with function-pointer closures & full internal `Game::log`). Cannot hydrate foreign snapshots. | Full native tree search when **Host == Same Engine** (via deterministic seed-mirroring or host-coupled session). | Full native tree search through mid-resolution frames. | • **Cantrip** `cantrip-ai::search` (PUCT / SO-ISMCTS) & `issearch` (GT-CFR+) *(plays in Table when Cantrip is Host, while Cantrip's Tier-0 Neural Policy & C# `TacticalPlay` represent Cantrip on all 4 foreign hosts!)* |

---

## 4. Per-Engine Adapter Blueprint & Effort / Friction Matrix

Every engine gets **one isolated edge crate** (or two small binaries: `<engine>-table-host` and `<engine>-table-bot`) depending on `magic-table-proto` + `magic-table-catalog`. **Zero files inside core rules crates are modified.**

### 4.1 Vizier (`crates/vizier-table` — Apache-2.0 or workspace license)
- **Core Rewrites**: **0**. Enforces `#![forbid(clippy::wildcard_enum_match_arm)]` across all `magic-table-proto <-> vizier` mapping modules per `AGENTS.md`.
- **Host Adapter (`vizier-table-host`)**:
  - **Reused Components**: `MagicEngine`, `ViewerProjection` (`ViewHandle`, `projection_epoch`), `PlayerView` (`MagicClientState`, `RecipientCheckpoint`, `PlayerEvaluationFacts`), `MagicEngine::recipient_knowledge_batch` (drives `RedactedEvent` knowledge moves/shuffles/reveals directly!), `CardPack` (`oracle_id` + `name` validation).
  - **Quirks Bridged in Adapter**:
    1. *Scry / Surveil Sentinel Loop*: When `MagicEngine` emits sequential `ChooseObject` decisions using `stack_object` as the stop sentinel, `vizier-table-host` inspects the looked-at cards, emits a single `Prompt::ArrangeCards` (`Scry` or `Surveil`), and synchronously feeds the chosen `ObjHandle`s + `stack_object` sentinel into `MagicEngine` before returning the next external prompt.
    2. *Trigger Order Direction*: Vizier's `TriggerOrder` lists triggers bottom-to-top (stack insertion order); `vizier-table-host` reverses the list on outbound/inbound so wire `OrderObjects` obeys `FirstResolvesFirst`.
    3. *Atomic `Payment` vs `InteractiveTap`*: Under `ManaMode::EngineAutopay`, `vizier-table-host` auto-submits `AutoPay` once modes/X/targets/optional-costs finish (pausing only if sacrificial mana sources need `SelectObjects`). Under `ManaMode::InteractiveTap`, `vizier-table-host` buffers `ActivateSources` picks in an adapter struct and submits one atomic `Pay(PaymentSelection)` to `MagicEngine`.
- **Guest Bot Adapter (`vizier-table-bot` — Tier 1)**:
  - **Reused Components**: `RecipientKnowledge` accumulator (fed from `RedactedEvent`s: `ZoneMove`, `LibraryShuffled`, `LibraryReordered`, `CardsObserved`), `RecipientHypothesisSource::sample_root` (including Dirichlet-multinomial belief for `DeckDisclosure::Closed`), `MagicEngine::from_semantic_graph_with_bindings` (`SemanticSetup`), `vizier-search` (`belief_mcts` / `belief_minimax`), `MaterialEvaluator`.
  - **Quirks Bridged in Adapter**:
    1. Translates `SeatObservation` into `SemanticReferenceGraph` + `RecipientKnowledge` at top-level `Priority`, `DeclareAttackers`, `DeclareBlockers`, and `Mulligan` (for games whose visible/deck cards exist in Vizier's `CardPack`).
    2. Bundles `SimulationDecision { steps }` into `CachedCastPlan` and streams individual answers across foreign hosts' staged CR 601.2 prompts (`1-slot-at-a-time` targets in Phase/Cantrip/Gaussian).
    3. Adds a ~350-LOC `VizierChoiceFallback` module using `MaterialEvaluator` deltas + `IntentCode` heuristics for foreign mid-resolution prompts (`ArrangeCards`, `SelectObjects`, `ChooseValue`, `OrderObjects`) where a foreign host has no resumable Vizier closure continuation.

### 4.2 Cantrip (`crates/cantrip-table` + optional `dotnet/Cantrip.TableBot`)
- **Core Rewrites**: **0**.
- **Host Adapter (`cantrip-table-host`)**:
  - **Reused Components**: `cantrip_host::Session`, `cantrip_host::handles::HandleSpace`, `cantrip_host::view` / `events` / `prompt` / `answer`, `cantrip_engine::visibility` (`deferred` CR 601.2i freeze & `"Silent"` secret-prompt hiding), **`looks_payable`**, **`cantrip_ai::pay`**, `magic-table-catalog` (for `name -> CardRef` with `oracle_id` + `layout`).
  - **Quirks Bridged in Adapter**:
    1. *CR 400.7 Handle Freshness*: Calls `HandleSpace` without `rebind` on visible zone changes so every new `ObjectId(u32)` receives a fresh `ObjHandle`, emitting `(from_handle, to_handle)` on `RedactedEvent::ZoneMove`. Maps `ZoneKindView::Gone` directly to `observation.lki_objects`.
    2. *Unpayable Priority Actions*: Pre-filters `Priority` options through `looks_payable` before building `Prompt::SelectAction`.
    3. *Auto-Tapper in `EngineAutopay` Mode*: Wraps `PayCosts { mana_abilities: true | false }` with **`cantrip_ai::pay`**, automatically tapping lands and spending pool mana inside `cantrip-table-host` so guest bots never see manual `PayCosts` loops unless `ManaMode::InteractiveTap` was requested!
- **Guest Bot Adapters (`cantrip-table-bot` [Rust Tier 0] & `Cantrip.TableBot` [C# Tier 0] + Tier 2 Native)**:
  - **Rust Tier 0 (`cantrip-obs` Neural Policy)**: Zero `cantrip-engine` dependency! Maps `(SeatObservation, RedactedEvent, DecisionPrompt)` $\to$ `cantrip_obs::Observation` + `Ask` (sorting objects into `cantrip-obs`'s canonical zone/name index order), drives `cantrip_obs::factor::Machine` token-by-token through the neural `Evaluator`, and emits the completed `AnswerSpec` (including batch `DeclareAttackers`/`DeclareBlockers`/`ArrangeCards`!). Uses `cantrip-table-bot`'s greedy mana solver if `PayMana` is ever posed.
  - **C# Tier 0 (`TacticalPlay`)**: Thin stdio NDJSON wrapper translating `SeatObservation` + `DecisionPrompt` into `Cantrip.Protocol.PlayerView` + `PromptPayload`; runs in ~1ms/decision across all 5 hosts.
  - **Rust Tier 2 (`cantrip-ai::search` PUCT/SO-ISMCTS)**: Available when Cantrip is Host (via `cantrip-host` session mirror).

### 4.3 Gaussian (`crates/gx-server/src/table` or `crates/gx-table`)
- **Core Rewrites**: **0** (`gx-state`, `gx-view`, `gx-core`, `gx-prog` remain 100% `#![no_std]`, zero-alloc, `#![forbid(unsafe_code)]`; adapter lives in `alloc`-enabled edge crate alongside `gx-server::spellbench` and `gx-server::shadow`).
- **Host Adapter (`gx-table-host`)**:
  - **Reused Components**: `gx_state::store::{n2, n4}`, `gx_encode::view::{SeatView, ViewerHandles}`, `gx_policy::mode::PlayMode` (`RL_AUTOPAY` / `MANUAL`), `gx_bench::real_cmdr::link::Pool` (`RealCatalog`), `gx-server::session` undo-mark combat batch replay (`CALLER_OVER_MARK`).
  - **Quirks Bridged in Adapter**:
    1. *Batch Combat & `ArrangeCards` over Single-Pick Core*: Reuses `gx-server::session`'s open CR 508.1a / 509.1a undo marks (`CALLER_OVER_MARK`) to validate and commit whole `DeclareAttackers` and `DeclareBlockers` batches atomically (returning `step_rejected(constraint_unsatisfied)` and rolling back to the mark on an illegal Menace/Lure batch!). Similarly buffers `Topic::Arrange` / `TriggerOrder` single picks into atomic `Prompt::ArrangeCards` / `Prompt::OrderObjects`.
    2. *Modifier Facts Export*: Exports `SeatView::extra.continuous_effects` directly into `ActiveModifierFact`s!
- **Guest Bot Adapter (`gx-table-bot` — Tier 0 `Hbot`/`gxnet` & Tier 1 `shadow` IS-MCTS)**:
  - **Reused Components**: **`gx-server::shadow` is already 90% of `gx-table-bot`!** Reuses `ShadowPolicy`, `StagedState`, `BeliefState` (upgraded directly from `x_public_history_v1` to `RedactedEvent`), `shadow::redeal`, `shadow::observed`, `shadow::shields`, `shadow::choice_eval`, `SearchDecider`, and `ShadowPolicy::plan_combat`.
  - **Improvements Gained Immediately from `magic-table/v1`**:
    - `CardRef` (`oracle_id` + `face_index` + `CardLayout::TokenCopy`) eliminates all `"A // B"` and embalmed-token string guessing in `shadow`!
    - Batch `DeclareAttackers`/`DeclareBlockers` emits `ShadowPolicy::plan_combat`'s `CombatPlan` in 1 step instead of substeps.
    - Parameterized `KeywordInstance`, `play_permissions`, `TurnHistoryFacts`, and `GlobalEffectFact` shields directly eliminate `shadow`'s previously lossy snapshot blind spots.

### 4.4 Ironsmith (`crates/ironsmith-table`)
- **Core Rewrites**: **0** (isolated subprocess per match cleanly encapsulates `ironsmith-core/src/ids.rs` global atomics; zero `manabrew-protocol` AGPL dependency).
- **Host Adapter (`ironsmith-table-host`)**:
  - **Reused Components**: `ironsmith-web-session::WasmGame` (**compiled natively on `x86_64-unknown-linux-gnu` as an `rlib`**, reusing the exact pause/resume `DecisionCapture` + `PendingReplayAction` architecture that powered `manabrew_compat.rs`!), `DerivedGameView`, `HiddenCardMemory`, `library_knowledge` (`[lo, hi]` intervals $\to$ `KnownLibraryPlacement::InTopRange`), `ManaPaymentPlanner`, `magic-table-catalog` (`CardRef` enrichment).
  - **Quirks Bridged in Adapter**:
    1. *Mana Payment*: Under `ManaMode::EngineAutopay`, auto-submits `Confirm { plan_id, request_hash }` on `ManaPaymentPlanner`'s top-ranked plan (unless life/sacrifice choices are required); under `InteractiveTap`, exposes the plan as `PayMana::suggested_plan`.
    2. *Multi-Step Scry/Surveil (`Partition -> Order -> Order`)*: Coalesces `PartitionContext` into `Prompt::ArrangeCards` and synchronously auto-answers the follow-up `OrderContext(top)` and `OrderContext(bottom)` inside the adapter.
    3. *Multi-Card Discard/Exile Costs (1-card-per-step)* & *Hybrid/Phyrexian Pips*: Emits `SelectObjects { min: 1, max: 1 }` / `PayMana(ChoosePip)` per stage (handled seamlessly by every guest bot!).
    4. *Legacy Blocker Damage Order*: Advertises `legacy_blocker_order: true`; maps `OrderContext(damage_assignment_order)` to `Prompt::OrderObjects { purpose: LegacyBlockerDamageOrder }` and stamps `requires_previous_lethal: true` + `lethal_hint` on `Prompt::AssignCombatDamage`.
- **Guest Bot Adapter (`ironsmith-table-bot` — Tier 1 `ForgeController` & `Opponent`)**:
  - **Reused Components**: `CardRegistry::get(&card_ref.face_name)`, `ironsmith-duel-ai::ForgeController` (multi-seat, works under both `Open` and `Closed` decklists!), `ironsmith-duel-ai::Opponent` (`Agent` + `Basilisk` + `Reader` rules-text MLP + Ace determinized rollouts; active in 2-seat `DeckDisclosure::Open`, or with catalog-inferred opponent deck in `Closed`).
  - **Quirks Bridged in Adapter**:
    1. Builds a synthetic `ironsmith::GameState` snapshot at top-level `Priority`, `DeclareAttackers`, and `DeclareBlockers` (populating zones, battlefield flags, counters, attachments, continuous-effect P/T & keyword grants, stack entries, and `library_knowledge`), running `Opponent` or `ForgeController`.
    2. Routes mid-resolution prompts (`ArrangeCards`, `SelectObjects`, `ChooseValue`, `OrderObjects`, `AssignCombatDamage`) directly to `ForgeController`'s modular non-simulating decision evaluators.

### 4.5 Phase (`crates/phase-table` — Pure `Apache-2.0`)
- **Core Rewrites**: **0** (and completely replaces the AGPL `crates/manabrew-compat` leaf for cross-engine bot play!).
- **Host Adapter (`phase-table-host`)**:
  - **Reused Components**: `phase_engine::GameState`, `visibility::{filter_state_for_viewer, filter_events_for_viewer}`, **`game::interaction` / `types::interaction::ViewerInteraction`** (which *already* maps all 153 `WaitingFor` states into closed schemas, `InteractionActionCode`, `InteractionIntentCode`, `InteractionRoleCode`, `authorized_submitters`, and `CastPaymentMode::Auto`!).
  - **Quirks Bridged in Adapter**:
    1. **`(ObjectId, incarnation)` CR 400.7 Handle Map**: Since Phase reuses `ObjectId(u64)` across zone transitions and increments `GameObject::incarnation: u64`, `phase-table-host` keys its `ViewerHandles` table strictly by `(ObjectId, incarnation, shuffle_epoch)`—guaranteeing zero cross-zone or cross-shuffle ID leakage!
    2. *Full Combinatorial Combat Validation*: Bypasses `legal_actions()`'s heuristic combat subset sampler; builds `Prompt::DeclareAttackers` and `Prompt::DeclareBlockers` from `ViewerInteraction`'s `Relations` edges and validates submitted batches directly through `GameState::apply()`.
    3. *Modifier Facts*: Projects `TransientContinuousEffect`s directly into `ActiveModifierFact`s.
- **Guest Bot Adapter (`phase-table-bot` — Tier 0 `phase-llm` & Tier 1 `phase-ai`)**:
  - **Tier 0 (`phase-llm`)**: Already operates purely over redacted state + candidate list—adapts in `~300 LOC` across all 14 `PromptSpec`s!
  - **Tier 1 (`phase-ai`)**: Hydrates a clean `phase_engine::GameState` at top-level `Priority` / `Combat` / `Mulligan`, enables `determinize_opponents` with `determinization_samples = 8` (**fixing two existing caveats in `phase-table-bot` wrapper**: shuffling the AI's *own* unpinned library slots as well as opponents', and populating opponent `deck_pools` from `DisclosedDeck::Exact` or posterior inference!), and routes mid-resolution prompts to `phase-ai`'s non-simulating tactical scorers.

### 4.6 Effort & Friction Summary Matrix

| Engine | Core Rules Changes | Host Adapter Est. LOC | Bot Adapter Est. LOC | Host Friction Level & Key Bridge | Guest Bot Tier(s) on Foreign Hosts |
|---|---:|---:|---:|---|---|
| **Vizier** | **0** | `~1,800` | `~1,600` | **Low-Med**: Coalesce scry `stack_object` sentinel loop $\to$ `ArrangeCards`; buffer `InteractiveTap` $\to$ atomic `Pay`; reverse trigger order to `FirstResolvesFirst`. | **Tier 1**: `vizier-search` (`belief_mcts`/`minimax` via `SemanticSetup` + `VizierChoiceFallback`). *(Scoped to `CardPack` cards.)* |
| **Cantrip** | **0** | `~1,600` | `~1,400` (Rust) + `~900` (C#) | **Low**: Disable handle `rebind`; filter `Priority` with `looks_payable`; wrap `PayCosts` with `cantrip_ai::pay`; enrich `CardRef` via `magic-table-catalog`. | **Tier 0**: Rust `cantrip-obs` Neural Policy (`factor::Machine`) & C# `TacticalPlay` (~24.7k cards!). *(PUCT search is Tier 2 native-host.)* |
| **Gaussian** | **0** (`no_std` untouched) | `~1,300` | `~900` (extends `shadow`) | **Very Low**: `gx-spellbench` + `ViewerHandles` + undo-mark batch combat (`CALLER_OVER_MARK`) already exist! | **Tier 0**: `Hbot` / `gxnet/2` policy.<br>**Tier 1**: `gx-sbagent` (`shadow` IS-MCTS + `choice_eval`) — **already proven!** |
| **Ironsmith** | **0** (subprocess isolates atomics) | `~1,900` | `~1,700` | **Medium**: Wrap native `rlib` `WasmGame`; coalesce `Partition -> Order` scry; auto-confirm `ManaPaymentPlanner`; emit `LegacyBlockerDamageOrder` + lethal constraints. | **Tier 1**: `ForgeController` (all modes) & `Opponent` (`Basilisk` + `Reader` + Ace rollouts on 2p open-deck). |
| **Phase** | **0** (replaces AGPL `manabrew-compat`) | `~1,400` | `~1,500` | **Very Low**: `ViewerInteraction` already collapses 153 `WaitingFor`s into closed schemas! Just key handles on `(ObjectId, incarnation)`. | **Tier 0**: `phase-llm`.<br>**Tier 1**: `phase-ai` (hydrated `GameState` + own-library-shuffled determinization). |

---

## 5. Phased Implementation & Conformance Verification Roadmap

### Phase 0: Shared Crate, Dual-Transport & Server/Runner Foundation (`Week 1`)
Deliver standalone `Apache-2.0` workspace `magic-table` (zero engine dependencies):
1. **`magic-table-proto`**: Wire types (`CardRef`, `ObjHandle`, `StreamCursor`, `RedactedEvent`, `SeatObservation`, 14 `PromptSpec`/`AnswerSpec` pairs, `CandidateSemantic`, local & remote WebSocket session messages, canonical JSON SHA-256 digester).
2. **`magic-table-catalog`**: Embedded Scryfall Oracle lookup (`full_name`, `face_name`, `face_index`, `layout`, `oracle_id`) + decklist normalizer.
3. **`magic-table-transport`**: Shared `Transport` trait with `StdioNdjsonTransport` (local pipes) and `WebSocketTransport` (RFC 6455 JSON text frames + `TCP_NODELAY` + frame size enforcement + ping/pong keepalive).
4. **`table-runner` & `table-server`**:
   - `table-runner`: Local subprocess supervisor, NDJSON multiplexer, `validate_deck` preflight matrix, chess clocks, non-mutating retry loop, archival match & hash-chain recorder.
   - `table-server`: Online HTTP + WebSocket server hosting any `magic-table` Host engine so remote bots (and spectators) can join tables over `wss://`, authenticate via seat tokens, and resume cleanly across transient disconnects via `StreamCursor`.
5. **`magic-table-botkit`**: Shared reusable utilities for Guest Bots:
   - `BeliefTracker`: Reference `RedactedEvent` consumer maintaining known opponent hand cards, exact/range library pins, hidden draw lineage attributions, and `TurnHistoryFacts`.
   - `CastPlanCache`: Reusable multi-step CR 601.2 staged-prompt matcher + `Cancel` blacklist helper.
   - `SequentialCombatFactorizer`: Optional local factorizer turning batch `DeclareAttackers` / `DeclareBlockers` prompts into sequential single-creature picks for factorized neural networks.
   - `BotClient`: One-line helper letting any bot run identically as a local stdio subprocess (`--stdio`) or connect remotely to a hosted `table-server` (`--connect wss://... --token ...`).

### Phase 1: MVP 2-Player Open-Decklist Constructed Matrix (`Weeks 2–4`)
- **Profile**: `seats = 2`, `DeckDisclosure::Open`, `ManaMode::EngineAutopay`, `CombatDamageMode::Manual` (single-receiver auto-elided), 12 core `PromptSpec`s (`SelectAction`, `SelectModes`, `ChooseNumber`, `SelectTargets`, `AssignAmounts`, `SelectObjects`, `ArrangeCards`, `OrderObjects`, `DeclareAttackers`, `DeclareBlockers`, `AssignCombatDamage`, `ChooseValue`) + `Cancel` + `Concede`.
- **Order of Bring-Up**:
  1. **Gaussian** (`gx-table-host` + `gx-table-bot`) & **Phase** (`phase-table-host` + `phase-table-bot`): Fastest bring-up (`ViewerHandles`/`shadow` and `ViewerInteraction` already match 90% of the contract); immediately validates cross-engine play!
  2. **Cantrip** (`cantrip-table-host` with `looks_payable` + `cantrip_ai::pay`, and `cantrip-table-bot` over `cantrip-obs` + `TacticalPlay`).
  3. **Vizier** (`vizier-table-host` coalescing scry sentinel loop + `#![forbid(clippy::wildcard_enum_match_arm)]`, and `vizier-table-bot` over `SemanticSetup` + `VizierChoiceFallback`).
  4. **Ironsmith** (`ironsmith-table-host` over native `WasmGame` + `ManaPaymentPlanner`, and `ironsmith-table-bot` over `ForgeController` / `Opponent`).
- **Deliverable**: Automated **$5 \times 5 = 25$ Host $\times$ Guest Round-Robin Tournament** over a curated shared Constructed deck suite (intersection of all 5 engines' `validate_deck` card catalogs), reporting win rates, ms/decision, retry rate (target `< 0.05%`), and technical forfeit rate (target **`0.00%`**).

### Phase 2: Conformance & Anti-Leak Verification Suite (`magic-table-conformance`, Parallel with Phase 1–2)
Every Host Adapter MUST pass four automated gate suites in CI before tournament admission:
1. **Hidden-Twin Permutation Invariance Fuzzer**:
   - Launches two instances of the Host on states identical in public/viewer-known facts but with 50 random permutations of unknown opponent hand cards, unknown library orders, and `host_seed`.
   - **Gate**: Byte-identical `SeatObservation`, `Vec<RedactedEvent>`, `StreamCursor.digest`, and `DecisionPrompt` for `viewer`. Any single-byte divergence fails CI (catches leaked engine IDs, unsorted hidden sets, and RNG-dependent handle minting).
2. **CR 400.7 Lifecycle & Departed-Source LKI Torture Suite**:
   - Scripts: *(a)* `Cast -> Resolve -> Bounce to opponent hand -> Opponent Shuffle -> Redraw -> Recast` (asserts strictly distinct `ObjHandle`s and zero correlation across shuffle); *(b)* *Mogg Fanatic* / sacrifice-ping ability on stack after source dies (asserts `source_handle` resolves in `observation.lki_objects` with accurate last-known power/color/types); *(c)* Face-down Morph/Disguise entry, peek by controller vs opponent silence, and turn-face-up.
3. **CR 601.2i Mid-Announcement Silence & `Cancel` Rollback Suite**:
   - Acting seat initiates a modal targeted `{X}` spell, advances to `SelectTargets`, and submits `DecisionAnswer::Cancel`.
   - **Gate**: Opponent receives **zero** `RedactedEvent`s and zero `StreamCursor` bump; acting seat returns to `Priority` with identical board digest and legal candidate set.
4. **Hydration Fidelity Gate (`R-OBS-1`, generalized from Gaussian `shadow::fidelity::check`)**:
   - Replays captured cross-engine wire traces into each Tier-1 bot's hydrator (`Gaussian` `shadow`, `Vizier` `SemanticSetup`, `Phase` hydrator, `Ironsmith` hydrator), re-projects the hydrated state back through that engine's own viewer, and diffs life, counters, zone sizes, mana pools, stack items, and every permanent's derived P/T, types, keywords, tapped/damage/attachment/combat status against the wire `SeatObservation`.

### Phase 3: Full Strategic Fidelity & Multiplayer Expansion (`Weeks 5–8`)
1. **Closed-Decklist Belief & Attribution (`DeckDisclosure::Closed`)**:
   - Enables `magic-table-botkit::BeliefTracker` + deck-catalog hypergeometric/Dirichlet posterior inference across all Tier-1 bots; stress-tested on *Thoughtseize*, *Brainstorm*, *Courser of Kruphix*, *Fetchlands*, and hidden-draw-to-cast lineage attribution.
2. **Interactive Mana & Complex Costs (`ManaMode::InteractiveTap` + Bo3 `DeckPartition`)**:
   - Full `Prompt::PayMana` (`ConfirmAuto` + `ActivateSources` + `RestrictedManaUnit` grants like *Cavern of Souls* uncounterability + hybrid/Phyrexian pip choices) and Best-of-3 `DeckPartition` sideboarding.
3. **N-Seat Multiplayer (`seats: 2..=8`), Mindslaver Redirection & Rich `ActiveModifierFact`s**:
   - Unlocks 4-player Commander matches across Phase, Cantrip, Gaussian (`n4`), and Ironsmith (`ForgeController`), `controller_seat != affected_seat` Mindslaver tests, full multi-turn continuous-effect `ActiveModifierFact` export, and optional CR 733.2 `LoopShortcut` negotiation.

---

## Appendix A: Concrete Wire Walkthrough (NDJSON Frames)

### A.1 `choose` Frame Sent to Bot (Seat 0 at Priority with Incremental Events)
```json
{
  "type": "choose",
  "game_id": "match-001-g1",
  "clock": { "remaining_bank_ms": 58420, "max_decision_ms": 5000 },
  "cursor": {
    "viewer": 0,
    "prev_seq": 14,
    "seq": 16,
    "digest": "sha256:8d4e9c1b02f47a99123c67ef0911bc3a2410fe90a1b2c3d4e5f60718293a4b5c"
  },
  "events": [
    {
      "kind": "zone_move",
      "owner": 1,
      "from": { "zone": "library", "position_from_top": 0 },
      "to": { "zone": "hand" },
      "from_handle": null,
      "to_handle": null,
      "card": null,
      "reason": "draw"
    },
    {
      "kind": "spell_cast_committed",
      "caster": 1,
      "stack_handle": "o_77c1094ab20019ef",
      "card": {
        "full_name": "Grizzly Bears",
        "face_name": "Grizzly Bears",
        "face_index": 0,
        "layout": "normal",
        "oracle_id": "14c8f55d-d177-4c25-a931-ebeb9e6062a0"
      },
      "face_down": false,
      "cast_method": "normal",
      "from_zone": "hand"
    }
  ],
  "observation": {
    "viewer": 0,
    "turn": 2,
    "active_seat": 1,
    "priority_seat": 0,
    "phase": "precombat_main",
    "step": "precombat_main",
    "passed_priority_seats": [1],
    "day_night": "neither",
    "extra_turns_queued": [],
    "in_flight": null,
    "players": [
      {
        "seat": 0,
        "status": "active",
        "controlled_by": 0,
        "life": 20,
        "starting_life": 20,
        "counters": {},
        "designations": [],
        "mana_pool": { "unrestricted": { "W": 0, "U": 0, "B": 0, "R": 0, "G": 0, "C": 0 }, "restricted_units": [] },
        "hand_count": 2,
        "library_count": 51,
        "sideboard_count": 0,
        "hand": [
          {
            "handle": "o_10a4f881c3090012",
            "owner": 0,
            "card": {
              "full_name": "Bonecrusher Giant // Stomp",
              "face_name": "Bonecrusher Giant",
              "face_index": 0,
              "layout": "adventure",
              "oracle_id": "f7a21b16-4f3b-4267-8483-5324c38e8329"
            },
            "play_permissions": []
          }
        ],
        "known_hand_cards": [],
        "known_library": [],
        "battlefield": [
          {
            "handle": "o_33b00192fe4410a1",
            "owner": 0,
            "controller": 0,
            "controlled_since_turn": 1,
            "card": {
              "full_name": "Mountain",
              "face_name": "Mountain",
              "face_index": 0,
              "layout": "normal",
              "oracle_id": "a3fb7228-e76b-4e96-a40e-20b5fed75685"
            },
            "derived": {
              "supertypes": ["Basic"],
              "types": ["Land"],
              "subtypes": ["Mountain"],
              "colors": [],
              "mana_value": 0,
              "keywords": []
            },
            "counters": {},
            "modifiers_summary": [],
            "tapped": false,
            "summoning_sick": false,
            "face_down": false,
            "is_token": false,
            "is_copy": false,
            "damage_marked": 0
          },
          {
            "handle": "o_33b00192fe4410a2",
            "owner": 0,
            "controller": 0,
            "controlled_since_turn": 2,
            "card": {
              "full_name": "Mountain",
              "face_name": "Mountain",
              "face_index": 0,
              "layout": "normal",
              "oracle_id": "a3fb7228-e76b-4e96-a40e-20b5fed75685"
            },
            "derived": {
              "supertypes": ["Basic"],
              "types": ["Land"],
              "subtypes": ["Mountain"],
              "colors": [],
              "mana_value": 0,
              "keywords": []
            },
            "counters": {},
            "modifiers_summary": [],
            "tapped": false,
            "summoning_sick": false,
            "face_down": false,
            "is_token": false,
            "is_copy": false,
            "damage_marked": 0
          }
        ],
        "graveyard": [],
        "exile": [],
        "command": [],
        "commander_damage_taken": {},
        "turn_history": {
          "lands_played": 0, "land_play_limit": 1, "cards_drawn": 0, "spells_cast": 0,
          "noncreature_spells_cast": 0, "creatures_died": 0, "nonland_permanents_entered": 0,
          "life_gained": 0, "life_lost": 0, "combat_damage_taken": 0, "total_damage_taken": 0,
          "attackers_declared_count": 0, "descended": false, "committed_crime": false
        }
      }
    ],
    "stack": [
      {
        "handle": "o_77c1094ab20019ef",
        "position_from_top": 0,
        "position_from_bottom": 0,
        "kind": "spell",
        "controller": 1,
        "owner": 1,
        "card": {
          "full_name": "Grizzly Bears",
          "face_name": "Grizzly Bears",
          "face_index": 0,
          "layout": "normal",
          "oracle_id": "14c8f55d-d177-4c25-a931-ebeb9e6062a0"
        },
        "cast_method": "normal",
        "modes_chosen": [],
        "x_value": null,
        "targets": [],
        "divisions": [],
        "paid_choices": []
      }
    ],
    "lki_objects": [],
    "global_effects": []
  },
  "prompt": {
    "decision_seq": 21,
    "interaction_id": "int_0021_s0",
    "affected_seat": 0,
    "controller_seat": 0,
    "slot_kind": "normal",
    "purpose": "priority",
    "source_handle": null,
    "source_card": null,
    "can_cancel": false,
    "cancel_only": false,
    "spec": {
      "prompt_kind": "select_action",
      "data": {
        "options": [
          {
            "choice_id": "c_0",
            "semantic": { "action": "pass_priority" }
          },
          {
            "choice_id": "c_1",
            "semantic": {
              "action": "cast_spell",
              "cast_method": "adventure",
              "source_handle": "o_10a4f881c3090012",
              "card": {
                "full_name": "Bonecrusher Giant // Stomp",
                "face_name": "Stomp",
                "face_index": 1,
                "layout": "adventure",
                "oracle_id": "f7a21b16-4f3b-4267-8483-5324c38e8329"
              },
              "intents": ["damage"],
              "mana_cost_hint": "{1}{R}"
            }
          }
        ]
      }
    }
  }
}
```

### A.2 Bot Response & Subsequent Staged Target Sub-Prompt
Bot chooses to cast *Stomp*:
```json
{"type":"answer","game_id":"match-001-g1","answer":{"answer_kind":"submit","data":{"interaction_id":"int_0021_s0","payload":{"payload_kind":"choose","data":{"choice_id":"c_1"}}}}}
```
Host pauses in uncommitted CR 601.2c (`in_flight: "if_009"`, `can_cancel: true`, **zero events emitted to Seat 1**):
```json
{
  "prompt": {
    "decision_seq": 22,
    "interaction_id": "int_0022_s0",
    "affected_seat": 0,
    "controller_seat": 0,
    "slot_kind": "normal",
    "purpose": "announce_targets",
    "source_handle": "o_99f1200ab1003344",
    "can_cancel": true,
    "cancel_only": false,
    "spec": {
      "prompt_kind": "select_targets",
      "data": {
        "slots": [
          {
            "slot_id": 0,
            "intent": "damage",
            "min": 1,
            "max": 1,
            "candidates": [
              { "choice_id": "t_0", "target": { "kind": "player", "seat": 0 } },
              { "choice_id": "t_1", "target": { "kind": "player", "seat": 1 } }
            ]
          }
        ],
        "relations": []
      }
    }
  }
}
```
Bot streams `"t_1"` from its `CastPlanCache` (or sends `{"answer_kind":"cancel","data":{"interaction_id":"int_0022_s0"}}` if it wanted to abort); under `ManaMode::EngineAutopay`, the Host taps the two Mountains, commits *Stomp* onto the stack, and flushes `RedactedEvent::SpellCastCommitted` + `ZoneMove(Hand -> Stack)` to both seats!

### Live player boards

A WebSocket player may request `full_on_change` as the preferred observation
mode. Check `table_joined.observation_mode` before relying on it. The server
retains the selection across resume. Existing clients continue receiving
`full_every_decision` by default. Spectators use the public stream.

In live mode the server sends a full seat observation with every new prompt,
visible change and accepted answer. It omits silent seats during private
announcements. An eventless update can share the previous cursor even when the
board changes. After replay an idle player receives a current snapshot. The
final observation carries the last events, followed by `game_over` with an
empty batch at the same cursor. Process the events exactly once.

### Optional presentation metadata

Each prompt and observation may carry an independent `extensions` map.
Use a versioned vendor key such as `x_example_ui_v1` for optional display hints.
For example, a host can supply a localized plain-text prompt. Unknown keys or
versions can be ignored. Treat displayed strings as untrusted text. Every
consumer must be able to choose and answer using only the core fields.
Do not put legal choices, answer IDs, authority, or required rules in a hint.
Apply the same viewer redaction and private-step suppression as for its parent.

The 16 KiB limit applies to the compact UTF-8 JSON encoding of each map,
including its keys, delimiters and escaping. Omit empty maps. The protocol
codec checks both directions and rejects excess data with
`extensions_too_large`. Existing whole-frame limits still apply.

### Combat damage suggestions

`assign_combat_damage.sources[].suggested_amounts` is optional. When present,
the host supplies one legal amount per receiver, in order, including zeroes.
The bounds and total still describe the choices. The suggestion makes an
engine-checked allocation available to a bot policy or a player's editable
form, even when a lethal threshold alone cannot describe the default.
Ignore an incomplete, out-of-range or incorrectly totalled suggestion.
The answer remains `combat_damage` with explicit receiver references. Hosts
validate the submitted allocation under the current rules.
