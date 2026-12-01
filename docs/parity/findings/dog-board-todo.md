# TODO: bugs found while laying out work/dog_power_supply

Found by using the live studio on a real board (dog_power_supply, 160x100 mm, 4 layers, 258 parts). Each item: what happens, how to reproduce, the KiCad behaviour, status. Add new items at the bottom; mark fixed items with the branch that fixed them.

## Open

### BLOCKER: footprints lose their unnumbered pads (paste/mask apertures) on the board (found by review 2, 2026-12-01) -- FIXED, merged to main 2026-12-01 (gate `merge-aperture-pads` in HANDOFF)
- **Fix:** a library footprint's pads on no copper (`PAD::IsAperturePad`) are read into `LibraryFootprintFacts::aperture_pads` and written after its copper pads (new uuids, no net), and each pad's own `solder_paste_margin` / `_ratio` / `solder_mask_margin` (`PadMaskInfo`) is written for it. Dog board: Q1-Q6 14 pads (9 ""), U8 17 (4), U10 58 (10); F_Mask identical to the `fabpatch.py` board, F_Paste identical but U10's 10 library windows (the patch's 6 narrowed ones are a design choice); kicad-cli library parity finds TDSON-8-1 the library's. Left: the studio does not draw them (they are in no pad list), and the Footprint Editor's copy of such a board footprint drops them.
- **What:** pads with an empty number (`(pad "" smd ...)`, paste-only or mask-only apertures) in a library footprint are missing from the board copy. Dog board: TDSON-8-1 (Q1-Q6) lost 9 each (8 paste windows + the drain mask opening, so the 4.55 x 4.41 mm drain pad is under solder mask with no paste: the MOSFETs would not be soldered); HTSSOP-28 ThermalVias (U10) lost 10 paste windows; WSON-12-1EP (U8) lost 4. Every other footprint (33) matches its library pad count.
- **KiCad:** keeps every pad, numbered or not (`FOOTPRINT::Pads()`; `PAD::IsAperturePad`). Probably the footprint import keys pads by number and drops or merges "".
- **Workaround in use:** scratchpad `fabp/fabpatch.py` copies the library's "" pads into the exported `board.kicad_pcb` before plotting with kicad-cli; verified only F.Mask/F.Paste change (all other Gerbers byte-identical), DRC unchanged.
- **Repro:** any board using `Package_TO_SOT_SMD:TDSON-8-1`; compare `(pad ""` counts in `/api/board.kicad_pcb` with the `.kicad_mod`.
- **Also dropped: pad-level `solder_paste_margin` / `solder_mask_margin`.** TDSON-8-1 pads 1-4 carry `(solder_paste_margin -0.05)` in the library; the board copies have none (24 pads on Q1-Q6), so paste openings are 0.85 x 0.5 mm instead of 0.75 x 0.4 mm. Clearance and zone_connect overrides are kept. `fabpatch.py` now restores both margins (found by review round 2).

### 1. Placer uses a symmetric courtyard box (high) -- FIXED on `task-offcentre-courtyard` (3d7a37c3; merged into the gate, full suite pending before push)
- Left by that branch: the placer still keeps courtyards apart by their bounding box, not the polygon (an L-shaped courtyard is judged more loosely by kicad-cli); the Bookshelf export and the `size` readout (item 4) are still symmetric; the cypress placer's search still aims at the origin (its accept/refuse uses the real box).
- **What:** `eda_model::footprint::placed_courtyard` (crates/model/src/footprint.rs:311) builds the placer's courtyard as a box centred on the footprint origin (`courtyard_half`). For footprints whose origin is pin 1 (connectors, pin headers) the box is up to twice the real size.
- **Repro:** on a 160x100 mm board, `place_at` J13 `Connector_IDC:IDC-Header_2x20_P2.54mm_Vertical` anywhere -> "that position puts the part's courtyard on or past the board edge"; `place_region centre` -> "no collision-free pose". Real F.CrtYd is x -4.68..6.22, y -5.6..53.86 (10.9 x 59.5 mm); the placer uses 12.4 x 107.7 mm.
- **KiCad:** `FOOTPRINT::GetCourtyard` / `GetBoundingBox` use the real F.CrtYd/B.CrtYd outlines. `placed_courtyard_box` (footprint.rs:323) already does this but the placer doesn't use it.
- **Blocks:** every connector on the dog board (J1-J28).

### 2. Edge.Cuts drawn on a new board do not become the board outline (high) -- FIXED on `task-board-api` (df4a494e; merged in `merge-bugfixes`)
- **What:** on a board made by File > New Project (empty `placement.outline`, `drawings.outline_is_shapes` false), `add_shape` of a rect on Edge.Cuts (plus `set_corner_radius`) draws the shape, but `outline_is_shapes` stays false. The placement gate keeps failing `placement_outline` "outline needs at least 3 points" and `place_*`/`autoplace` have no outline.
- **Repro:** new project -> `{"op":"add_shape","shape":{"kind":"rect","layer":"Edge.Cuts",...}}` -> GET /api/state: `outline_is_shapes: false`, `checks` has `placement_outline`.
- **KiCad:** the board outline is always built from the Edge.Cuts items (`BOARD::GetBoardPolygonOutlines` -> `BuildBoardPolygonOutlines`); there is no separate outline polygon. A board whose outline polygon is empty should switch to shapes (as `import_graphics` with `replace_outline` does, crates/ops/src/import_graphics.rs:290-317) when the first Edge.Cuts shape is added.
- **Workaround used:** deleted the rect and imported the same rounded rectangle as an SVG on Edge.Cuts with `replace_outline: true`.

### 3. /api/cmd runs the wrong command silently when the body has no `cmd` wrapper (medium) -- FIXED on `task-board-api` (2cbede0d: unknown top-level keys are refused; merged in `merge-bugfixes`)
- **What:** /api/cmd reads only `req["cmd"]` (crates/cli/src/studio.rs ~1214). A body like `{"op":"on_sheet","sheet":"sheet_X","cmd":{inner}}` (the wrapper left out) is not rejected: `req["cmd"]` is the inner command, so it runs on the **root** sheet instead of sheet_X.
- **Repro:** POST `{"op":"on_sheet","sheet":"<sub-sheet id>","cmd":{"op":"sch_edit","verb":"edit_text","id":"<text on that sub-sheet>","text":"x"}}` -> "no text with this id" (it looked on the root). Design-wide commands such as `set_symbol_fields` appear to work, which hides the mistake; a sheet-local add would land on the wrong sheet.
- **Fix idea:** reject a body whose top level has `op` (or any key other than `cmd`/`strict`) with a clear error.

### 4. /api/state `parts[].size` is twice the largest extent from the origin (low) -- FIXED on `task-board-api` (2cbede0d: the real courtyard box; merged in `merge-bugfixes`)
- **What:** for J13 the state reports `size: [12.44, 107.72] mm`; the real courtyard is 10.9 x 59.5 mm. Same root cause as item 1 (`courtyard_half` * 2). After item 1 lands, the size (or a new `courtyard` box field) should report the real box so clients can plan placement.

