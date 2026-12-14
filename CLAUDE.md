# agentic-eda: instructions for agents

A KiCad port: a Rust engine and CLI (`crates/`) and a web studio (`web/studio`). Read `docs/HANDOFF.md` first, then `docs/ARCHITECTURE.md`.

## Ground rules

- Follow KiCad's behaviour. Differ only where the user approved it (listed in `docs/HANDOFF.md`).
- Every decision put to the user comes with options, pros and cons, and a recommendation.
- No new dependency (crate, npm package) without the user's approval.
- **The user's boards never live in this repo.** `work/` is gitignored scratch for tests and throwaway boards only. A real board goes in the user's own designs repo (a separate, autosaved git repo; ask the user where it is), and the studio opens it from there with `eda board serve --workspace <designs>/eda -C <designs>/eda/<board>`. On a cloud box, clone the designs repo and turn on its autosave before starting a board, and check it is pushed before the box is stopped or deleted. A board kept only in `work/` on a box was lost when the box was deleted (2026-12-13).
- **Always read the datasheet before designing around a chip,** never values from memory. Download it into the project (`<project>/datasheets/`) and design from it: the pin table, the absolute-maximum and recommended operating conditions, the typical application circuit and the recommended component values (often a table of feedback resistors, inductor, output capacitance and feed-forward capacitor). Every supporting part's value, voltage rating, tolerance and dielectric comes from there.
- Parts are chosen by a parametric search of the parts database (`~/src/jlcparts/cache.sqlite3`, `docs/PARTS-CACHE.md`) plus `eda parts search` for KiCad symbol and footprint coverage, shown as a ranked shortlist. Never pick a part from memory alone.

## Verify after every design change

Run this after each batch of schematic or board edits, whether made through the studio, `POST /api/cmd` or the CLI. Report the result to the user before calling the work done.

1. **ERC** (KiCad's checker): `target/release/eda board erc -C <project>`, or `GET /api/erc` on a running studio. Read `counts`. Every error must be fixed, or explained to the user, for example a supply that has no source *yet*.
2. **Netlist check:** export the KiCad netlist (`POST /api/sch/netlist` with `{"format":"kicad"}`, written to `<project>/export/kicad/sch-netlist/<name>.net`). Confirm each intended net holds the pins it should. `design.json`'s `nets` are not authoritative; the exported netlist is.
3. **DRC**, once a board outline and layout exist: `target/release/eda board drc -C <project>`.
4. **Check every chip against its datasheet:** each pin's connection against the pin table (including what an unused pin must do); every surrounding part against the recommended values; every capacitor's voltage rating above its net's maximum voltage with margin, and the resistors' tolerance where the datasheet asks for one; the operating ranges (input voltage, output range, duty limits, currents) against the design's. Report it as a table to the user: correct, needs fixing, worth improving.
5. **Look at it:** take a screenshot of the sheet and check for overlaps and unreadable labels.

## Routing a board: always in this order

Never autoroute the whole board in one run. Route in this order, and lock each step before the next:

1. **Rules first.** Board Setup: stackup and layer types (a plane layer is `power`), net classes (track width, clearance, via size) sized from each net's current, DRC constraints within the fab's limits. A current-sense line gets its own net through a KiCad net tie at the shunt, so it can only leave from the shunt pad (Kelvin connection). A power net's class width must never be forced onto its sense or bias taps.
2. **Planes and power pours.** Ground plane, power planes / split planes, pours for the high-current paths sized for their current. Pours of other nets are obstacles: no signal may cut a pour into islands.
3. **Critical layout by hand, from each datasheet's layout guidelines** (read the "Layout" section and the layout example before routing): every switching regulator's input-capacitor loop, switch node, bootstrap, feedback and compensation; shunts and their Kelvin sense lines; crystals; high-speed and differential pairs; battery and motor current paths. Lock them (`protect`/fixed).
4. **Fanout:** short vias from IC power/ground pins and decoupling capacitors to their planes.
5. **Constrained signals** (buses, clocks, analog), then **the rest** with the autorouter, a chosen set of nets per run, everything already routed fixed, only a small rip-up window around the missing connections. Keep a run only if DRC improves.
6. **Ground stitching, refill, DRC** (copper clean, unconnected 0), then silkscreen.
7. Verify as below (DRC, datasheet layout check per regulator, screenshot) and report.

Placement pitfall: a symbol's `at` in `add_symbol` / `move_symbol` is the **top-left corner of its bounding box**, not KiCad's anchor (`crates/engine/src/placed.rs`). Power symbols, wires, labels and texts use absolute points. Placing by KiCad anchor coordinates leaves every pin unconnected, which ERC and the netlist reveal.

## Test after every code change

- **Per batch (quick):** `cargo check`; the tests of the crates you touched; `npm run test:unit` in `web/studio` when web code changed; the browser checks for the area changed.
- **Before any push (full gate), on the merged tree** in a separate worktree, never the main checkout:
  - `cargo check` (0 warnings)
  - web unit tests and the node runner
  - release build
  - `EDA_SLOW_TESTS=1 cargo test --release --workspace`
  - `tools/parity_report.py`
  - `tools/run-all-checks.sh -j 3`, then a `-j 1` retry of any failures
- **Every test must pass.** A failure blocks the push. Never mark a test as a known failure to get past it. Find the cause and fix it, or ask the user. A browser check that passes only on retry is a flake; name it in the report.
- Only push merges that passed the gate. Record the counts in `docs/HANDOFF.md`.
- Agent safety rules for parallel work (own ports, `CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=6`, never `pkill -f`, never write `~/.config/kicad`): see `docs/agent-briefs/common.md`.
