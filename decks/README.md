# Deck Challenge Suites

This directory contains standardized 60-card Constructed decklists for cross-engine
benchmarking and conformance testing on `magic-table/v1`.

## 1. SpellBench Pauper-BO1 Suite (`spellbench-pauper/`)

The 8 official SpellBench Pauper-BO1 ladder decks (`affinity`, `burn`,
`cawgates`, `elves`, `faeries`, `rally`, `spy`, `wildfire`), exported from the
canonical MIT-licensed SpellBench pool (`data/pauper_pool_v1.json`).

## 2. 5-Engine Universal Challenge Pack (`universal/`)

Six distinct 60-card archetypes drawn strictly from the verified 52-card card
pool supported natively by all 5 rules engines (`gaussian`, `phase`, `cantrip`,
`vizier`, `ironsmith`):

1. `01_rg_aggro_ramp.txt` — RG Aggro / Ramp (ramp, menace, combat tricks, haste equipment, burn)
2. `02_wr_midrange.txt` — WR Midrange (weenies, protection, first/double strike, flyers, removal)
3. `03_uw_control_tempo.txt` — UW Control / Tempo (Counterspell, flashback draw, delve, flash)
4. `04_bg_sacrifice_value.txt` — BG Sacrifice / Value (deathtouch, undying, edicts, Blood Artist drain)
5. `05_ub_graveyard_tempo.txt` — UB Graveyard / Tempo (countermagic, delve, flashback, flyers)
6. `06_wb_midrange_disruption.txt` — WB Midrange / Disruption (protection, edicts, sacrifice draw, threats)

---

## 5-Engine `validate_deck` Coverage Matrix

### Universal Challenge Pack (6/6 — 100% across all 5 engines)

| Deck | gaussian | phase | cantrip | vizier | ironsmith |
|---|---|---|---|---|---|
| `01_rg_aggro_ramp` | OK | OK | OK | OK | OK |
| `02_wr_midrange` | OK | OK | OK | OK | OK |
| `03_uw_control_tempo` | OK | OK | OK | OK | OK |
| `04_bg_sacrifice_value` | OK | OK | OK | OK | OK |
| `05_ub_graveyard_tempo` | OK | OK | OK | OK | OK |
| `06_wb_midrange_disruption` | OK | OK | OK | OK | OK |

### SpellBench Pauper-BO1 Suite (8 decks)

Cells show `OK` when `validate_deck` passes 100% of unique cards, or `supported/total` unique cards otherwise.

| Deck | gaussian | phase | cantrip | vizier | ironsmith |
|---|---|---|---|---|---|
| `affinity` | OK | 7/22 | 11/22 | 21/22 | 1/22 |
| `burn` | OK | 11/12 | 11/12 | 9/12 | 2/12 |
| `cawgates` | OK | 11/20 | 8/20 | 16/20 | 2/20 |
| `elves` | OK | 11/14 | 7/14 | 13/14 | 1/14 |
| `faeries` | OK | 8/14 | 8/14 | 12/14 | 2/14 |
| `rally` | OK | 7/14 | 9/14 | 13/14 | 2/14 |
| `spy` | OK | 16/21 | 10/21 | 14/21 | 3/21 |
| `wildfire` | OK | 8/22 | 9/22 | 20/22 | 3/22 |

### Exact Unsupported Card Lists (SpellBench Pauper-8)

- **gaussian**: All 8 decks 100% supported (`0` missing cards).
- **vizier**:
  - `affinity` (1): Hunter's Blowgun
  - `burn` (3): Grab the Prize, Lava Dart, Sneaky Snacker
  - `cawgates` (4): Lorien Revealed, Prismatic Strands, The Modern Age, Thraben Charm
  - `elves` (1): Winding Way
  - `faeries` (2): Moon-Circuit Hacker, Spellstutter Sprite
  - `rally` (1): Chain Lightning
  - `spy` (7): Balustrade Spy, Dread Return, Land Grant, Mesmeric Fiend, Sagu Wildling, Troll of Khazad-dum, Winding Way
  - `wildfire` (2): Cleansing Wildfire, Lembas
- **phase**:
  - `affinity` (15): Black Mage's Rod, Blood Fountain, Cryogen Relic, Drossforge Bridge, Fanatical Offering, Galvanic Blast, Hunter's Blowgun, Krark-Clan Shaman, Makeshift Munitions, Nihil Spellbomb, Reckoner's Bargain, Silverbluff Bridge, Thoughtcast, Toxin Analysis, Vault of Whispers
  - `burn` (1): Masked Meower
  - `cawgates` (9): Basilisk Gate, Citadel Gate, Guardian of the Guildpact, Idyllic Beachfront, Lorien Revealed, Outlaw Medic, Sea Gate, The Modern Age, Thraben Charm
  - `elves` (3): Avenging Hunter, Nyxborn Hydra, Timberwatch Elf
  - `faeries` (6): Faerie Seer, Force Spike, Harrier Strix, Humbling Elder, Of One Mind, Snap
  - `rally` (7): Burning-Tree Emissary, Clockwork Percussionist, End the Festivities, Experimental Synthesizer, Galvanic Blast, Goblin Tomb Raider, Rally at the Hornburg
  - `spy` (5): Balustrade Spy, Dread Return, Elves of Deep Shadow, Gatecreeper Vine, Overgrown Battlement
  - `wildfire` (14): Blood Fountain, Cast Down, Drossforge Bridge, Fanatical Offering, Krark-Clan Shaman, Makeshift Munitions, Nihil Spellbomb, Nyxborn Hydra, Pulse of Murasa, Slagwoods Bridge, Toxin Analysis, Twisted Landscape, Vault of Whispers, Writhing Chrysalis