### 5. Moves that overlap courtyards are accepted silently with `strict: false` (low, usability) -- FIXED on `task-board-api` (edaa4cff: moves report `collides`; merged in `merge-bugfixes`)
- **What:** `move_to` (and `rotate`) with `strict: false` put a part's courtyard over another part's with no message, and GET /api/state `checks` never lists courtyard overlaps: by design the placement gate leaves them to kicad-cli (crates/gates/src/pcb.rs:184, 300). Only GET /api/drc shows them. On the dog board 26 overlaps built up unseen (J13 over four 0603s, the 470 uF over seven parts).
- **KiCad:** the interactive move shows courtyard collisions as it happens (`DRC_INTERACTIVE_COURTYARD_CLEARANCE`, pcbnew/tools/drc_tool / `ShowCourtyardConflicts` in the move tool) and DRC reports `courtyards_overlap`.
- **Fix idea:** have `move_to`/`rotate`/`move_exact` report the box-level overlaps they create in the response (`collides` already exists for `place_at`), as KiCad's move tool highlights them.

### 6. A board file downloaded from /api/board.kicad_pcb runs DRC with different rules (note, not a bug)
- GET /api/board.kicad_pcb alone has no `.kicad_pro`, so kicad-cli on it uses default net classes (0.2 mm) instead of the board's. As in KiCad, the net classes live in the project file. Use GET /api/drc (runs kicad-cli with the project). Maybe offer a project download (pcb + pro) for scripts.

### 7. Autorouter job has no progress, no cancel and no time limit (medium) -- FIXED on `task-route-progress` (b5c6ab30; API only: `route_progress` in /api/state, POST /api/route/stop, `max_passes`; no UI yet; merged in `c1087c3e`)
- **What:** POST /api/route spawns `board::route_board` on a thread (crates/cli/src/studio.rs:1340) and GET /api/state `job` reads only `"running"` until it ends. There is no pass counter, no routed/unrouted count, no stop route, and the freeroute crate logs nothing. `FREEROUTE_MAX_PASSES` = 20 plus 10 optimizer passes (crates/eda/src/lib.rs:58) is the only bound. Stopping it means restarting the server. Any edit made meanwhile throws the result away ("board_changed"), so the board is effectively frozen for the whole run.
- **Repro:** dog_power_supply (258 parts, about 500 connections, 4 layers, 36 zones): POST /api/route at 20:16:57 UTC -> still `"running"` after 70 min on one core, 0 tracks written.
- **KiCad:** the FreeRouting run (Specctra export -> FreeRouting -> import) shows pass number, unrouted count and score as it goes, and has a Stop button that keeps the best result so far (FreeRouting `BatchAutorouter` / `StoppableThread`). KiCad's own interactive router works per net.
- **Fix idea:** report `{pass, routed, unrouted, elapsed}` in `job`; add POST /api/route/stop that ends after the current item and keeps the best result; optionally take `max_passes` / a time limit in the request body.

### 8. The autorouter ignores the board's zones (high) -- FIXED on `task-route-progress` (b5c6ab30, 648eceb2; merged in `c1087c3e`)
- Left: zones on `power` layers become planes, other zones only conduct (FreeRouting default); `RoutingTuning.conduction_is_obstacle` (off) ports FreeRouting's switch. Fill windows of big planes fall back to the outline (the convex split fails), `to_dsn` writes no `(plane ..)`, and a search-tree cell can still point at a removed via (two panics guarded, cause open). Dog board pass 1: 316 -> 292 not routed.
- **What:** `eda_freeroute::design::Plan::of` (crates/freeroute/src/design.rs ~469) takes its planes only from the intent's `board.pours` (net + layer, always the whole board). The design's own zones (`routing.zones`) are never shown to the router. On the dog board (GND plane on In1, VBAT plane on In2, 34 power pours on F/B, yaml `board.pours` empty) the router:
  - routes GND and VBAT as tracks (769 items in pass 1), on all four layers through the planes;
  - routes other nets' tracks straight across the F/B power pours (VBAT_F, VSERVOn, VLEGn), which the fill then cuts around;
  - lays 2-3 mm tracks between pads that a pour already joins.
  - Its "outer pour nets first" pass never runs, because only `board.pours` count (log: `outer pour nets []`).
- **Repro:** a board with zones and an empty `board.pours`; POST /api/route; the router's item count includes every pad of the zone nets. A board made by File > New Project always has an empty `board.pours`, so a zone drawn in the studio never reaches the router.
- **KiCad:** the Specctra DSN export (`SPECCTRA_DB::FromBOARD`, pcbnew/specctra_import_export/specctra_export.cpp) writes each copper zone as a `plane` (zone on its own net, whole layer) or a `wire` polygon of the net, so FreeRouting treats it as conduction area, connected by vias, and does not cross it with other nets.
- **Fix idea:** build `Plan::planes` from `routing.zones` (their real polygons, as conduction areas of the net), not only `board.pours`.

### 9. The autorouter converges very slowly on a dense 4-layer board (medium; compare with Java FreeRouting before fixing)
- **Re-measured 2026-11-28 (task-router-fixes, zones now seen):** whole-board run with `--optimizer-passes 0` from 351 kicad-cli unconnected: 95 left in 35 min (FreeRouting 2.5 on the same DSN: 102). Router's own missing count per pass: 195, 151 (p3), 132 (p5), 124 (p7), flat 119 for passes 9-18, then 110 / 103 / 101 from the rescue passes. Passes take ~70 s. Still open: the optimizer alone takes over 50 min on this board.
- **What:** dog_power_supply, with `board.pours` set to GND In1 / VBAT In2 (workaround for item 8): pass 1 routes 412 of 719 items in 169 s; pass 2 routes 111 of 415; pass 3 has 370 left. Failures are spread over 71 nets (+3V3 30, GND 26, VBAT 20, I2C, feedback nodes). With 20 passes, rescue passes, a possible full re-route and up to 10 optimizer passes, one run takes over 2 h on one core.
- **Java FreeRouting 2.5.0 on KiCad's DSN of the same board** (2026-11-27) stalls the same way: pass 1 leaves 53 connections unrouted (all four layers as signal layers) or 122 (In1 as a real GND plane). Every later pass is worse (155-293 unrouted) and it falls back to the pass-1 board. So most of this is the board's density plus FreeRouting's own behaviour, not the port. The port's pass-1 figure (307 of 719 items, zones ignored) is still much worse, partly because of item 8. Re-measure once item 8 is fixed.
- **Tooling:** branch `task-route-progress` (worktree `agentic-eda-routeprog`) adds `EDA_ROUTE_PROGRESS=1` progress lines, including the failed nets per pass and the net-number map. This is the start of item 7's fix.

### 10. Note (KiCad behaviour, not our bug): KiCad's DSN has no `plane`, so FreeRouting routes signals across power layers
- Current KiCad (`specctra_export.cpp` ~1300, "Specctra treats (plane ...) as pins") writes every copper zone as a `protect` `(wire (polygon ...))` and never as `(plane ...)`. FreeRouting 2.5.0 treats a protected zone polygon as conduction copper, not an obstacle, so on the dog board it laid 4.4 m of signal track on the In1 GND / In2 VBAT layers. A layer typed `power` in Board Setup gets `(type power)`, but FreeRouting logs "declared as a power layer but no plane is defined for it. It will be treated as a signal layer."
- Workaround used: post-process the DSN, adding `(plane GND (polygon In1.Cu ...))` to the structure and dropping In1's wire polygon. FreeRouting then keeps In1 clear.
- For our port (item 8): a zone on a layer typed `power` should become a plane the router does not cross. Every other zone should be conduction copper of its net.

