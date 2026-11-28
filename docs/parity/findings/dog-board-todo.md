# TODO: bugs found while laying out work/dog_power_supply

Found by using the live studio on a real board (dog_power_supply, 160x100 mm, 4 layers, 258 parts). Each item: what happens, how to reproduce, the KiCad behaviour, status. Add new items at the bottom; mark fixed items with the branch that fixed them.

## Open

### 1. Placer uses a symmetric courtyard box (high) -- FIXED on `task-offcentre-courtyard` (3d7a37c3; merged into the gate, full suite pending before push)
- Left by that branch: the placer still keeps courtyards apart by their bounding box, not the polygon (an L-shaped courtyard is judged more loosely by kicad-cli); the Bookshelf export and the `size` readout (item 4) are still symmetric; the cypress placer's search still aims at the origin (its accept/refuse uses the real box).
- **What:** `eda_model::footprint::placed_courtyard` (crates/model/src/footprint.rs:311) builds the placer's courtyard as a box centred on the footprint origin (`courtyard_half`). For footprints whose origin is pin 1 (connectors, pin headers) the box is up to twice the real size.
- **Repro:** on a 160x100 mm board, `place_at` J13 `Connector_IDC:IDC-Header_2x20_P2.54mm_Vertical` anywhere -> "that position puts the part's courtyard on or past the board edge"; `place_region centre` -> "no collision-free pose". Real F.CrtYd is x -4.68..6.22, y -5.6..53.86 (10.9 x 59.5 mm); the placer uses 12.4 x 107.7 mm.
- **KiCad:** `FOOTPRINT::GetCourtyard` / `GetBoundingBox` use the real F.CrtYd/B.CrtYd outlines. `placed_courtyard_box` (footprint.rs:323) already does this but the placer doesn't use it.
- **Blocks:** every connector on the dog board (J1-J28).

### 2. Edge.Cuts drawn on a new board do not become the board outline (high)
- **What:** on a board made by File > New Project (empty `placement.outline`, `drawings.outline_is_shapes` false), `add_shape` of a rect on Edge.Cuts (plus `set_corner_radius`) draws the shape, but `outline_is_shapes` stays false. The placement gate keeps failing `placement_outline` "outline needs at least 3 points" and `place_*`/`autoplace` have no outline.
- **Repro:** new project -> `{"op":"add_shape","shape":{"kind":"rect","layer":"Edge.Cuts",...}}` -> GET /api/state: `outline_is_shapes: false`, `checks` has `placement_outline`.
- **KiCad:** the board outline is always built from the Edge.Cuts items (`BOARD::GetBoardPolygonOutlines` -> `BuildBoardPolygonOutlines`); there is no separate outline polygon. A board whose outline polygon is empty should switch to shapes (as `import_graphics` with `replace_outline` does, crates/ops/src/import_graphics.rs:290-317) when the first Edge.Cuts shape is added.
- **Workaround used:** deleted the rect and imported the same rounded rectangle as an SVG on Edge.Cuts with `replace_outline: true`.

### 3. /api/cmd runs the wrong command silently when the body has no `cmd` wrapper (medium)
- **What:** /api/cmd reads only `req["cmd"]` (crates/cli/src/studio.rs ~1214). A body like `{"op":"on_sheet","sheet":"sheet_X","cmd":{inner}}` (the wrapper left out) is not rejected: `req["cmd"]` is the inner command, so it runs on the **root** sheet instead of sheet_X.
- **Repro:** POST `{"op":"on_sheet","sheet":"<sub-sheet id>","cmd":{"op":"sch_edit","verb":"edit_text","id":"<text on that sub-sheet>","text":"x"}}` -> "no text with this id" (it looked on the root). Design-wide commands such as `set_symbol_fields` appear to work, which hides the mistake; a sheet-local add would land on the wrong sheet.
- **Fix idea:** reject a body whose top level has `op` (or any key other than `cmd`/`strict`) with a clear error.

### 4. /api/state `parts[].size` is twice the largest extent from the origin (low)
- **What:** for J13 the state reports `size: [12.44, 107.72] mm`; the real courtyard is 10.9 x 59.5 mm. Same root cause as item 1 (`courtyard_half` * 2). After item 1 lands, the size (or a new `courtyard` box field) should report the real box so clients can plan placement.

### 5. Moves that overlap courtyards are accepted silently with `strict: false` (low, usability)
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
- **What:** dog_power_supply, with `board.pours` set to GND In1 / VBAT In2 (workaround for item 8): pass 1 routes 412 of 719 items in 169 s; pass 2 routes 111 of 415; pass 3 has 370 left. Failures are spread over 71 nets (+3V3 30, GND 26, VBAT 20, I2C, feedback nodes). With 20 passes, rescue passes, a possible full re-route and up to 10 optimizer passes, one run takes over 2 h on one core.
- **Java FreeRouting 2.5.0 on KiCad's DSN of the same board** (2026-11-27) stalls the same way: pass 1 leaves 53 connections unrouted (all four layers as signal layers) or 122 (In1 as a real GND plane). Every later pass is worse (155-293 unrouted) and it falls back to the pass-1 board. So most of this is the board's density plus FreeRouting's own behaviour, not the port. The port's pass-1 figure (307 of 719 items, zones ignored) is still much worse, partly because of item 8. Re-measure once item 8 is fixed.
- **Tooling:** branch `task-route-progress` (worktree `agentic-eda-routeprog`) adds `EDA_ROUTE_PROGRESS=1` progress lines, including the failed nets per pass and the net-number map. This is the start of item 7's fix.