- **cantrip**:
  - `affinity` (11): Blood Fountain, Drossforge Bridge, Galvanic Blast, Krark-Clan Shaman, Makeshift Munitions, Mistvault Bridge, Myr Enforcer, Nihil Spellbomb, Reckoner's Bargain, Refurbished Familiar, Vault of Whispers
  - `burn` (1): Sneaky Snacker
  - `cawgates` (12): Basilisk Gate, Citadel Gate, Guardian of the Guildpact, Heap Gate, Idyllic Beachfront, Journey to Nowhere, Lorien Revealed, Prismatic Strands, Sea Gate, Squadron Hawk, The Modern Age, Thraben Charm
  - `elves` (7): Avenging Hunter, Lead the Stampede, Masked Vandal, Nyxborn Hydra, Timberwatch Elf, Wellwisher, Winding Way
  - `faeries` (6): Dispel, Faerie Seer, Ninja of the Deep Hours, Of One Mind, Saiba Cryptomancer, Spellstutter Sprite
  - `rally` (5): Burning-Tree Emissary, End the Festivities, Galvanic Blast, Goblin Bushwhacker, Rally at the Hornburg
  - `spy` (11): Balustrade Spy, Gatecreeper Vine, Land Grant, Lead the Stampede, Lotleth Giant, Masked Vandal, Mesmeric Fiend, Saruli Caretaker, Troll of Khazad-dum, Wall of Roots, Winding Way
  - `wildfire` (13): Blood Fountain, Cast Down, Drossforge Bridge, Krark-Clan Shaman, Lembas, Makeshift Munitions, Nihil Spellbomb, Nyxborn Hydra, Pulse of Murasa, Refurbished Familiar, Slagwoods Bridge, Vault of Whispers, Writhing Chrysalis
- **ironsmith** (handwritten catalog):
  - `affinity` (21): Black Mage's Rod, Blood Fountain, Cryogen Relic, Drossforge Bridge, Fanatical Offering, Galvanic Blast, Great Furnace, Hunter's Blowgun, Ichor Wellspring, Krark-Clan Shaman, Makeshift Munitions, Mistvault Bridge, Myr Enforcer, Nihil Spellbomb, Reckoner's Bargain, Refurbished Familiar, Seat of the Synod, Silverbluff Bridge, Thoughtcast, Toxin Analysis, Vault of Whispers
  - `burn` (10): Faithless Looting, Fiery Temper, Fireblast, Grab the Prize, Guttersnipe, Highway Robbery, Lava Dart, Masked Meower, Sneaky Snacker, Voldaren Epicure
  - `cawgates` (18): Azorius Guildgate, Basilisk Gate, Brainstorm, Citadel Gate, Guardian of the Guildpact, Heap Gate, Idyllic Beachfront, Journey to Nowhere, Lorien Revealed, Outlaw Medic, Preordain, Prismatic Strands, Sacred Cat, Sea Gate, Spell Pierce, Squadron Hawk, The Modern Age, Thraben Charm
  - `elves` (13): Avenging Hunter, Elvish Mystic, Fyndhorn Elves, Generous Ent, Lead the Stampede, Masked Vandal, Nyxborn Hydra, Priest of Titania, Quirion Ranger, Snow-Covered Forest, Timberwatch Elf, Wellwisher, Winding Way
  - `faeries` (12): Dispel, Faerie Miscreant, Faerie Seer, Force Spike, Harrier Strix, Humbling Elder, Moon-Circuit Hacker, Ninja of the Deep Hours, Of One Mind, Saiba Cryptomancer, Snap, Spellstutter Sprite
  - `rally` (12): Burning-Tree Emissary, Chain Lightning, Clockwork Percussionist, End the Festivities, Experimental Synthesizer, Galvanic Blast, Goblin Bushwhacker, Goblin Tomb Raider, Great Furnace, Rally at the Hornburg, Reckless Impulse, Voldaren Epicure
  - `spy` (18): Balustrade Spy, Dread Return, Elves of Deep Shadow, Gatecreeper Vine, Generous Ent, Land Grant, Lead the Stampede, Lotleth Giant, Lotus Petal, Masked Vandal, Mesmeric Fiend, Overgrown Battlement, Quirion Ranger, Sagu Wildling, Saruli Caretaker, Tinder Wall, Troll of Khazad-dum, Winding Way
  - `wildfire` (19): Blood Fountain, Cast Down, Cleansing Wildfire, Drossforge Bridge, Eviscerator's Insight, Fanatical Offering, Ichor Wellspring, Krark-Clan Shaman, Lembas, Makeshift Munitions, Nihil Spellbomb, Nyxborn Hydra, Pulse of Murasa, Refurbished Familiar, Slagwoods Bridge, Toxin Analysis, Twisted Landscape, Vault of Whispers, Writhing Chrysalis