### 11. The router can only route the whole board at once (high, the main usability gap found) -- FIXED on `task-route-progress` (7e71f195, 61589797, d9e28f30: POST /api/route and `eda board route` take nets / keep_existing / window_mm / width_override / discard_if_worse / drc; one undo step; diff in the reply; no UI yet; merged in `c1087c3e`). Window cap FIXED on `task-router-fixes` (444148e9: a connection longer than `max_window_mm`, default 10, gets a window round each end; merged in `merge-bugfixes`).
- **What:** POST /api/route (and `eda board route`) routes every unrouted net in one job. There is no way to route a chosen set of nets, to keep existing copper fixed, or to let it rip up only a small area. On a dense board the last 50 connections are where the work is, and a whole-board run reshuffles finished copper to reach them (and is not better: item 9).
- **What worked on the dog board (scratchpad `fr/stage.py`, using Java FreeRouting):** route in small stages chosen by hand: (1) every existing wire/via `fix` outside a rip-up window around the stage's missing connections (2-3 mm), (2) other unfinished nets lose their pins for the run, (3) optional `--thin W` class for sense taps on power nets (VLEGn sense taps needed 0.3 mm; their 2 mm class could never fit), (4) optional pour keepouts (item 12), (5) add only the new copper and delete only ripped-up free copper, (6) refill + DRC, undo if worse. 83 -> 37 unconnected with copper DRC clean at every step.
- **KiCad:** the interactive router works per net (route / "Route Selected" with the push-and-shove router); FreeRouting's GUI can autoroute a selection and has fixed (`fix`/`protect`) wires.
- **Fix idea:** `POST /api/route {nets: [...], fixed: "all_except_window", window_mm, width_override, pours_are_obstacles}`, returning only the diff (added / removed ids) as one undo step.

### 12. Pours of other nets must be obstacles to the router (high; reverses the item-8 default) -- FIXED on `task-route-progress` (7e71f195, d9e28f30: `RoutingTuning.zones_are_obstacles` default on; power-layer planes never block; merged in `c1087c3e`)
- **What:** Java FreeRouting's CLI always lets other nets cross copper zones (`BoardRules.ignoreConduction` is only settable from its GUI). On the dog board that cut power pours into islands: J7_SDA ran straight across the VSERVO3 neck (the only copper between the R83 servo shunt and the buck output), J11_SDA across VSERVO4, I2C lines across VSERVO2 / VBAT_PROT / VBAT_F / VLEG4. These made ~12 of the remaining unconnected items, and some of them were high-current paths.
- **Port:** `RoutingTuning.conduction_is_obstacle` on `task-route-progress` copies FreeRouting's default (off). With this evidence the default should be **on** for pours on signal layers (the zone's own net still connects to it).
- **Workaround used:** keepouts over other nets' F/B pours in the staged DSN (`stage.py --pour-keepout`), then rip up the crossing lines and re-route them around.

### 13. Note: a Specctra session holds only the free wiring
- FreeRouting writes `fix` wires nowhere in the `.ses`; importing such a session replaces the board's routing (KiCad's importer also deletes all tracks first), so anything fixed for the run is lost. Import the diff instead, or never mark wires `fix` before a whole-session import.

### 14. `add_label` leaves the new label without an id (medium) -- FIXED on `task-nettie` (5717c852; replies carry `created` ids; merged in `c1087c3e`)
- **What:** `Cmd::AddLabel` (crates/ops/src/lib.rs ~6502) pushes `NetLabel { id: String::new(), .. }`; nothing calls `Schematic::assign_missing_ids` (crates/model/src/ir.rs ~993) after it, and the /api/cmd response returns no id. A client cannot edit or delete the label it just placed (`edit_label`/`delete_label` need the id). The id appears only after a later command on the same sheet. A no-op `edit_label` on another label is refused ("already has these properties"), so it cannot be used to force it.
- **Repro:** `on_sheet` + `add_label` -> design.json `sheet_contents[..].labels` has an entry without `id`; `sch_edit edit_label` cannot target it.
- **KiCad:** every item gets its KIID when created (`SCH_LABEL` constructor), and the tool selects the new label.
- **Fix idea:** assign ids at the end of every schematic command (as the PCB side does with `assign_missing_ids`), and return created ids in the response.

### 15. A placed footprint loses its footprint-level settings (high) -- FIXED on `task-nettie` (6d045c67, 5717c852: library footprint facts carried onto the board footprint; placed symbols take the library's BOM/board/pos flags; merged in `c1087c3e`)
- **What:** `NetTie:NetTie-2_SMD_Pad0.5mm` has `(attr exclude_from_pos_files exclude_from_bom allow_missing_courtyard)` and `(net_tie_pad_groups "1, 2")`; the board the studio writes has only `(attr smd)` and no `net_tie_pad_groups`. kicad-cli DRC then flags each net tie's bridge as `<no net>` copper shorting both nets (25 shorting_items, 20 clearance, 45 solder_mask_bridge, 15 courtyards_overlap for 14 ties), and the ties would go into the BOM and CPL. The model parses `net_tie_pad_groups` only for the footprint editor (crates/model/src/fp_settings.rs).
- **KiCad:** a board footprint is a full copy of the library footprint; `FOOTPRINT::Format` writes attributes and net-tie groups; DRC allows the tie's own copper to join its grouped nets.

### 16. Placing, moving or rotating one part deletes the whole board's routing, zones and planes included (critical) -- FIXED on `task-nettie` (28a005f0; no command clears the routing any more; merged in `c1087c3e`)
- **What:** `Cmd::clears_routing` (crates/ops/src/lib.rs:3138) lists `Place`, `PlaceEdge`, `PlaceRegion`, `PlaceAt` (of a placed part), `MoveTo`, `Nudge`, `Rotate`, `Swap`, `Flip`; crates/cli/src/board.rs ~2304 then does `design.routing.take()`: every track, via and zone on the board is deleted, with only "; routing cleared" at the end of the message. Placing 14 net-tie footprints (`place_region` -> `rotate` -> `move_to`) wiped the dog board's 37 zones (GND/VBAT/+3V3 planes, all power pours) and 88 stitching vias; restored from a backup.
- **Repro:** routed board; `{"op":"place_region","part":"<an unplaced part>","region":"centre"}` with strict off -> GET /api/state `routing: null`. `move_exact`, `move_items`, `rotate_items` correctly keep the routing.
- **KiCad:** moving, rotating or adding a footprint never deletes tracks, vias or zones (`EDIT_TOOL::Move`, `BOARD_NETLIST_UPDATER::addNewFootprint`); connections just become unrouted and DRC reports them.
- **Fix idea:** no command clears the routing; drop `clears_routing` and the `routing.take()`.

### 17. The autorouter's `--fanout` run never ends on the dog board (rescue pass loops in `split_trace`) -- FIXED on `task-router-fixes` (9c3e441e, 824ef351; merged in `merge-bugfixes`)
- **Cause found:** not `split_trace` itself but one `PullTight::opt_changed_area` call that smooths one trace and renormalizes the whole net each round, never repeating a state; FreeRouting stops that call after 1 s (`TIME_LIMIT_TO_PREVENT_ENDLESS_LOOP`). The port now stops it after 20,000 normalization steps (`MAX_OPT_NORMALIZE_STEPS`). Fanout runs now finish, but leave 105 unconnected vs 95 without fanout, so the default stays off. FreeRouting 2.5's fixed-trace guards are ported behind `RoutingBoard::fr25_normalization` (off).
- **What:** with FreeRouting 2.5's fanout on (`eda board route --fanout`, task-router-input 721283c9), two runs on a copy of the dog board stalled in rescue pass 23 (items 160-180) for over 25 minutes each in `RoutingBoard::normalize_at` -> `split_trace` (perf trace). `split_trace` rescans and starts over after every split, so a split that keeps succeeding never stops.
- **Repro:** copy of `work/dog_power_supply`, `eda board route -C . --keep-existing --fanout`.
- **KiCad / FreeRouting:** FreeRouting 2.5 finishes the same DSN (102 left). The loop is in the existing normalization port, not the new fanout code; fanout only reaches it.
- **Fix idea:** compare `split_trace` / `normalize` with FreeRouting's `RoutingBoard.normalize` and its stop condition. Fanout stays off by default until then.