### 10. Note (KiCad behaviour, not our bug): KiCad's DSN has no `plane`, so FreeRouting routes signals across power layers
- Current KiCad (`specctra_export.cpp` ~1300, "Specctra treats (plane ...) as pins") writes every copper zone as a `protect` `(wire (polygon ...))` and never as `(plane ...)`. FreeRouting 2.5.0 treats a protected zone polygon as conduction copper, not an obstacle, so on the dog board it laid 4.4 m of signal track on the In1 GND / In2 VBAT layers. A layer typed `power` in Board Setup gets `(type power)`, but FreeRouting logs "declared as a power layer but no plane is defined for it. It will be treated as a signal layer."
- Workaround used: post-process the DSN, adding `(plane GND (polygon In1.Cu ...))` to the structure and dropping In1's wire polygon. FreeRouting then keeps In1 clear.
- For our port (item 8): a zone on a layer typed `power` should become a plane the router does not cross. Every other zone should be conduction copper of its net.

### 11. The router can only route the whole board at once (high, the main usability gap found) -- FIXED on `task-route-progress` (7e71f195, 61589797, d9e28f30: POST /api/route and `eda board route` take nets / keep_existing / window_mm / width_override / discard_if_worse / drc; one undo step; diff in the reply; no UI yet; merged in `c1087c3e`). Open: windows around long connections rip far too much (cap the window like stage.py `--maxwin`).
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

### 17. The autorouter's `--fanout` run never ends on the dog board (rescue pass loops in `split_trace`)
- **What:** with FreeRouting 2.5's fanout on (`eda board route --fanout`, task-router-input 721283c9), two runs on a copy of the dog board stalled in rescue pass 23 (items 160-180) for over 25 minutes each in `RoutingBoard::normalize_at` -> `split_trace` (perf trace). `split_trace` rescans and starts over after every split, so a split that keeps succeeding never stops.
- **Repro:** copy of `work/dog_power_supply`, `eda board route -C . --keep-existing --fanout`.
- **KiCad / FreeRouting:** FreeRouting 2.5 finishes the same DSN (102 left). The loop is in the existing normalization port, not the new fanout code; fanout only reaches it.
- **Fix idea:** compare `split_trace` / `normalize` with FreeRouting's `RoutingBoard.normalize` and its stop condition. Fanout stays off by default until then.

## To reproduce before filing
- `eda board route -C <copy>` fails with "no footprint geometry for U1" when run from the board's parent directory; `-C .` from inside the board folder works (reproduced by the task-route-progress agent, 2026-11-27). The one cwd-relative read found: a relative `intent` in board.json resolves against the process cwd, not the board folder (crates/cli/src/board.rs:197). Also hits `eda board serve` (2026-11-28, c1087c3e): a copy of dog_power_supply served with `-C dog_power_supply` from its parent answers every `/api/state` with "this part resolves to no footprint, so its area is unknown"; `cd dog_power_supply && eda board serve -C .` works. The live studio works only because it is given `--workspace work`. Narrowed by the task-router-input agent: it is the **relative** `-C` path that fails (`-C dog` fails; an absolute `-C /abs/dog` works from the parent too), so a board path resolves against the wrong base, probably the `${KIPRJMOD}` project footprint library.
- `move_exact` with `rotate_millideg` once left a part at rot 0 instead of 180 (C3, first run of the placement script); a later identical call worked. Not reproduced yet. The script now uses `rotate {quarter_turns}`.

## Checked and fine (not bugs)
- Custom pads: GET /api/state pad `size` shows only the anchor (0.2 mm) but `custom.primitives` and `outline` carry the full shape, and the board export writes the primitives. Correct.

### 18. The `review` browser check's click on a DRC marker misses now and then (low, test flake)

- **What:** `review.check.js` "a left click on a marker selects it and its row in the dialog" failed in the `merge-router-input` gate (row none, 32 selected before and after: the click did nothing).
- **Evidence:** rerun alone it passed 7 of 11 times on the merge and 9 of 9 on `c1087c3e`. The two trees serve byte-identical UI bundles, and both servers return the same DRC report (marker 4, a silk overlap at (5.26, 12.62) mm, nothing within 3 mm). A failing run had the same view and click pixel as a passing one. The view's zoom itself differs from run to run (scale 3.1e-5 or 1.3e-4).
- **Fix idea:** before clicking, wait until the canvas's DRC list (`state.drc`) holds the report's markers after the rerun and the view has settled. The marker hit-test (`drcMarkerAt`) reads only the UI's own copy.