## To reproduce before filing
- FIXED on `task-relative-dir` (4134bb29: a relative -C reads the same board as an absolute one; merged in `merge-bugfixes`). `eda board route -C <copy>` fails with "no footprint geometry for U1" when run from the board's parent directory; `-C .` from inside the board folder works (reproduced by the task-route-progress agent, 2026-11-27). The one cwd-relative read found: a relative `intent` in board.json resolves against the process cwd, not the board folder (crates/cli/src/board.rs:197). Also hits `eda board serve` (2026-11-28, c1087c3e): a copy of dog_power_supply served with `-C dog_power_supply` from its parent answers every `/api/state` with "this part resolves to no footprint, so its area is unknown"; `cd dog_power_supply && eda board serve -C .` works. The live studio works only because it is given `--workspace work`. Narrowed by the task-router-input agent: it is the **relative** `-C` path that fails (`-C dog` fails; an absolute `-C /abs/dog` works from the parent too), so a board path resolves against the wrong base, probably the `${KIPRJMOD}` project footprint library.
- `move_exact` with `rotate_millideg` once left a part at rot 0 instead of 180 (C3, first run of the placement script); a later identical call worked. Not reproduced yet. The script now uses `rotate {quarter_turns}`.

- kicad-cli DRC (10.99, studio and raw) reported nothing for two VSERVO3 vias (1.0/0.5 mm) at (89.7, 106.8) and (92.0, 106.8) on the dog board. By the board file they overlap C23's GND pad 2 (C_1210 at (90.2, 108.8) rot 90, pad at (90.2, 107.325), 2.7 x 1.15 mm, so y 106.75-107.9). KiCad should report `shorting_items`. Not reproduced on a minimal board yet; the vias were moved to y 106.0 (2026-11-28). Snapshot before the move: scratchpad `snap/dog-pre-leg3fix.kicad_pcb` plus the later edits.

- `add_junction` in the same `batch` as the `add_symbol` whose pin it sits on was refused with "Junction location contains no joinable wires and/or pins"; the same junction sent in a second batch worked (dog board, C95 on Battery & Supplies, 2026-11-29). Maybe batch items are validated against the pre-batch sheet. KiCad has no batch, but its Place Junction accepts a point on a pin end.
- A staged route (`POST /api/route`, nets `+3V3_JET +3V3`, keep_existing, discard_if_worse, width_override 0.2 mm) ran 147 s and added nothing, both nets reported unrouted; hand routing found clear paths on In2 and B.Cu. Could be a real "no path on outer layers" (dense top); check whether the router uses inner layers for a non-plane net (2026-11-29, snapshot scratchpad `snap/pre-jetroute.design.json`).

- `/api/state` reports a bottom-side footprint's SMD pads with front layers (`F.Cu`, `F.Paste`, `F.Mask`): C95 and C96 (flipped to the bottom, side "bottom") list `layers: [F.Cu, F.Paste, F.Mask]`, while the exported `board.kicad_pcb` correctly has `(layers "B.Cu" "B.Paste" "B.Mask")`. Clients that use pad layers for clearance (scratch `chk.py`) miss every bottom pad. KiCad flips pad layers with the footprint (`FOOTPRINT::Flip`). Dog board, 2026-12-01.

## Checked and fine (not bugs)
- Custom pads: GET /api/state pad `size` shows only the anchor (0.2 mm) but `custom.primitives` and `outline` carry the full shape, and the board export writes the primitives. Correct.

### 18. The `review` browser check's click on a DRC marker misses now and then (low, test flake) -- FIXED on `task-drc-fixes` (abdc7ab4: a real race, a board refetch refit the view; merged in `merge-bugfixes`)

- **What:** `review.check.js` "a left click on a marker selects it and its row in the dialog" failed in the `merge-router-input` gate (row none, 32 selected before and after: the click did nothing).
- **Evidence:** rerun alone it passed 7 of 11 times on the merge and 9 of 9 on `c1087c3e`. The two trees serve byte-identical UI bundles, and both servers return the same DRC report (marker 4, a silk overlap at (5.26, 12.62) mm, nothing within 3 mm). A failing run had the same view and click pixel as a passing one. The view's zoom itself differs from run to run (scale 3.1e-5 or 1.3e-4).
- **Fix idea:** before clicking, wait until the canvas's DRC list (`state.drc`) holds the report's markers after the rerun and the view has settled. The marker hit-test (`drcMarkerAt`) reads only the UI's own copy.


### 19. The DRC with "Test for parity between PCB and schematic" judges the board by KiCad's built-in 0.2 mm Default class, not the board's 0.15 mm (high: false errors) -- FIXED on `task-drc-fixes` (e9083ab3; merged in `merge-bugfixes`)

- **What:** `GET /api/drc?schematic_parity=1` on the dog board reports 27 `clearance` errors at "netclass 'Default' clearance 0.2000 mm" (U11's LGA pads, the LM5176 control row). The same board without the parity test has none, because there the Default class is the board's 0.15 mm (`board_rules.default_class`).
- **Cause:** for the parity test, `eda_kicad_engine::drc_with` calls `export_schematic`, which rewrites `board.kicad_pro` with `project_net_classes(model)`. That function writes the Default class with only its name, priority and schematic look: no `clearance`, `track_width`, `via_diameter` or `via_drill`. kicad-cli then falls back to KiCad's own Default values (0.2 mm clearance, 0.25 mm track). The other classes keep their numbers.
- **KiCad:** one project file holds the Default class's numbers for the board and the schematic alike, so running the parity test never changes the clearance rules.
- **Fix idea:** in `project_net_classes`, write the Default class's numbers from `model.board.default_class` as the other classes do (or keep the board export's `net_settings` when the schematic export writes the project). Add a test: a board with a 0.15 mm Default class and two tracks 0.17 mm apart passes the DRC both with and without parity.

### 20. A staged route rips up copper of nets it is not routing and leaves it unrouted (high) -- FIXED on `task-router-fixes` (444148e9: the window frees only the stage's nets; `discard_if_worse` also refuses a run with `lost_nets`; merged in `merge-bugfixes`)

- **What:** `POST /api/route {"nets": [OV, OV_SW, EN_UVLO, Net-(J27-Pin_2)], "keep_existing": true, "window_mm": 2, "discard_if_worse": true}` on the dog board (2026-11-28) deleted the hand-routed DGATE track (U8.1 to Q1's gate, `trk_1c6b854d29f7`, net not in `nets`), because it lay inside a rip-up window, and never routed it again. The reply still reported an improvement ("unconnected 314 -> 310", `worse: false`): the run's own gain hid the connection it broke.
- **KiCad / FreeRouting:** FreeRouting only rips up what it then routes again in the same pass, and a `fix`ed / `protect`ed wire is never touched. KiCad's router never removes another net's copper without re-routing it.
- **Fix idea:** in the window, rip up only copper of the run's own nets, or re-route every net whose copper was ripped. Either way, refuse (or undo) a run that leaves any connection unrouted that was routed before it, whatever the total count does.

### 21. A staged route of a plane net joins pads with long top-layer tracks and never drops a via to the plane (medium)

- **What:** `POST /api/route {"nets": ["GND"], "keep_existing": true, "discard_if_worse": true, "max_passes": 10}` on the dog board (2026-11-28, live build `6a05ca93`; In1.Cu is a `power` layer holding a whole-board GND zone) added 85 F.Cu tracks and 0 vias. Unconnected went 269 -> 234. The pads were chained to each other on F.Cu, one track 12.8 mm long. The 64 GND items were left for the fanout step and had a via spot within 1-2 mm almost everywhere; a via fanout script placed 101 vias with copper DRC clean and took GND from 64 to 6. The run was undone.
- **KiCad / FreeRouting:** FreeRouting treats a plane as a conduction area of its net. A pin of that net is connected once it reaches the plane, and a via onto the plane is usually the shortest way (FreeRouting's fanout pass exists for this). KiCad users drop each SMD power pin to the plane with a via next to the pad.
- **Check first:** whether `task-router-fixes` (bug 8's plane handling, fanout) already changes this; then whether the staged run's connection targets include the plane, or only the other pads.
- **Fix idea:** in a staged run, count a power-layer zone of the net as a connection target, so the shortest connection is pad -> stub -> via. Optionally offer a fanout-only mode (`fanout: "planes"`) that just drops SMD pins of plane nets to their plane.

### 22. The router lays tracks across a B.Cu SMD pad of a top-side footprint (high: shorts) -- FIXED on `task-router-bpad` (07c949ae: an SMD pad's copper layer from its own layer set, `Pad::on_back`; 0388e90e: `discard_if_worse` also refuses a run that adds copper errors, reply field `copper_errors`)

- **What:** a staged route of `SCL SDA INA_ALERT` (2026-11-28, live build `6a05ca93`, all copper fixed) put four SCL tracks on B.Cu straight across U10's pad 29 (GND). U10 is `Package_SO:HTSSOP-28-1EP_4.4x9.7mm_P0.65mm_EP3.4x9.5mm_ThermalVias`, a top-side part whose pad 29 has three parts: an F.Cu SMD rect 3.4 x 9.5 mm, 18 through-hole thermal vias, and a **B.Cu SMD rect 3.4 x 9.5 mm** (layers `B.Cu B.Paste B.Mask`). kicad-cli reported 4 `shorting_items` (SCL / GND). The run still reported an improvement (68 -> 53, `worse: false`), so `discard_if_worse` kept it; it was undone by hand.
- **Likely cause:** the DSN / obstacle builder takes an SMD pad's layer from the footprint side (front -> F.Cu), not from the pad's own layer set, so the B.Cu pad never becomes an obstacle.
- **KiCad:** `specctra_export.cpp` builds each padstack from the pad's own copper layers (`PAD::GetLayerSet`); a B.Cu-only pad on a front footprint is a padstack on the back layer. DRC treats it as copper on B.Cu.
- **Fix idea:** take every pad's copper layers from its layer set. Test: a front footprint with a B.Cu-only SMD pad; a staged route of a net that would cross it on B.Cu must go round it. Also: a staged run should refuse (`discard_if_worse`) when it adds shorts or clearance errors, not only when it loses connections (bug 20's check).

### 23. The grid router takes an SMD pad's layer from the footprint side (high: same as 22) -- FIXED on `task-router-bpad` (e50a983a: `eda_model::footprint::placed_pads_with_back`, shared with freeroute)

- **What:** `crates/grid/src/lib.rs` (~line 242) gives every SMD pad its footprint side's copper layer, as freeroute's `Plan::of_with` did before 07c949ae. A front footprint's B.Cu-only pad (U10's thermal pad 29 on the dog board) is then invisible on B.Cu to the grid router. Found by the task-router-bpad agent; not reproduced on the board yet.
- **KiCad:** a pad's copper layers are its own layer set (`PAD::GetLayerSet`).
- **Fix idea:** use `Pad::on_back(fp.side)` / the new `pads_with_layer()` there too.

### 24. The grid router keeps only one of several pads that share a pin number (medium) -- FIXED on `task-router-bpad` (26e2439a: one map entry per pad, `REF.N@k`; preflight ignores a pin's own sibling pads)

- **What:** the grid router's obstacle map keys pads by `"REF.PIN"`, so when several pads share a number (a split thermal pad, U10's 18 thermal vias + F.Cu + B.Cu pad 29, a connector shield) only the last one is an obstacle. Found by the task-router-bpad agent in `crates/grid/src/lib.rs`.
- **KiCad:** every `PAD` is its own item; pads with the same number are separate copper of one net.
- **Fix idea:** key by pad index (or REF + index), not by number.

### 25. Update Schematic from PCB shows "in sync" before its dry run is in (medium, UI race) -- FIXED on `task-backannotate-fix` (a19aefc1)

- **What:** the dialog listed its "in sync" line while `POST /api/back_annotate` was still in flight; an Update clicked then sent nothing, and the next dry run still listed the pin swap and label changes. Seen as `back-annotate` browser-check failures under load, on main 6a05ca93 too.
- **KiCad:** the dry run runs in the dialog's constructor and in `OnOptionChanged`; the dialog is never half-loaded.
- **Fix:** list nothing and keep Update disabled until the report for the current options arrives; drop late answers to old options.

### 26. Symbol Chooser's Select Columns empties the tree until the new search answers (low, UI race) -- FIXED on `task-backannotate-fix` (e6199b54)

- **What:** changing the shown columns starts a new server search, and until it answered the tree held only "-- Already Placed --" rows (`rescue-symbols` check failures in the gate environment, on main too).
- **KiCad:** `RebuildSearchTerms` re-scores the tree in place and never empties it.
- **Fix:** keep the previous answer to the same search words listed until the new one arrives.

### 27. A staged route bridges a 3 µm gap with a micro-segment that DRC calls dangling (low)

- **What:** a hand-drawn +3V3 B.Cu track ended at (184.510, 82.633) mm, 3 µm short of the next track's end (184.513, 82.633), so the two were not connected. A staged route of `SDA INA_ALERT +3V3` (2026-11-29, merge-bugfixes build) joined them with a new track starting mid-way along the first one, `(184.510, 81.8465) -> (184.513, 81.8495) -> (184.513, 82.633)`. kicad-cli DRC flags its 4.2 µm first segment as `track_dangling`, because its start lies on another track's middle rather than an end. The root cause was my drawing error (fixed by ending the track on the exact point). The tool part: a bridge like this should end on an endpoint or merge with the track, not leave a micro-segment.
- **KiCad:** the interactive router snaps to item anchors, and `TRACKS_CLEANER` merges collinear and overlapping segments and drops micro-segments.
- **Fix idea:** after a staged run, merge new segments that overlap existing same-net copper and drop segments shorter than a few µm (as `TRACKS_CLEANER` would).

### 28. A staged run that only rips up its own net's copper and routes nothing is kept (low)

- **What:** `POST /api/route {"nets": ["Net-(J2-Pin_1)"], "keep_existing": true, "window_mm": 5, "discard_if_worse": true}` (2026-11-29, merge-bugfixes build) deleted the hand-drawn pin escape stub of that net (inside its window), routed nothing, and was kept: `-1 track, +0`, `discarded: false`, because the unconnected count did not change. The pin sits inside another net's pour on both layers, so the stub was its only way out; after the run the net cannot be routed at all without redrawing it.
- **KiCad / FreeRouting:** FreeRouting only rips up what it routes again in the same pass; a pass that ends worse or equal is rolled back to the board before it.
- **Fix idea:** `discard_if_worse` should also discard a run that removed copper and gained nothing (no fewer unconnected items), or the window should not free copper of a net the run then leaves unrouted.

### 29. The studio's `routing_connectivity` check ignores zones, so a board kicad-cli calls fully connected fails it 31 times (medium)

- **What:** on the routed dog board (2026-11-29, merge-bugfixes build) kicad-cli DRC reports 0 unconnected items, but GET /api/state `checks` lists 31 failing `routing_connectivity` findings, e.g. "+3V3 pads not connected to C33.1: C34.1, C39.1, ... (joined by the In2 +3V3 plane)", "VBAT_F pads not connected to C44.1: D1.1, F1.2, J27.1, Q1.1..." (joined by the VBAT_F F/B pours), "HGATE pads not connected to Q2.4: U8.8". Every command reply then carries "197 failure(s)", so real placement/routing failures drown in false ones.
- **KiCad:** connectivity (`CONNECTIVITY_DATA`, the ratsnest and DRC's unconnected test) counts zone fills as copper of their net; a pad in a filled zone of its net is connected.
- **Fix idea:** build the gate's connectivity from the same model the ratsnest uses, zone fills included (or reuse kicad-cli's unconnected list when a fill exists).
- **Also seen (not bugs, studio-only rules stricter than KiCad):** `routing_via_in_pad` flags same-net power vias in FET/shunt pads; `routing_track_width` flags 0.2 mm escapes of 0.4 mm-class nets at 0.5 mm-pitch pins; `placement_refdes_clear` flags labels over neighbouring courtyards. KiCad DRC passes all of these by default; worth making them warnings, or tying them to the board's own rules.

### 30. Optimize the router: a staged route of 1–3 nets takes minutes, not seconds (medium, speed) -- TODO

- **What:** on the dog board (2026-11-29, merge-bugfixes build, 16-core host) `POST /api/route` with `keep_existing: true` took 1559.3 s for 3 nets (`SDA SCL INA_ALERT`, +75 tracks +40 vias) and 170.4 s for 1 net (`+3V3`, +57 tracks +24 vias). Routing a few nets on a 160 x 100 mm 4-layer board should take seconds, so the time is likely overhead (whole-board export to FreeRouting per run, optimizer passes, re-checks per pass); not yet profiled.
- **KiCad / FreeRouting:** FreeRouting routes one net of this size in well under a second on a board of a few hundred nets; the optimizer is the slow part and can be turned off or capped.
- **Fix idea:** time one staged run per phase (export, autoroute, optimize, import, DRC) and fix the hot phase; then consider routing far-apart nets in parallel windows. A GPU would not help: net-by-net path search is serial and branchy.
- **Also optimize (same TODO):** the routes it produces meander (IMU_INT2 got 15 vias; one SDA route loops round the board); a cleanup pass that shortens routes and drops needless vias, like FreeRouting's optimizer or KiCad's interactive router "Optimize" step, would save hand cleanup.

## Board design follow-ups (dog_power_supply, not tool bugs)

### D1. Leg power strips are thin for the 10 A leg converters -- DONE 2026-11-29 (review fix 3: B.Cu strips widened to 6 mm plus F.Cu corridor pours, 27/51/32/31 VLEG vias; necks left: leg 3 3.8 mm over x 82-94, leg 4 2.6 mm for 2 mm at J23)

- **What:** each leg's VLEGn copper from the shunt to its 3 servo connectors goes through three 0.5 mm vias (about 8 A together) and a B.Cu-only strip 3.2 mm wide in 1 oz copper (28.5 mm long on legs 1 and 4, 48.7 mm on legs 2 and 3). IPC-2221 outer layer: 5.5 A at a 10 °C rise, 7.5 A at 20 °C, 10 A (the TPS56A37 rating) at about 40 °C; 7.5 mΩ / 0.75 W at 10 A on the long strips.
- **Fix when needed:** widen each B.Cu strip to about 6 mm (10 A at about a 14 °C rise) and add 3 more vias at each hand-off. Alternative: 2 oz copper, if the fab's 2 oz track and gap minimums allow the 0.2 mm signal tracks.
- **Note:** the TPS56A37 limits at a low-side valley of 10 / 12 / 13.8 A (min / typ / max; datasheet ILS_OCL), so a stalled leg can pull about 12-14 A before the converter limits it, not 10 A.
- **Decide by:** the servos' stall current; three stalling at once above about 6 A per leg needs the fix.

### D2. Servos stay driven when the Jetson shuts down (medium) -- DONE 2026-11-30
- R25 pulled SERVO_OE (PCA9685 /OE) to GND, so the PWM outputs stayed enabled with the last duty cycle while the Jetson was off or rebooting.
- **Fix:** Q8 BSS138 (C7420339) inverts a new SERVO_EN line from J13 pin 29: gate pulled down by R97 100k (C25803), drain on /OE, which R25
  (10k, now a pull-up) holds at +3V3. Jetson off, booting or pin floating -> /OE high -> outputs off (LEDn low, servos limp). No pull-up
  faces the Jetson pin, so the fix-8 no-back-power rule holds. Firmware: drive pin 29 HIGH to enable the servos (was low).
- Still open: a servo-rail enable (bucks' EN pins) if the servos must also lose power, not just their PWM.

### D3. No protection on the leg cables (medium)
- The VLEGn rails leave the board on servo leads with no PTC or TVS; a shorted servo cable is limited only by the converter's current limit (about 12-14 A). Consider a TVS per leg and a resettable fuse per connector group.

### D4. Signals still near switch nodes (low)
- SCL and SDA run about 3.3 mm at 0.3-0.4 mm from SW1 / U2 SW; J9 PWM runs 7.6 mm at 0.36 mm from U9 SW; IMU_INT2 crosses SW1 on B.Cu; INA_ALERT runs 17 mm at 0.9 mm. Detours were blocked (review fix 6). Push-pull or I2C-filtered, so left.

### D5. Current-sense pairs on legs 1, 3 and 4 diverge (low)
- The INA226 IN+/IN- pairs are not routed together from the shunt (Kelvin) to the IC; leg 2 is. Re-route as tight pairs if the current readings are noisy.

### D6. U1 and U2 have no via at the PGND pad (low)
- Datasheet layout rule asks for at least 2 PGND vias at the pad; U3/U4 got one each, U1/U2 none (blocked by C3/C11 GND pads and the J1/J5 PWM traces on B.Cu). They reach a GND via about 1.2 mm away through the input cap's GND pad.

### D7. +3V3 east feed loops round R27 on B.Cu (low, cosmetic)
- After the fix-8 rework (+3V3_JET), the +3V3 feed to the loads east of x 170 runs a 22 mm 0.4 mm B.Cu loop round R27 (the In2 +3V3_JET trace walls the short way). Fine for the few mA it carries.

### D8. Servo inductors L1-L4 at saturation in current limit (medium; review 2 M2)
- FXL1040-4R7-M: Isat 15 A, heating 9 A. TPS56A37 valley limit 10-13.8 A plus 1.34 A ripple puts the peak at 11-15 A in a stall. Molded cores saturate softly: heat, not instant failure. No 11.5 x 10 mm part has a higher Isat (AAPS1050M4R7A C54425770 is 15 A / 11 A, 14 mOhm); FXL1360-4R7-M C526021 (24 A Isat, 13.5 x 12.6 mm) needs a re-layout of all four bucks.
- **Kept for rev A; firmware must cut a stalled leg** (INA226 alert per leg, over about 8 A for over about 0.5 s). Revisit with the servos' real stall current.

### D9. Bench checks and firmware notes from review 2 (low)
- Servo-buck output capacitance (3 x 22 uF + 470 uF) is above TI Table 7-2's maximum: bench a 0-5 A load step per leg at 9 V and 12.6 V; tune C35-C38 (100 pF feed-forward) if ringing.
- LM5176 CSLOPE (330 pF) not cross-checked against Eq. 26: look for sub-harmonic oscillation at 9 V input.
- R90 (0.5 mOhm battery shunt) on a generic 2512 land: calibrate U16's gain in firmware against a known current.
- Jetson loses power abruptly on J27 off or UVLO: shut the Jetson down first; a power-off-request line to a spare J13 GPIO is a rev B idea.
- Firmware: write 0x00 to the muxes (0x76, 0x77) before Jetson shutdown; drive SERVO_EN (J13 pin 29) high to enable servos.
- L5 (TPS54202 inductor, Isat 3.5 A) is below the converter's 3.9 A max current limit; only matters for a +3V3 short on a joint-sensor cable.
- Servo-buck input ceramics (2 x 22 uF 1206 per leg) carry about 2.5 A RMS each; watch their temperature on the bench.
- **Fixed in review 2:** M1 C96 1 uF on EN/UVLO (filters servo-surge dips, tau about 9 ms); M3 fuse not in BOM: buy Littelfuse 0297030.WXNV (LCSC C151098) and fit by hand.

### D10. Layout review 2 items kept for rev A (low-medium)
- **Fixed in review 2:** M1 LM5176 boost loop: 3 GND vias at R60 pad 2 and 1 more at C62, so the loop returns through In1 under the parts. m5 via-in-pad: 7 x 1.0/0.5 vias moved off the R77/R86 shunt pads, C29 and L1-L4 pad 2 (each 1.3-2.3 mm, still inside both pours); the Q3 drain-pad via stays (no legal spot; large pad with discrete paste windows).
- Leg strip necks (2.6 mm) at the INA226 GND vias (173.13, 74.88) U13 and (82.97, 102.9) U14: any GND via there lands in the B.Cu strip; short necks, accepted. D7's +3V3 loop also narrows leg 2 to 3.8 mm for 6 mm.
- Leg 2 has no B.Cu bypass at R80 (B.Cu under it is VLEG2): 10 A crosses a 1.1 x 1.2 mm F.Cu neck (21 mV). Widen by moving C15's GND finger in rev B.
- Joint-sensor I2C and PWM lines run under L1-L4 (F.Cu) and L6 (B.Cu); some about 1 mm from SW copper. Watch for sensor read errors; rev B: route them away from the inductors.
- D6 likely medium, not low: with 1 oz and no PGND vias, U1/U2 could reach thermal shutdown at about 10 A sustained.
- Main I2C bus about 110-150 pF: run it at 100 kHz (or 2.2k pull-ups for 400 kHz).
- TPS54202 input-cap loop closes through In1 vias (C51/C52 to U9 pin 1). VJETSON is a 1.0 mm track (fine for the Jetson's about 1.3 A). J26 "+" silk overlaps F1's outline (known DRC warning).

### D11. Review round 2 (2026-12-01)
- **Fixed:** R52 / R76 10k -> 100k (Jetson 40-pin header pins go through TXB0108 auto-direction shifters, about 4 kOhm drive; 10k pull-ups left a 0.94 V "low" against a 0.99 V VIL). Power-switch cable: R54 moved to the battery side (VBAT_F -> R54 -> J27.2, J27.1 -> EN_UVLO), so both switch wires are limited by 69.8k instead of the 30 A fuse; thresholds unchanged. 12 more vias moved to keep a 0.15 mm mask web from pasted pads (L1-L4 pad 2, R90, C48, Q2, C15, C16, R77/R80 sense side). TDSON pad paste margins restored in the fab patch.
- **Kept:** small track-fed GND/+3V3 vias that still touch pad edges (C76, C83, C95, U6/U7 pins and others); VBAT_MID vias at the Q1/Q2 drain-pad edge (no legal spot); THT parts' CPL origin is pin 1 (JLC places THT from the holes).
- **Check on the bench / with the carrier:** the Jetson carrier's own pull-ups on pins 3/5 (with a mux channel open SDA/SCL see 4.7k || 2.2k, add the carrier's and it may pass 3 mA); R89 / R93 10k on Jetson inputs (INA_ALERT, CAL_BTN) through the TXB0108.
- **Rev B ideas:** ESD arrays on the 12 joint-sensor cables (J14-J25); C61 (C46528074) has low stock (about 30), C19270709 is an in-stock fallback with higher ESR.
- Layout round 2 extras: U1-U4 SW pin stubs widened 0.25 -> 0.35 mm (widest the pins allow). Kept: no room for more 1.0 mm vias at the R90.2 VBAT feed (1.8-3 A per via only at the 30 A fuse limit); D1 understates the leg necks: VLEG3 at J20 and VLEG4 at J23 are 1.5 mm B.Cu-only for about 2 mm (VLEG3 strip 6.4 mOhm, VLEG4 2.7 mOhm), rev B: move J20/J23 out of the strips; LM5176 CS runs 0.3-0.6 mm from SW2 (C79 at the pin), INA_ALERT 20.8 mm at 0.16 mm from HDRV1 on B.Cu (corrects D4).

### D12. Review round 3 (2026-12-01)
- **Fixed:** INA_ALERT and CAL_BTN are open-drain inputs to the Jetson through its TXB0108 header shifters (about 4 kOhm keeper): with 10k pull-ups a released line only rises to 0.88-0.94 V and latches low. R89 10k -> 1.5k (C22843), R93 10k -> 1.2k (C22765), R94 1k -> 100 Ohm (C22775): idle about 2.4-2.5 V.
- **Bench-check:** while the Jetson boots, its SoC default pulls (through the TXB0108) set J13 pin 29 (SERVO_EN) and pin 31 (I2C_MUX_RST), not R97/R52. If pin 29 idles high during boot, the servos keep their last PWM through a reboot: measure it; rev B: move SERVO_EN to a header pin that defaults low. Firmware drives pin 31 HIGH as an output.
- **Firmware rule:** never enable U7 (0x77) channels 4-7: their SD/SC pins are unconnected (floating).
- **Rev B:** a short on a joint-sensor cable (J14-J25 pin 2, +3V3) drops the whole +3V3 logic rail (PCA9685, muxes, INA226s); add a PTC/load switch per connector group or a separate sensor LDO.
- **Round 3 fab/layout:** fixed in the fab patch: U10 (LM5176) paste windows at y +-3.56 dropped (TI PWP0028V exposed pad is at most 2.94 x 5.62 mm; the generic HTSSOP-28 EP3.4x9.5 footprint put 4 windows wholly outside it). ORDER-NOTES now covers every keyed connector (J13, J14-J25, J27, J28) and SW1, and no longer names a 0.5 oz-inner stack.
- **Kept for rev A, bench-check:** LM5176 hot loops are large (buck about 125 mm^2 C60 -> Q3 -> Q4 -> R60 -> GND; boost about 105 mm^2 via C62): C60/C62 already bridge to the GND band at R60.2, so an extra cap would only shave 10-20 %; measure SW1/SW2 overshoot at 12.6 V in, full load (40 V FETs; worst estimate about 35 V). Rev B: re-place C57-C60 / C62-C66 and Q3-Q6 around R60 per LM5176 Fig 10-1, move U10 closer (gate drives 15-31 mm).
- **Rev B notes:** Q1/Q2 drain copper is small (about 1.3 cm^2 for both): fine below about 20 A sustained, 70-100 K rise near 30 A. Signal gaps to switch nodes are 0.16-0.21 mm (SCL near BOOT1/SW1/BOOT2, J9_SCL near LDRV1), closer than D4 says. Servo headers J1-J12 are 3 A/pin generic headers (stall 3.3-4.7 A/pin). R90.2 has two tented VBAT vias whose ring overlaps the pad by 0.075 mm. LM5176 uses the generic HTSSOP-28 land (1.1 x 0.4 mm pads vs TI 1.5 x 0.45 mm); Q1-Q6 use the TDSON-8-1 land, not the FL variant's fused source pad.
- **Final check (round 4, one reviewer on the exact upload zip):** no blockers, no majors. Fixed after it: U10 paste windows narrowed to 1.3 mm at x +-0.8 (paste 2.90 x 4.96 mm, inside TI's 2.94 x 5.62 max pad); ORDER-NOTES corrections (SW1 is SMD, no edge-rail claim, stock wording); schematic notes for the INA_ALERT and button pull-ups updated. Fab export = `work/dog_power_supply/fab-tools/fab_export.sh` (studio exports + `fabpatch.py` restore of aperture pads and pad margins + kicad-cli plot); needed until the BLOCKER bug above is fixed.
- **Patch retired (2026-12-01):** after the BLOCKER fix merged (main `27ec3b3f`, live studio switched), U10 is on the project footprint `dog_power_supply:HTSSOP-28-1EP_4.4x9.7mm_P0.65mm_EP3.4x9.5mm_ThermalVias_LM5176_PWP0028V` (the library one with TI's six 1.3 x 1.4 mm paste windows; copper pads identical). `fab_export.sh` now plots the studio's board as written: all 13 files of the Gerber zip (11 layers, PTH, NPTH) are identical to the ordered rev A package but the creation date, CPL identical, BOM differs only in U10's footprint name (same LCSC C442493). DRC 2 silk_overlap / 0 unconnected, ERC 1 excluded (unchanged). `fabpatch.py` kept as `fabpatch.py.retired`.
- **Independent check of the patch-free export (2026-12-01):** no blocker, no major. Gerbers + drill identical to rev A but timestamps; every footprint's pads match its library; 67 pads numbered "" on the board = 64 aperture pads (Q1-Q6 9 each, U10 6, U8 4) + J26's 2 plated pegs + F1's NPTH. Minor notes:
  - **Studio bug (new): U8's exposed pad lost the library's `(zone_connect 2)`** on the board copy (no effect here: the pad is on no net). A pad's own zone_connect from the library is not kept.
  - **Rev B:** U10's EP mask opening is the full 3.4 x 9.5 pad with 18 untented vias inside (TI: mask-defined 2.94 x 5.62 and vias filled/plugged/tented). Paste 6 windows = 66% of TI's 0.125 mm stencil, none over a drill. Rev A: X-ray or look for voiding on the first boards.
- **Independent code review of the fix (1720147d..27ec3b3f, 2026-12-01):** correct on its path (a part placed from a library footprint: 12 footprints x 6 angles x both sides pass kicad-cli's library check, round trip stable, Change Footprint swaps the aperture set). Gaps left, none a regression, none hitting the dog board as it stands (its aperture-pad parts are all top side and were verified pad by pad):
  - **MAJOR, FIXED on `task-aperture-pads-2`: Footprint Editor open-from-board + save-to-board drops every aperture pad and the library pad margins** (`fp_editor.rs` ~442 `from_engine_footprint`, ~614 `to_engine_footprint` -> `aperture_pads: Vec::new()`, `ir.rs:4372`). Reproduced: TDSON U1 9 -> 0 "" pads, pad 1 loses `solder_paste_margin -0.05`. Fix: Ctrl+E's copy gets the pads on no copper the board writes (`eda_kicad::aperture_pads::board_aperture_pads`, as editor pads with their layers and margins), each copper pad's layer set and the library pads' paste margins (`board_footprint` now reports them); Update Footprint on Board puts the copy's back (the facts of the copy's `.kicad_mod` on the footprint, `library_pad_facts`, or the record's `aux_pads` when the record holds the footprint's own, its text kept while nothing changed). Also kept: the drain's `F.Cu`-only layer set, lost before too. Tests: `crates/cli/src/aperture_pads_tests.rs` (both paths, top and bottom, an edit, read back), `web/studio/e2e/aperture-pads.check.js` (Ctrl+E, save, Ctrl+E again).
  - **MAJOR, FIXED on `task-aperture-pads-2`: Update Footprint or a flip drops aperture pads of a bottom-side part** (`pcb.rs:1919` keeps a record's `aux_pads` only when `courtyard_bottom == bottom`; `exchange_footprints`' record leaves it false). Reproduced: WSON on bottom 4 -> 0 after Update; imported board + `eda board flip U1` 9 -> 0. Fix: the writer flips a record's pads with no copper onto the other side (`FOOTPRINT::Flip`: read in the record's frame, `record_aperture_pads`, written as the library's are on that side, uuid and net kept); the record path and the library path still never both write (the record's are written only while it holds the footprint's own, when the library's are off). Tests: exchange on the back and the front, flip after import top -> bottom and bottom -> top and back, each held against the library footprint put on that side and read back.
  - MINOR, FIXED for aperture pads on `task-aperture-pads-2`: custom/chamfered aperture pads on half-turned footprints fail kicad-cli's library check (`half_turn_pad` turns the pad, not its primitives; same geometry; copper custom pads already do this). An aperture pad is now turned as `PAD::Flip` turns it (`half_turn_aperture_pad`); kicad-cli finds TDSON-8-1 on the back the library's (placed, after Ctrl+E, after Update: `kicad_cli_finds_the_footprints_the_librarys_placed_after_ctrl_e_and_after_an_update`, slow tier). Custom copper pads keep the old form (a board already read holds it).
  - TODO (found while testing, predates): a footprint read from a board file and flipped here is `lib_footprint_mismatch` to kicad-cli even with its aperture pads stripped (TDSON-8-1, both directions; not bisected further). Seen in the file: its courtyard items (`courtyard_bottom`) are dropped for a polygon on the other side, and its 3D model is written with a 180 turn (it stays in the file's frame, `library_frame` false). Its pads on no copper are where the library's footprint flipped has them (`a_flip_of_a_board_files_footprint_takes_its_aperture_pads_to_the_other_side`). MINOR: pre-9.0 library zeros (`solder_*_margin 0`) on aperture pads would be written as explicit 0 overrides (no installed library has one). MINOR: aperture pads are in no studio pad list (3D view, router, studio checks miss them; non-plated holes among them too). MINOR: a footprint whose pads are all aperture pads is refused as "no pads" (predates).
- **Re-check of the final package (round 5, sha256 c54df0f0...):** no blockers, no majors. Notes: J26 (XT60) mounting-peg pads are 1.1 x 2.2 mm vs the library's 0.9 x 2.0 (same slot, 0.25 mm ring; deliberate); 10 cosmetic track_not_centered_on_via and the expected U10 lib mismatch show only with the suppressed checks on. ORDER-NOTES wording updated afterwards (D2/D4 cathode directions); Gerbers/BOM/CPL in the zip are byte-identical to the checked package.
