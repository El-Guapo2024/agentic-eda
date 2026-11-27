//! HTTP handlers for the interactive router (`eda_pns`, gap #7's stage 4):
//! `POST /api/route/{start,move,fix,undo_segment,via,finish,cancel}`.
//!
//! One `RouteCell` (a `Mutex<Option<Router>>`, set up once in
//! `studio::serve` alongside its sibling `Job`/`glb_job` cells) holds the
//! in-progress session across the whole gesture: `start` builds a fresh
//! `eda_pns::Router` from the board as it stands right now and stores it;
//! `move`/`fix`/`undo_segment`/`via` all just borrow it back out of the
//! mutex and forward into its methods, so none of them re-read or
//! re-flatten the board -- the one thing the task's "keep per-request work
//! small" instruction is most worried about. `finish`/`cancel` take the
//! session back out of the cell, ending it either way.
//!
//! Preview state never touches `design.json`: only `finish`'s
//! `Cmd::CommitRoute` (`crates/ops/src/lib.rs`) goes through
//! `board::step`, the same single seam every other board edit uses, so it
//! gets the same undo-stack/activity-log treatment as a hand-typed `Cmd`.

use eda_model::units::{mm, Nm};
use crate::board;
use eda_model::ir::Point;
use eda_model::via_extra::ViaKind;
use eda_pns::line_placer::{FixOutcome, Preview};
use eda_pns::router::Router;
use eda_pns::settings::{Mode, OptEffort, RoutingSettings};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Mutex;

pub type RouteCell = Mutex<Option<Router>>;

fn body_json(body: &[u8]) -> Value {
    serde_json::from_slice(body).unwrap_or(Value::Null)
}

/// A length, a whole number of nanometres: the studio sends the cursor as it converted it from the screen, which is not always whole
/// (`32000.000000000004` after Backspace warps it), and such a number is rounded -- not read as missing, which put the head at 0.
fn num(v: &Value, key: &str, default: Nm) -> Nm {
    v.get(key).and_then(|n| n.as_i64().map(Nm::new).or_else(|| n.as_f64().filter(|f| f.is_finite()).map(Nm::kiround))).unwrap_or(default)
}

fn point_of(v: &Value) -> Point {
    Point { x: num(v, "x", Nm::ZERO), y: num(v, "y", Nm::ZERO) }
}

fn pts_json(pts: &[Point]) -> Value {
    json!(pts.iter().map(|p| [p.x, p.y]).collect::<Vec<_>>())
}

fn err(message: impl Into<String>) -> Value {
    json!({ "ok": false, "message": message.into() })
}

/// `req.mode` ("mark_obstacles" | "walkaround" | "shove"), defaulting to
/// `Mode::Walkaround` when absent or unrecognized -- KiCad's own default,
/// and shared by `start`/`drag_start` so a route session and a drag
/// session read the one `RoutingSettings::Mode` field the same way (see
/// `web/studio/src/components/RouterSettingsDialog.tsx`, the frontend's
/// one place that actually lets a person choose it).
fn mode_of(req: &Value) -> Mode {
    match req.get("mode").and_then(Value::as_str) {
        Some("mark_obstacles") => Mode::MarkObstacles,
        Some("shove") => Mode::Shove,
        _ => Mode::Walkaround,
    }
}

/// The router's `ROUTING_SETTINGS` a request carries: `req.settings`, an object with any of
///
/// - `mode` (`"mark_obstacles" | "walkaround" | "shove"`), `optimizer_effort` (`"low" | "medium" | "full"`),
/// - the Interactive Router Settings dialog's switches `shove_vias`, `jump_over_obstacles`, `remove_loops`, `smart_pads`,
///   `allow_drc_violations` (`CanViolateDRC`), `free_angle_mode`, `fix_all_segments`, `smooth_dragged_segments`,
///   `optimize_entire_dragged_track` ("Optimize entire track being dragged"), `auto_posture` ("Use mouse path to set track posture"),
///   `corner_mode` (`"mitered_45" | "rounded_45" | "mitered_90" | "rounded_90"`, the Track Corner Mode actions), and
///   `snap_to_tracks` (the magnetic setting `checkSnap` hands the router, not a row of the dialog),
/// - the limits `shove_iteration_limit`, `shove_time_limit` (milliseconds), `walkaround_iteration_limit`,
///   `via_force_prop_iteration_limit` and `walkaround_hug_length_threshold`, which KiCad keeps in the settings file only.
///
/// Anything absent is KiCad's default (`RoutingSettings::default()`); `mode` and `remove_loops` also come from the request's
/// own top level, where they used to be the only two. Read field by field: serde_json's `arbitrary_precision` (starlark turns
/// it on) breaks a derived reader on numbers.
fn settings_of(req: &Value) -> RoutingSettings {
    settings_over(req, RoutingSettings::default())
}

/// [`settings_of`] over `base`: a switch or limit the request does not carry keeps `base`'s value (`mode` and `optimizer_effort`
/// are always read, defaulting as `settings_of` does). A live session takes the dialog's OK this way, so what the dialog has no row
/// for -- `snap_to_tracks`, the magnetic setting the studio sent at the start -- stays as it was.
fn settings_over(req: &Value, base: RoutingSettings) -> RoutingSettings {
    let mut s = base;
    let obj = req.get("settings").filter(|v| v.is_object()).unwrap_or(&Value::Null);
    let get = |key: &str| obj.get(key).or_else(|| req.get(key));
    let flag = |key: &str, into: &mut bool| {
        if let Some(b) = get(key).and_then(Value::as_bool) {
            *into = b;
        }
    };
    let limit = |key: &str, into: &mut i32| {
        if let Some(n) = get(key).and_then(Value::as_i64) {
            *into = n.clamp(1, 100_000) as i32;
        }
    };
    s.mode = mode_of(if obj.get("mode").is_some() { obj } else { req });
    s.optimizer_effort = match get("optimizer_effort").and_then(Value::as_str) {
        Some("low") => OptEffort::Low,
        Some("full") => OptEffort::Full,
        _ => OptEffort::Medium,
    };
    flag("shove_vias", &mut s.shove_vias);
    flag("jump_over_obstacles", &mut s.jump_over_obstacles);
    flag("remove_loops", &mut s.remove_loops);
    flag("smart_pads", &mut s.smart_pads);
    flag("allow_drc_violations", &mut s.can_violate_drc);
    flag("free_angle_mode", &mut s.free_angle_mode);
    flag("fix_all_segments", &mut s.fix_all_segments);
    flag("smooth_dragged_segments", &mut s.smooth_dragged_segments);
    flag("snap_to_tracks", &mut s.snap_to_tracks);
    flag("optimize_entire_dragged_track", &mut s.optimize_entire_dragged_track);
    flag("auto_posture", &mut s.auto_posture);
    if let Some(m) = get("corner_mode").and_then(Value::as_str).and_then(eda_pns::direction45::CornerMode::from_name) {
        s.corner_mode = m;
    }
    // the board editor's grid, `pickSingleItem`'s `maxSlopRadius` (UI-LEFT R7): what a route starts or ends on may be this far from the cursor
    if let Some(r) = get("grab_radius").and_then(Value::as_i64).filter(|r| *r >= 0) {
        s.grab_radius = Nm::new(r);
    }
    limit("shove_iteration_limit", &mut s.shove_iteration_limit);
    limit("shove_time_limit", &mut s.shove_time_limit_ms);
    limit("walkaround_iteration_limit", &mut s.walkaround_iteration_limit);
    limit("via_force_prop_iteration_limit", &mut s.via_force_prop_iteration_limit);
    if let Some(t) = get("walkaround_hug_length_threshold").and_then(Value::as_f64).filter(|t| t.is_finite()) {
        s.walkaround_hug_length_threshold = t.clamp(0.0, 1000.0);
    }
    s
}

fn preview_json(router: &Router, preview: &Preview) -> Value {
    // `ROUTER::movePlacing`'s `Clearance( item, nullptr )` of the head and of its via, which `DisplayItem` draws their clearance outlines with
    // (Display Options' "Tracks:" clearance mode, UI-LEFT-3 P3-6)
    let (clearance, via_clearance) = router.preview_clearances(preview).map_or((None, None), |(h, v)| (Some(h), v));
    // `ROUTER::updateView`'s for the items the shove moved, in the order of `displaced` and `displaced_vias`
    let (shoved, shoved_vias) = router.shoved_clearances(&preview.displaced_lines, &preview.displaced_vias);
    json!({
        "ok": true,
        "clearance": clearance,
        "via_clearance": via_clearance,
        "displaced_clearances": shoved,
        "displaced_via_clearances": shoved_vias,
        "net": router.current_net(),
        "width": router.current_width(),
        "colliding": preview.colliding,
        "layer": router.layer_name(preview.head.layer),
        "head": pts_json(&preview.head.pts),
        "runs": preview.runs.iter().map(|r| json!({ "layer": router.layer_name(r.layer), "pts": pts_json(&r.pts) })).collect::<Vec<_>>(),
        "via": preview.via.map(|(p, diameter, drill)| json!({ "x": p.x, "y": p.y, "diameter": diameter, "drill": drill })),
        "snapped_end": preview.snapped_end.map(|p| json!([p.x, p.y])),
        "displaced": preview.displaced_lines.iter().map(|d| json!({ "source_track": d.source_track, "layer": router.layer_name(d.line.layer), "width": d.line.width, "pts": pts_json(&d.line.pts) })).collect::<Vec<_>>(),
        // `Preview::displaced_vias` existed on the Rust side since stage 3
        // (shove) but was never actually serialized here -- a shove-mode
        // route preview that would push a via out of the way never showed
        // that via moving until the route was actually finished. The
        // board still carries that via's real diameter/drill (it isn't
        // removed until commit), so the frontend looks those up by id
        // itself rather than this needing to repeat them.
        "displaced_vias": preview.displaced_vias.iter().map(|d| json!({ "source_via": d.source_via, "x": d.pos.x, "y": d.pos.y })).collect::<Vec<_>>(),
    })
}

/// `NETCLASS::GetHumanReadableName` of the net class KiCad gives `net` (`NET_SETTINGS::GetEffectiveNetClass`): one class's name, or its classes'
/// in precedence order -- "%s and %s", "%s, %s and %s", "%s, %s and %d more".
pub(crate) fn human_readable_class(rules: &eda_model::BoardRules, net: &str) -> String {
    let c = rules.effective_class(net).constituents;
    match c.as_slice() {
        [] => "Default".into(),
        [one] => one.clone(),
        [a, b] => format!("{a} and {b}"),
        [a, b, d] => format!("{a}, {b} and {d}"),
        [a, b, rest @ ..] => format!("{a}, {b} and {} more", rest.len()),
    }
}

/// What `ROUTER_TOOL::UpdateMessagePanel` shows of a route that started (r5 R5-8): the sizes it routes at and where each came from
/// (`GetWidthSource`, `GetClearanceSource`), and the net's resolved class. `rule_width` / `rule_width_source` are `ImportSizes` with the
/// connected width overridden (`m_TempOverrideTrackWidth`), what the route takes when the width list goes back to its first entry while
/// routing (`TrackWidthInc`/`Dec`, the width menu).
fn route_sizes_json(router: &Router, rules: &eda_model::BoardRules, at: Point, layer: &str, width_source: String) -> Value {
    let sizes = router.import_sizes(at, layer);
    let rule = router.rule_sizes(at, layer);
    let net = router.current_net();
    json!({
        "width_source": width_source,
        "clearance": sizes.as_ref().map(|s| s.clearance),
        "clearance_source": sizes.as_ref().map(|s| s.clearance_source.clone()),
        "netclass": net.as_deref().map(|n| human_readable_class(rules, n)),
        "rule_width": rule.as_ref().map(|s| s.track_width),
        "rule_width_source": rule.map(|s| s.width_source),
    })
}

/// `auto_track_width` of a start request: `BOARD_DESIGN_SETTINGS::m_UseConnectedTrackWidth` (the studio's "Use Starting Track Width", the
/// project's `board.auto_track_width`), on unless the request says otherwise, as KiCad's project default is (`PROJECT_LOCAL_SETTINGS`:
/// `m_AutoTrackWidth( true )`).
fn auto_track_width(req: &Value) -> bool {
    req.get("auto_track_width").and_then(Value::as_bool).unwrap_or(true)
}

/// `POST /api/route/start`: `{x, y, layer, width?, auto_track_width?, settings?}`. With `auto_track_width` (on unless `false`) a start on a
/// track, or on a pad or via a track is joined to, takes that track's width (`inheritTrackWidth`); else, without `width`, the route starts at
/// the width `ImportSizes` gives the start item's net (`Router::import_sizes`); the reply's `width` is the one it started at. `settings` is the router's
/// `ROUTING_SETTINGS` ([`settings_of`]); `mode` and `remove_loops` at the top level still work, for a client that predates it.
/// Without any, KiCad's defaults: `walkaround`, `remove_loops` on.
pub fn start(dir: &Path, cell: &RouteCell, body: &[u8]) -> Value {
    PENDING_DROPS.lock().unwrap_or_else(|e| e.into_inner()).retain(|(k, _)| *k != cell_key(cell));
    let req = body_json(body);
    let (_, design, model) = match board::load(dir) {
        Ok(v) => v,
        Err(e) => return err(board::reasons(&e)),
    };
    let mut router = Router::new(&design, &model);
    router.settings = settings_of(&req);
    router.entered_group = entered_group(&req);
    router.use_connected_track_width = auto_track_width(&req);
    // `UseNetClassTrack()`: no width chosen; `TrackWidthIsExplicit()`: `!m_UseConnectedTrackWidth` (the override is cleared at the start), UI-LEFT R5
    router.use_net_class_track = req.get("width").and_then(Value::as_i64).is_none();
    router.width_explicit = !router.use_connected_track_width;
    let at = point_of(&req);
    let layer = req.get("layer").and_then(Value::as_str).unwrap_or("F.Cu");
    // `ImportSizes`: the width of the track the start item is (or is joined to) first, whatever width was chosen (`m_UseConnectedTrackWidth &&
    // !m_TempOverrideTrackWidth`, r4 R4-1); no `width`: the width list is on "use net class" (`UseNetClassTrack()`), and `ImportSizes` takes
    // the start net's width through the rules (`CT_WIDTH`: its class, a `.kicad_dru` rule, a pair's class width), r3 R3-3
    // `ImportSizes`' `SetWidthSource`: "existing track", "user choice", or the rule's
    let (width, width_source) = match (router.connected_track_width(at, layer), req.get("width").and_then(Value::as_i64)) {
        (Some(w), _) => (w, "existing track".to_string()),
        // `std::max( bds.m_TrackMinWidth, GetCurrentTrackWidth() )`: a chosen width below the board's minimum routes at the minimum (R6-R2)
        (None, Some(w)) => eda_pns::settings::chosen_track_width(&model.board, Nm::new(w)),
        (None, None) => router.import_sizes(at, layer).map_or((model.board.track_width, "netclass 'Default'".to_string()), |s| (s.track_width, s.width_source)),
    };
    match router.start(at, layer, width) {
        Ok(()) => {
            let mut reply = router.preview(at).map(|p| preview_json(&router, &p)).unwrap_or_else(|| err("internal: started but no preview"));
            reply["sizes"] = route_sizes_json(&router, &model.board, at, layer, width_source);
            // `syncZone`'s `KIDIALOG`: a rule area the router cannot handle, which it left out of the world
            if !router.warnings().is_empty() {
                reply["warnings"] = json!(router.warnings());
            }
            *cell.lock().unwrap_or_else(|e| e.into_inner()) = Some(router);
            reply
        }
        Err(message) => err(message),
    }
}

/// `POST /api/route/move`: `{x, y, flip_posture?, width?}` (with `width`, the reply's `width_source`) -- the `/`
/// posture toggle and `W` width-cycle hotkeys fold in here (see
/// `Router::flip_posture`'s own doc comment on why).
pub fn mv(cell: &RouteCell, body: &[u8]) -> Value {
    let req = body_json(body);
    let mut guard = cell.lock().unwrap_or_else(|e| e.into_inner());
    let Some(router) = guard.as_mut() else { return err("not routing") };
    if req.get("flip_posture").and_then(Value::as_bool).unwrap_or(false) {
        router.flip_posture();
    }
    // a width chosen while routing, raised to the board's minimum (R6-R2): the reply's `width_source` says which. `use_net_class`: the choice is the
    // width list's first entry (`UseNetClassTrack()`, UI-LEFT R5)
    if req.get("width").and_then(Value::as_i64).is_some() {
        router.use_net_class_track = req.get("use_net_class").and_then(Value::as_bool).unwrap_or(false);
    }
    let width_source = req.get("width").and_then(Value::as_i64).and_then(|w| router.set_width(Nm::new(w))).map(|(_, source)| source);
    let at = point_of(&req);
    let mut reply = router.preview(at).map(|p| preview_json(router, &p)).unwrap_or_else(|| err("not routing"));
    if let Some(source) = width_source {
        reply["width_source"] = json!(source);
    }
    reply
}

/// `POST /api/route/fix`: `{x, y}`.
pub fn fix(cell: &RouteCell, body: &[u8]) -> Value {
    let req = body_json(body);
    let mut guard = cell.lock().unwrap_or_else(|e| e.into_inner());
    let Some(router) = guard.as_mut() else { return err("not routing") };
    let at = point_of(&req);
    match router.fix(at) {
        Some(FixOutcome::Fixed { real_end }) => {
            // `performRouting`'s click: `switchLayerOnViaPlacement()` (-> `updateSizesAfterRouterEvent( *newLayer, .. )`) after a via, else
            // `updateSizesAfterRouterEvent( m_router->GetCurrentLayer(), m_endSnapPoint )` (UI-LEFT R5)
            let sizes = router.current_layer().and_then(|l| router.update_sizes_after_router_event(l, at)).map(|s| event_sizes_json(&s));
            let preview = router.preview(at).map(|p| preview_json(router, &p)).unwrap_or_else(|| json!({}));
            json!({ "ok": true, "blocked": false, "real_end": real_end, "preview": preview, "sizes": sizes })
        }
        Some(FixOutcome::Blocked) => json!({ "ok": true, "blocked": true, "message": "still colliding; not fixed" }),
        None => err("not routing"),
    }
}

/// `POST /api/route/undo_segment` (Backspace): no body.
pub fn undo_segment(cell: &RouteCell) -> Value {
    let mut guard = cell.lock().unwrap_or_else(|e| e.into_inner());
    let Some(router) = guard.as_mut() else { return err("not routing") };
    let popped = router.undo_last_segment();
    // `UnfixRoute` puts back a via the undone run ended in (`m_placingVia`): the studio shows it armed again
    let via = router.pending_via_layer().map(|l| router.layer_name(l).to_string());
    json!({ "ok": true, "popped": popped, "placing_via": via.is_some(), "via_to_layer": via })
}

/// `POST /api/route/layer`: `{layer}` -- a layer key while routing (`ROUTER_TOOL::onLayerCommand` -> `handleLayerSwitch( aEvent, false )`, R6-R3):
/// `ROUTER::SwitchLayer` moves the head to `layer` when nothing holds it to its own (`Router::switch_layer`). `{ ok, switched }`: not switched, the
/// studio arms a through via to `layer` instead (`/api/route/via`), as `handleLayerSwitch` goes on to.
pub fn layer(cell: &RouteCell, body: &[u8]) -> Value {
    let req = body_json(body);
    let mut guard = cell.lock().unwrap_or_else(|e| e.into_inner());
    let Some(router) = guard.as_mut() else { return err("not routing") };
    let Some(layer) = req.get("layer").and_then(Value::as_str).and_then(|n| router.layer_index(n)) else { return err("not a copper layer of the board") };
    let switched = router.switch_layer(layer);
    // `if( !aForceVia && m_router->SwitchLayer( .. ) ) { updateEndItem( aEvent ); updateSizesAfterRouterEvent( targetLayer, m_endSnapPoint ); .. }` --
    // the point is the cursor's when the request has one (UI-LEFT R5)
    let sizes = switched.then(|| router.update_sizes_after_router_event(layer, point_of(&req))).flatten().map(|s| event_sizes_json(&s));
    json!({ "ok": true, "switched": switched, "sizes": sizes })
}

/// `POST /api/route/ratsnest_anchor`: `{x, y}` -- `ROUTER::GetNearestRatnestAnchor` for the route or pair in progress with its head at `(x, y)`: `{ ok,
/// found, at, layers }` (the anchor and the names of its first and last layers). Place Through Via's implicit target is the first of them
/// (`handleLayerSwitch`: `otherEndLayers.Start()`), the studio's `planViaCommand` (UI-LEFT R5).
pub fn ratsnest_anchor(cell: &RouteCell, body: &[u8]) -> Value {
    let req = body_json(body);
    let mut guard = cell.lock().unwrap_or_else(|e| e.into_inner());
    let Some(router) = guard.as_mut() else { return err("not routing") };
    match router.ratsnest_anchor(point_of(&req)) {
        Some((at, layers)) => json!({ "ok": true, "found": true, "at": [at.x, at.y], "layers": [router.layer_name(layers.start()), router.layer_name(layers.end())] }),
        None => json!({ "ok": true, "found": false }),
    }
}

/// [`eda_pns::router::EventSizes`] as the studio's message panel reads it (`kicad-port/routerSizes.ts` `RouteSizesInfo`): the clearance and its
/// source, and the width (and a pair's gap) with theirs when they were asked again; `width_applied` when the head took the width.
fn event_sizes_json(s: &eda_pns::router::EventSizes) -> Value {
    json!({
        "clearance": s.clearance,
        "clearance_source": s.clearance_source,
        "width": s.width.as_ref().map(|w| w.0).or(s.diff_pair_width.as_ref().map(|w| w.0)),
        "width_source": s.width.as_ref().map(|w| w.1.clone()).or(s.diff_pair_width.as_ref().map(|w| w.1.clone())),
        "width_applied": s.width_applied,
        "gap": s.diff_pair_gap.as_ref().map(|g| g.0),
        "gap_source": s.diff_pair_gap.as_ref().map(|g| g.1.clone()),
        "max_uncoupled": s.max_uncoupled.as_ref().map(|m| m.0),
        "max_uncoupled_source": s.max_uncoupled.as_ref().map(|m| m.1.clone()),
    })
}

/// `POST /api/route/via`: `{enabled, diameter?, drill?, to_layer?, via_type?, span?}` -- without a size, the net class's (`handleLayerSwitch`) --
/// arms (or disarms) "drop a via at the next fix and continue on
/// `to_layer`", the live via-placement-with-layer-switch gesture.
/// `via_type` (`through`, `blind`, `buried`, `micro`; through when absent) and `span` (`[top, bottom]`, the layer names the via spans:
/// `LINE_PLACER::makeVia`'s `F_Cu` .. `B_Cu` or the sizes' layer pair) are what `ROUTER_TOOL::handleLayerSwitch` arms a via of a given type
/// with (the studio works them out, `kicad-port/routerVia.ts`); without `span` the via goes from the layer being routed to `to_layer`.
pub fn via(cell: &RouteCell, body: &[u8]) -> Value {
    let req = body_json(body);
    // Place Microvia Stack at Track End with a stacked preset (`ROUTER_TOOL::onViaStackCommand`): `stack` is `{start, end, preset}`, the drop the route's end expands
    // into a stack (`m_pendingStackedExpansions`; `commit_route`), UI-LEFT-3 X3-1
    if req.get("enabled").and_then(Value::as_bool).unwrap_or(true) {
        if let Some(drop) = req.get("stack").and_then(|v| serde_json::from_value::<PendingDrop>(v.clone()).ok()) {
            PENDING_DROPS.lock().unwrap_or_else(|e| e.into_inner()).push((cell_key(cell), drop));
        }
    }
    let mut guard = cell.lock().unwrap_or_else(|e| e.into_inner());
    let Some(router) = guard.as_mut() else { return err("not routing") };
    let enabled = req.get("enabled").and_then(Value::as_bool).unwrap_or(true);
    let to_layer = req.get("to_layer").and_then(Value::as_str).and_then(|n| router.layer_index(n));
    let kind = match req.get("via_type").and_then(Value::as_str) {
        None | Some("through") => ViaKind::Through,
        Some(word) => match ViaKind::from_file_word(word) {
            Some(kind) => kind,
            None => return err(format!("unknown via type {word:?}")),
        },
    };
    let span = match req.get("span").and_then(Value::as_array).map(|a| a.iter().map(|n| n.as_str().and_then(|n| router.layer_index(n))).collect::<Vec<_>>()) {
        None => None,
        Some(ends) => match ends.as_slice() {
            [Some(a), Some(b)] => Some((*a, *b)),
            _ => return err("a via span is two copper layers of the board"),
        },
    };
    // no size: the net class's via sizes in use (`bds.UseNetClassVia() || viaType == VIATYPE::MICROVIA`), the rules' for a dummy via of the
    // route's net, type and span (`Router::net_class_via_size`)
    let class_size = router.net_class_via_size(kind, span, to_layer).unwrap_or((mm(0.6), mm(0.3)));
    let diameter = num(&req, "diameter", class_size.0);
    let drill = num(&req, "drill", class_size.1);
    router.toggle_via_typed(enabled, diameter, drill, to_layer, span, kind);
    json!({ "ok": true })
}

/// `Cmd::CommitRoute` of a router's commit: with each new track's source (its mask and group go to it) and the entered group `group` (the
/// new items join it), r5 R5-2. A component drag's commit moves its footprints, and the tracks it moved whole, in the same step
/// (`PNS_KICAD_IFACE::Commit`: `m_commit->Modify( footprint ); footprint->SetPosition( p_new )` in the one `BOARD_COMMIT`): `Cmd::Batch` of
/// `Cmd::MoveItems` (a footprint and a track keep their ids, the routing stays) and the `Cmd::CommitRoute`.
pub(crate) fn commit_cmd(commit: eda_pns::router::RouteCommit, group: Option<String>) -> eda_ops::Cmd {
    let moved: Vec<String> = commit.moved_footprints.iter().chain(&commit.moved_tracks).cloned().collect();
    let (dx, dy) = commit.move_by;
    let route = eda_ops::Cmd::CommitRoute { remove_track_ids: commit.remove_track_ids, remove_via_ids: commit.remove_via_ids, tracks: commit.tracks, vias: commit.vias, lock_tracks: commit.lock_tracks, via_kinds: commit.via_kinds, track_sources: commit.track_sources, group, keep_track_ids: vec![] };
    if moved.is_empty() {
        return route;
    }
    eda_ops::Cmd::Batch { cmds: vec![eda_ops::Cmd::MoveItems { ids: moved, dx, dy }, route] }
}

/// `group` of a request that starts a session: the group the board editor has entered (`PCB_SELECTION_TOOL::GetEnteredGroup()`), if any.
fn entered_group(req: &Value) -> Option<String> {
    req.get("group").and_then(Value::as_str).filter(|g| !g.is_empty()).map(str::to_string)
}

/// The commit of a route (or of what it had fixed) as the one undoable step `Cmd::CommitRoute`; with `append_undo`, joined to the step
/// before it (a route restarted from the other end is one undo with the part committed when it restarted).
/// The Strict switch the studio sends with a request that commits (`"strict"`, the status bar's: `state.strict`, as `/api/cmd` takes it); absent,
/// strict, as before. A commit of the router follows the person's choice as every other edit does: with it off the gates judge nothing.
fn strict_of(req: &Value) -> bool {
    req.get("strict").and_then(Value::as_bool).unwrap_or(true)
}

fn commit_route(dir: &Path, cell: &RouteCell, commit: eda_pns::router::RouteCommit, append_undo: bool, group: Option<String>, strict: bool) -> Result<String, String> {
    // the drops of the session: the micro vias the route placed that span a drop's layers, at their places (`recordPendingStackViaPos`)
    let pending: Vec<PendingDrop> = {
        let mut all = PENDING_DROPS.lock().unwrap_or_else(|e| e.into_inner());
        let (mine, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut *all).into_iter().partition(|(k, _)| *k == cell_key(cell));
        *all = rest;
        mine.into_iter().map(|(_, d)| d).collect()
    };
    let drops: Vec<eda_ops::via_stack::StackDrop> = commit
        .via_kinds
        .iter()
        .filter(|(_, k)| *k == ViaKind::Micro)
        .filter_map(|(i, _)| commit.vias.get(*i))
        .filter_map(|v| {
            let d = pending.iter().find(|d| (d.start == v.from_layer && d.end == v.to_layer) || (d.start == v.to_layer && d.end == v.from_layer))?;
            Some(eda_ops::via_stack::StackDrop { at: v.at, start: d.start.clone(), end: d.end.clone(), preset: d.preset.clone() })
        })
        .collect();
    let cmd = commit_cmd(commit, group);
    let summary = board::step(dir, cmd, strict, "ui").map_err(|e| board::reasons(&e))?;
    if append_undo {
        board::append_to_previous_undo(dir);
    }
    // `finishInteractive`: `ExpandMultiHopMicrovias( board(), &commit, matcher )`, "Expand Microvia Stacks" with APPEND_UNDO
    if !drops.is_empty() {
        let expand = eda_ops::Cmd::PcbItem(eda_ops::pcb_items::PcbItemCmd::ExpandMicroviaStacks { drops, current: Default::default() });
        if board::step(dir, expand, strict, "ui").is_ok() {
            board::append_to_previous_undo(dir);
        }
    }
    Ok(summary)
}

/// A stacked drop armed by `via` (`PENDING_STACK_EXPANSION`): the layers its via spans and the preset its stack takes.
#[derive(Debug, Clone, serde::Deserialize)]
struct PendingDrop {
    start: String,
    end: String,
    preset: eda_model::setup_pages::ViaStackPreset,
}

/// The drops of the routing session (`m_pendingStackedExpansions`), cleared when a route starts and taken by its commit.
static PENDING_DROPS: Mutex<Vec<(usize, PendingDrop)>> = Mutex::new(Vec::new());

/// The project is closed (`studio::Session::close`): the drops of its routing session go with it, and its session ends.
pub(crate) fn forget_session(cell: &RouteCell) {
    let key = cell_key(cell);
    PENDING_DROPS.lock().unwrap_or_else(|e| e.into_inner()).retain(|(k, _)| *k != key);
    *cell.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// The routing session a drop belongs to: its cell's address (one cell per served board).
fn cell_key(cell: &RouteCell) -> usize {
    cell as *const RouteCell as usize
}

/// `POST /api/route/finish`: `{x, y}`. Ends the session either way, as `ROUTER_TOOL::performRouting`'s finish (`FixRoute( .., forceFinish
/// = true, .. ); break;`, then `CommitRouting()`) does: when the last head still collides and the mode refuses it, what the earlier clicks
/// fixed is committed all the same (`committed`), and only the head is lost.
pub fn finish(dir: &Path, cell: &RouteCell, body: &[u8]) -> Value {
    let req = body_json(body);
    let mut router = match cell.lock().unwrap_or_else(|e| e.into_inner()).take() {
        Some(r) => r,
        None => return err("not routing"),
    };
    let at = point_of(&req);
    let Some(commit) = router.finish(at) else {
        let committed = match router.commit_fixed().map(|c| commit_route(dir, cell, c, router.append_undo, router.entered_group.clone(), strict_of(&req))) {
            Some(Err(e)) => return err(e),
            Some(Ok(_)) => true,
            None => false,
        };
        let message = if committed { "final segment still collides; the segments fixed before it are committed" } else { "final segment still collides; route left uncommitted" };
        return json!({ "ok": false, "committed": committed, "message": message });
    };
    // a route restarted from the other end is one undo with the part that was committed when it restarted (`commit_route`'s `append_undo`)
    match commit_route(dir, cell, commit, router.append_undo, router.entered_group.clone(), strict_of(&req)) {
        Ok(summary) => json!({ "ok": true, "message": summary }),
        Err(e) => json!({ "ok": false, "message": e }),
    }
}

/// `POST /api/route/attempt_finish`: `{x, y, append_undo?}` -- `ROUTER_TOOL`'s `routerAttemptFinish` (`F`) -> `ROUTER::Finish`: the route is taken to the
/// nearest unconnected anchor of its net and, when it gets there, committed (`finished`, one undo step, as `finish`'s); otherwise the
/// route goes on and the reply carries where the head got (`warp`, where KiCad warps the cursor) and the preview there.
pub fn attempt_finish(dir: &Path, cell: &RouteCell, body: &[u8]) -> Value {
    let req = body_json(body);
    let at = point_of(&req);
    let mut guard = cell.lock().unwrap_or_else(|e| e.into_inner());
    let Some(router) = guard.as_mut() else { return err("not routing") };
    // `append_undo` (Autoroute, R6-R4): `RouteSelected`'s `m_iface->SetCommitFlags( APPEND_UNDO )` for every connection of a run but the first of a
    // group -- the commit `Finish` makes joins the step before it
    if let Some(append) = req.get("append_undo").and_then(Value::as_bool) {
        router.append_undo = append;
    }
    match router.attempt_finish(at) {
        Ok(commit) => {
            let (append_undo, group) = (router.append_undo, router.entered_group.clone());
            *guard = None;
            drop(guard);
            match commit_route(dir, cell, commit, append_undo, group, strict_of(&req)) {
                Ok(summary) => json!({ "ok": true, "finished": true, "message": summary }),
                Err(e) => err(e),
            }
        }
        Err(end) => {
            // `performRouting`, `routerAttemptFinish` when `Finish` fails: "This acts as check if we were called by the autorouter; we don't want to
            // reset APPEND_UNDO if we're auto finishing after route-other-end" -- `if( autoRouted != nullptr ) { *autoRouted = false;
            // m_iface->SetCommitFlags( 0 ); }`: the connection the user now finishes by hand is an undo step of its own, a checkpoint (R7-R4). A
            // hand F sends no `append_undo` and has none to clear.
            router.append_undo = false;
            let preview = router.preview(end).map(|p| preview_json(router, &p)).unwrap_or_else(|| json!({}));
            json!({ "ok": true, "finished": false, "warp": [end.x, end.y], "preview": preview })
        }
    }
}

/// `POST /api/route/continue_from_end`: `{x, y}` -- `ROUTER_TOOL::routerContinueFromEnd` (Ctrl+E, Route From Other End): what the
/// route has fixed so far is committed (`CommitRouting()`; one `Cmd::CommitRoute`, nothing at all if nothing was fixed), and a new
/// route starts at the far end of the connection and heads for where the old head ended (`ROUTER::ContinueFromEnd`: `StartRouting`,
/// `Move( currentEnd )`). The reply is the new route's preview (as `start`'s), plus `committed` (the board changed) and `from`.
/// A refusal ("nothing is left to connect to") leaves the session as it was.
pub fn continue_from_end(dir: &Path, cell: &RouteCell, body: &[u8]) -> Value {
    let req = body_json(body);
    let at = point_of(&req);
    let (continuation, settings, append_undo, group) = {
        let guard = cell.lock().unwrap_or_else(|e| e.into_inner());
        let Some(router) = guard.as_ref() else { return err("not routing") };
        match router.continue_from_end(at) {
            Ok(c) => (c, router.settings.clone(), router.append_undo, router.entered_group.clone()),
            Err(message) => return err(message),
        }
    };
    let committed = !continuation.commit.tracks.is_empty() || !continuation.commit.vias.is_empty() || !continuation.commit.remove_track_ids.is_empty();
    if committed {
        let cmd = commit_cmd(continuation.commit, group.clone());
        if let Err(e) = board::step(dir, cmd, strict_of(&req), "ui") {
            return err(board::reasons(&e));
        }
        // a chain of restarts is one undo: this commit joins the one before it
        if append_undo {
            board::append_to_previous_undo(dir);
        }
    }
    // the board as it stands now, with what was fixed in it
    let (_, design, model) = match board::load(dir) {
        Ok(v) => v,
        Err(e) => return err(board::reasons(&e)),
    };
    let mut router = Router::new(&design, &model);
    router.settings = settings;
    router.entered_group = group;
    // what the new session commits is one undo step with this commit (`APPEND_UNDO`), and with the ones before it
    router.append_undo = append_undo || committed;
    if let Err(message) = router.start(continuation.from, &continuation.layer, continuation.width) {
        *cell.lock().unwrap_or_else(|e| e.into_inner()) = None;
        return json!({ "ok": false, "committed": committed, "message": message });
    }
    let reply = router.preview(continuation.to).map(|p| preview_json(&router, &p)).unwrap_or_else(|| err("internal: restarted but no preview"));
    *cell.lock().unwrap_or_else(|e| e.into_inner()) = Some(router);
    let mut reply = reply;
    if let Some(obj) = reply.as_object_mut() {
        obj.insert("committed".into(), json!(committed));
        obj.insert("from".into(), json!([continuation.from.x, continuation.from.y]));
    }
    reply
}

/// `POST /api/route/cancel`: no body. Esc: ends whatever session is active. A route or a pair commits what its clicks have fixed
/// (`ROUTER_TOOL::performRouting`: the cancel branch only does `break;`, and after the loop `m_router->CommitRouting()` commits
/// `m_lastNode`, every fixed leg and the shoves the clicks locked), one undo step, and replies `committed`; only the head is dropped.
/// A drag leaves the board as it was (`performDragging`: `if( evt->IsCancelInteractive() ) { .. break; }` then `StopRouting()`).
pub fn cancel(dir: &Path, cell: &RouteCell, body: &[u8]) -> Value {
    let req = body_json(body);
    let Some(mut router) = cell.lock().unwrap_or_else(|e| e.into_inner()).take() else { return json!({ "ok": true, "committed": false }) };
    match router.commit_fixed().map(|c| commit_route(dir, cell, c, router.append_undo, router.entered_group.clone(), strict_of(&req))) {
        Some(Err(e)) => err(e),
        Some(Ok(_)) => json!({ "ok": true, "committed": true }),
        None => json!({ "ok": true, "committed": false }),
    }
}

/// R7-R1: `/api/undo` and `/api/redo` on the board while a route, a pair or a drag session is open. `ROUTER_TOOL::prepareInteractive` (and
/// `performDragging` / `InlineDrag`) set `frame()->UndoRedoBlock( true )` until `finishInteractive`, and `PCB_BASE_EDIT_FRAME::RestoreCopyFromUndoList`
/// / `RestoreCopyFromRedoList` return at once while it is set (`undo_redo.cpp`: `if( UndoRedoBlocked() ) return;`): an undo must not change the board
/// under a session whose world, displaced tracks and commit were computed from it. The studio sends Ctrl+Z while routing to Undo Last Segment and never
/// here; this guards every other client. The footprint and symbol editors keep their own undo (their own domains). The reply carries `route_session`,
/// so a studio that has no route of its own (a session left by a page reload) can end it and ask again.
pub fn undo_redo_blocked(cell: &RouteCell, scope: Option<eda_ops::Domain>) -> Option<Value> {
    if matches!(scope, Some(eda_ops::Domain::FootprintEditor | eda_ops::Domain::SymbolEditor)) {
        return None;
    }
    let live = cell.lock().unwrap_or_else(|e| e.into_inner()).is_some();
    live.then(|| json!({ "ok": false, "route_session": true, "message": "Undo and redo are blocked while a route is in progress (Esc ends it)." }))
}

/// `POST /api/route/mode`: `{mode}` (`"mark_obstacles" | "walkaround" | "shove"`) -- `ROUTER_TOOL::ChangeRouterMode` /
/// `CycleRouterMode` (`settings.SetMode( mode )`) applied to the session that is running right now (a route or a diff pair), so
/// the next `move` already uses it; a drag keeps the mode it started in (`DRAGGER::Start`: `m_currentMode = Settings().Mode()`). With no session there is nothing to change (the studio keeps the mode for the next one).
pub fn set_mode(cell: &RouteCell, body: &[u8]) -> Value {
    let req = body_json(body);
    let mut guard = cell.lock().unwrap_or_else(|e| e.into_inner());
    let Some(router) = guard.as_mut() else { return err("not routing") };
    router.settings.mode = mode_of(&req);
    json!({ "ok": true })
}

/// `POST /api/route/settings`: `{settings}` ([`settings_of`]) -- Interactive Router Settings, OK, applied to the session
/// that is running right now (route, drag or diff pair), so the next `move` already uses them, as upstream's dialog does
/// (`ROUTER_TOOL::...` hands the changed `ROUTING_SETTINGS` to the live router). With no session there is nothing to
/// change (the studio keeps the settings for the next one).
pub fn set_settings(cell: &RouteCell, body: &[u8]) -> Value {
    let req = body_json(body);
    let mut guard = cell.lock().unwrap_or_else(|e| e.into_inner());
    let Some(router) = guard.as_mut() else { return err("not routing") };
    router.settings = settings_over(&req, router.settings.clone());
    json!({ "ok": true })
}

// --------------------------------------------------------------- dragging (stage 5)
//
// D on a track segment/corner or via: keeps its connections while moving
// it, pushing anything in the way aside in `shove` mode (`eda_pns::
// dragger::Dragger`). Shares `RouteCell`/`Router` with the route session
// above -- `Router` itself keeps the two mutually exclusive -- rather than
// a second cell, so there is exactly one "what's this board session doing
// right now" slot to reason about.

fn drag_kind_name(router: &Router) -> &'static str {
    // `DRAG_COMPONENT` (`COMPONENT_DRAGGER`) and `MULTI_DRAGGER`
    if let Some(group) = router.drag_group_kind() {
        return group;
    }
    match router.drag_kind() {
        Some(eda_pns::dragger::DragKind::Segment) => "segment",
        Some(eda_pns::dragger::DragKind::Via) => "via",
        Some(eda_pns::dragger::DragKind::Arc) => "arc",
        _ => "corner",
    }
}

fn drag_preview_json(router: &Router, preview: &eda_pns::dragger::DragPreview) -> Value {
    // `ROUTER::moveDragging` -> `updateView( .., aDragging = true )`'s `Clearance( item, nullptr )` of what the drag shows: the dragged line or via, the
    // fanout lines, the items a shove moved -- their clearance outlines with "Show when routing and editing" and "Show always" (UI-LEFT-3 P3-6)
    let (clearance, via_clearance, fanout_clearances) = router.drag_clearances(preview);
    let (shoved, shoved_vias) = router.shoved_clearances(&preview.displaced_lines, &preview.displaced_vias);
    json!({
        "ok": true,
        "clearance": clearance,
        "via_clearance": via_clearance,
        "fanout_clearances": fanout_clearances,
        "displaced_clearances": shoved,
        "displaced_via_clearances": shoved_vias,
        // `DM_SEGMENT` (the whole segment slides), `DM_CORNER` (a vertex follows the cursor), `DM_VIA` or `DM_ARC` (the arc's curvature follows it)
        "drag": drag_kind_name(router),
        // `DM_VIA` of a virtual via (the joint where tracks meet, `DRAGGER::checkVirtualVia`): no via is drawn (`ROUTER_PREVIEW_ITEM`: "if( v->IsVirtual() ) return") or committed
        "virtual_via": router.drag_virtual_via(),
        "colliding": preview.colliding,
        // the cursor is somewhere the drag cannot be resolved: `pts` is what `DRAGGER::Drag` restores ("Restore last solution", `m_lastDragSolution`):
        // the last shoved line in Shove mode, the line where the drag started in Walk around mode
        "restored": preview.restored,
        // the first position failed, so the drag only marks obstacles; a violation then needs Ctrl+click (`GetForceMarkObstaclesMode`)
        "forced_mark_obstacles": preview.forced_mark_obstacles,
        "pts": pts_json(&preview.pts),
        "displaced": preview.displaced_lines.iter().map(|d| json!({ "source_track": d.source_track, "layer": router.layer_name(d.line.layer), "width": d.line.width, "pts": pts_json(&d.line.pts) })).collect::<Vec<_>>(),
        // See `preview_json`'s matching comment -- same previously-dropped field.
        "displaced_vias": preview.displaced_vias.iter().map(|d| json!({ "source_via": d.source_via, "x": d.pos.x, "y": d.pos.y })).collect::<Vec<_>>(),
        // `DragKind::Via` only: the attached tracks' own live stretched
        // shape, so the frontend can draw them following the via while
        // the drag is still in progress (see `DragPreview::fanout`'s own
        // doc comment) -- empty for a corner drag.
        "fanout": preview.fanout.iter().map(|l| json!({ "layer": router.layer_name(l.layer), "width": l.width, "pts": pts_json(&l.pts) })).collect::<Vec<_>>(),
        // a component drag: how far the footprints and their pads have moved (`aP - m_p0`); `fanout` is the lines that follow the pads
        "offset": preview.offset.map(|(dx, dy)| json!([dx, dy])),
    })
}

/// The tracks or footprints a group drag takes (`drag_start`'s `footprints` or `tracks`): a list of board ids.
fn ids_of(req: &Value, key: &str) -> Vec<String> {
    req.get(key).and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default()
}

/// `POST /api/route/drag_start`: `{x, y, layer, settings?, free_angle?, drag_locked?, item?, footprints?, tracks?, warp?}` (`mode` at the top level still
/// works). A locked item is refused (`{ok: false, locked: true}`) unless `drag_locked`. `item` is the selected track or via (its board id):
/// `ROUTER_TOOL::InlineDrag` (pcbnew/router/router_tool.cpp at 8303b2ad) drags the selection, so that item is dragged, not one found again at the
/// point (a pad or a via the track ends on), and the drag starts at the point snapped onto it (`TOOL_BASE::snapToItem`; `Router::drag_start_item`),
/// which the reply gives as `start: [x, y]`. Without `item` (an older client) the item under the point is taken, as before. Builds a fresh
/// `Router` from the board as it stands right now, same as `start` -- a
/// drag reads the live board just as much as a route does. `settings` are the same
/// `ROUTING_SETTINGS` a route session takes ([`settings_of`]) --
/// `eda_pns::dragger::Dragger` reuses it exactly as upstream's `DRAGGER`
/// reuses `SHOVE`/`WALKAROUND`; no `remove_loops` here, a route-only
/// concept upstream's own `DRAGGER` never touches either. `free_angle`
/// (default false) is `PNS::DM_FREE_ANGLE` -- the `G` hotkey
/// (`pcbnew.InteractiveRouter.DragFreeAngle`): the drag then only marks
/// obstacles, whatever `mode` says (`DRAGGER::Drag`).
pub fn drag_start(dir: &Path, cell: &RouteCell, body: &[u8]) -> Value {
    let req = body_json(body);
    let (_, design, model) = match board::load(dir) {
        Ok(v) => v,
        Err(e) => return err(board::reasons(&e)),
    };
    let mut router = Router::new(&design, &model);
    router.settings = settings_of(&req);
    router.entered_group = entered_group(&req);
    let at = point_of(&req);
    let layer = req.get("layer").and_then(Value::as_str).unwrap_or("F.Cu");
    let free_angle = req.get("free_angle").and_then(Value::as_bool).unwrap_or(false);
    let drag_locked = req.get("drag_locked").and_then(Value::as_bool).unwrap_or(false);
    // `ROUTER::StartDragging( aP, ITEM_SET )`: a selection of footprints (`COMPONENT_DRAGGER`) or of several tracks (`MULTI_DRAGGER`)
    let (footprints, tracks) = (ids_of(&req, "footprints"), ids_of(&req, "tracks"));
    if !footprints.is_empty() || tracks.len() > 1 {
        // "Warp mouse to origin of moved object" (`GetMoveWarpsCursor()`), on unless the request says otherwise
        let warp = req.get("warp").and_then(Value::as_bool).unwrap_or(true);
        let started = if !footprints.is_empty() { router.drag_start_component(at, &footprints, warp) } else { router.drag_start_multi(at, &tracks) };
        return match started {
            Ok(start) => {
                let mut reply = router.drag_preview(start).map(|p| drag_preview_json(&router, &p)).unwrap_or_else(|| err("internal: started but no preview"));
                if let Some(obj) = reply.as_object_mut() {
                    // where the drag starts (`m_p0`): the footprint's anchor, where KiCad warps the cursor, or the dragged item nearest the cursor
                    obj.insert("start".into(), json!([start.x, start.y]));
                    obj.insert("footprints".into(), json!(router.drag_footprints()));
                    obj.insert("line_tracks".into(), json!(router.drag_line_tracks()));
                    // `InlineDrag`: "if( closestItem->Net() ) highlightNets( true, { closestItem->Net() } )"
                    obj.insert("highlight_net".into(), json!(router.drag_highlight_net()));
                }
                *cell.lock().unwrap_or_else(|e| e.into_inner()) = Some(router);
                reply
            }
            Err(message) => err(message),
        };
    }
    // `InlineDrag`: the selected item (`itemsToDrag` from the selection), its start snapped onto it; else the item under the point
    let item = req.get("item").and_then(Value::as_str).filter(|s| !s.is_empty());
    let started = match item {
        Some(id) => router.drag_start_item(at, layer, id, free_angle, drag_locked).map(Some),
        None => router.drag_start_locked(at, layer, free_angle, drag_locked).map(|()| None),
    };
    match started {
        Ok(start) => {
            let p = start.unwrap_or(at);
            let mut reply = router.drag_preview(p).map(|pv| drag_preview_json(&router, &pv)).unwrap_or_else(|| err("internal: started but no preview"));
            // the tracks of the line being dragged: the cursor must not snap onto them (`TOOL_BASE::checkSnap`)
            if let Some(obj) = reply.as_object_mut() {
                obj.insert("line_tracks".into(), json!(router.drag_line_tracks()));
                // where the drag of the selected item starts (`p = snapToItem( closestItem, p0 )`)
                if let Some(start) = start {
                    obj.insert("start".into(), json!([start.x, start.y]));
                }
            }
            *cell.lock().unwrap_or_else(|e| e.into_inner()) = Some(router);
            reply
        }
        // a locked item is refused unless the person has said "Drag Anyway" (`drag_locked`): the studio asks, and asks again with it
        Err(message) if message == eda_pns::dragger::LOCKED_MESSAGE => {
            let mut reply = err(message);
            if let Some(obj) = reply.as_object_mut() {
                obj.insert("locked".into(), json!(true));
            }
            reply
        }
        Err(message) => err(message),
    }
}

/// `POST /api/route/drag_move`: `{x, y}`.
pub fn drag_move(cell: &RouteCell, body: &[u8]) -> Value {
    let req = body_json(body);
    let mut guard = cell.lock().unwrap_or_else(|e| e.into_inner());
    let Some(router) = guard.as_mut() else { return err("not dragging") };
    let at = point_of(&req);
    router.drag_preview(at).map(|p| drag_preview_json(router, &p)).unwrap_or_else(|| err("not dragging"))
}

/// The board tracks that hold the segments `leaders` (each its layer's name and ends; `Router::drag_leaders`): `lseg->Parent()` of each
/// leader segment of a multi-track drag (`InlineDrag`'s `selectItems`), a studio track being a run of KiCad's `PCB_TRACK`s -- the track of
/// that layer with a segment along the leader through its middle (within 1 um, parallel). In the order of `leaders`, each once.
fn tracks_holding(dir: &Path, leaders: &[(String, eda_model::ir::Point, eda_model::ir::Point)]) -> Vec<String> {
    let Ok((_, design, _)) = board::load(dir) else { return Vec::new() };
    let Some(rt) = design.routing.as_ref() else { return Vec::new() };
    let mut out: Vec<String> = Vec::new();
    for (layer, a, b) in leaders {
        let (mx, my) = ((a.x.get() + b.x.get()) as f64 / 2.0, (a.y.get() + b.y.get()) as f64 / 2.0);
        let (lx, ly) = ((b.x - a.x).get() as f64, (b.y - a.y).get() as f64);
        let holds = |t: &eda_model::ir::Track| {
            t.layer == *layer
                && t.arc().is_none()
                && t.pts.windows(2).any(|w| {
                    let (px, py, qx, qy) = (w[0].x.get() as f64, w[0].y.get() as f64, w[1].x.get() as f64, w[1].y.get() as f64);
                    let (dx, dy) = (qx - px, qy - py);
                    let len2 = dx * dx + dy * dy;
                    if len2 == 0.0 || (dx * ly - dy * lx).abs() > 1e-9 * len2.sqrt() * lx.hypot(ly).max(1.0) {
                        return false;
                    }
                    let t = (((mx - px) * dx + (my - py) * dy) / len2).clamp(0.0, 1.0);
                    (px + t * dx - mx).hypot(py + t * dy - my) <= 1_000.0
                })
        };
        for t in rt.tracks.iter().filter(|t| holds(t)) {
            if !out.contains(&t.id) {
                out.push(t.id.clone());
            }
        }
    }
    out
}

/// `POST /api/route/drag_finish`: `{x, y, force_commit?}`. `DRAGGER::FixRoute( aForceCommit )`: a position the drag cannot resolve
/// commits the last one it could; a drag that is only marking obstacles (its first position failed) commits a violation with
/// `force_commit` (Ctrl+click) and not otherwise.
pub fn drag_finish(dir: &Path, cell: &RouteCell, body: &[u8]) -> Value {
    let req = body_json(body);
    let mut guard = cell.lock().unwrap_or_else(|e| e.into_inner());
    let Some(router) = guard.as_mut().filter(|r| r.is_dragging()) else { return err("not dragging") };
    let at = point_of(&req);
    let force_commit = req.get("force_commit").and_then(Value::as_bool).unwrap_or(false);
    let marking = router.drag_forces_mark_obstacles();
    // `InlineDrag`: a component or multi-track drag leaves its loop at the click whatever `FixRoute` says -- a refused one commits nothing and
    // the drag is over (no message: KiCad shows none)
    if router.drag_group_kind().is_some() {
        let commit = router.drag_finish_with(at, force_commit);
        let group = router.entered_group.clone();
        let leaders = router.drag_leaders().to_vec();
        *guard = None;
        drop(guard);
        // `InlineDrag`: "leaderSegments = m_router->GetLastCommittedLeaderSegments()", then `selectItems` of their parents -- the tracks the
        // commit made of them, or (a refused drag) the selected ones as they are
        let Some(commit) = commit else { return json!({ "ok": false, "dragging": false, "refused": true, "message": "", "select": tracks_holding(dir, &leaders) }) };
        return match board::step(dir, commit_cmd(commit, group), strict_of(&req), "ui") {
            Ok(summary) => json!({ "ok": true, "message": summary, "select": tracks_holding(dir, &leaders) }),
            Err(e) => json!({ "ok": false, "message": board::reasons(&e) }),
        };
    }
    // `performDragging`: "if( m_router->FixRoute( m_endSnapPoint, m_endItem, false, forceCommit ) ) break;" -- a click the drag refuses
    // leaves it going (`dragging`), the hint up (findings p5 F3-2)
    let Some(commit) = router.drag_finish_with(at, force_commit) else {
        // `_( "Track violates DRC." )` and `wxString::Format( _( "(%s to commit anyway.)" ), KeyNameFromKeyCode( MD_CTRL + PSEUDO_WXK_CLICK ) )`
        let message = if marking { "Track violates DRC. (Ctrl+Click to commit anyway.)" } else { "drag target still collides; left uncommitted" };
        return json!({ "ok": false, "dragging": true, "message": message });
    };
    let group = router.entered_group.clone();
    *guard = None;
    drop(guard);
    let cmd = commit_cmd(commit, group);
    match board::step(dir, cmd, strict_of(&req), "ui") {
        Ok(summary) => json!({ "ok": true, "message": summary }),
        Err(e) => json!({ "ok": false, "message": board::reasons(&e) }),
    }
}

// --------------------------------------------------------------- differential pairs (stage 6)
//
// `6` on a recognized diff-pair net: route two parallel, gap-matched lines
// at once (`eda_pns::diff_pair::DiffPairPlacer`, driven through
// `eda_pns::router::Router`'s `*_diff_pair` methods). Shares `RouteCell`/
// `Router` with the route/drag sessions above -- `Router` itself keeps all
// three mutually exclusive -- and the existing `cancel` above already ends
// a diff-pair session too (it just drops the whole cell, session kind
// notwithstanding).

fn dp_via_json(router: &Router, v: &eda_pns::dp_placer::PreviewVia) -> Value {
    json!({ "net": v.net.as_deref(), "x": v.pos.x, "y": v.pos.y, "diameter": v.diameter, "drill": v.drill, "from_layer": router.layer_name(v.layers.start()), "to_layer": router.layer_name(v.layers.end()) })
}

/// A pair's preview as the studio draws it: `net_a`/`net_b` are the P and N nets (`DpNetPair`: the one named `+` or `P` first);
/// `head_*` the two lines of the head, `runs_*` the legs fixed so far (each with its layer); `vias` the pair of vias the head ends in
/// while `V` is on, `fixed_vias` those of earlier legs; `displaced*` what `Shove` mode would push aside; `colliding` that the pair does
/// not fit as drawn.
fn dp_preview_json(router: &Router, preview: &eda_pns::dp_placer::DiffPairPreview) -> Value {
    let (net_a, net_b) = router.diff_pair_nets().unwrap_or((None, None));
    let c = router.diff_pair_clearances(preview);
    let layer_name = router.layer_name(preview.layer);
    json!({
        "ok": true,
        "net_a": net_a,
        "net_b": net_b,
        "layer": layer_name,
        "width": preview.width,
        "gap": preview.gap,
        "colliding": preview.colliding,
        "head_a": pts_json(&preview.head_a.pts),
        "head_b": pts_json(&preview.head_b.pts),
        "runs_a": preview.runs_a.iter().map(|r| json!({ "layer": router.layer_name(r.layer), "pts": pts_json(&r.pts) })).collect::<Vec<_>>(),
        "runs_b": preview.runs_b.iter().map(|r| json!({ "layer": router.layer_name(r.layer), "pts": pts_json(&r.pts) })).collect::<Vec<_>>(),
        "snapped_end": preview.snapped_end,
        "placing_via": preview.placing_via,
        "vias": preview.vias.iter().map(|v| dp_via_json(router, v)).collect::<Vec<_>>(),
        "fixed_vias": preview.fixed_vias.iter().map(|v| dp_via_json(router, v)).collect::<Vec<_>>(),
        "displaced": preview.displaced_lines.iter().map(|d| json!({ "source_track": d.source_track, "layer": router.layer_name(d.line.layer), "width": d.line.width, "pts": pts_json(&d.line.pts) })).collect::<Vec<_>>(),
        "displaced_vias": preview.displaced_vias.iter().map(|d| json!({ "source_via": d.source_via, "x": d.pos.x, "y": d.pos.y })).collect::<Vec<_>>(),
        // `ROUTER::movePlacing`'s `Clearance( item, nullptr )` of each line and via of the pair, and `updateView`'s of what the shove moved: their clearance
        // outlines (Display Options' "Tracks:" mode, UI-LEFT-3 P3-6 for a pair)
        "clearance_a": c.as_ref().map(|c| c.line_a),
        "clearance_b": c.as_ref().map(|c| c.line_b),
        "via_clearances": c.as_ref().map(|c| c.vias.clone()),
        "fixed_via_clearances": c.as_ref().map(|c| c.fixed_vias.clone()),
        "displaced_clearances": c.as_ref().map(|c| c.displaced.clone()),
        "displaced_via_clearances": c.as_ref().map(|c| c.displaced_vias.clone()),
    })
}

/// `POST /api/route/dp_start`: `{x, y, layer, width?, gap?, via_gap?, auto_track_width?, settings?}` -- `width`/`gap`/`via_gap` are the "Differential Pair
/// Dimensions..." dialog's custom values (`BOARD_DESIGN_SETTINGS::UseCustomDiffPairDimensions`); without them the pair takes the net
/// class's. `settings` is the router's ([`settings_of`]): the pair is walked, shoved or only marked per its `mode`. A refusal carries
/// KiCad's own message (`ROUTER::SetFailureReason`).
pub fn dp_start(dir: &Path, cell: &RouteCell, body: &[u8]) -> Value {
    let req = body_json(body);
    let (_, design, model) = match board::load(dir) {
        Ok(v) => v,
        Err(e) => return err(board::reasons(&e)),
    };
    let mut router = Router::new(&design, &model);
    router.settings = settings_of(&req);
    router.entered_group = entered_group(&req);
    router.use_connected_track_width = auto_track_width(&req);
    router.width_explicit = !router.use_connected_track_width;
    let at = point_of(&req);
    let layer = req.get("layer").and_then(Value::as_str).unwrap_or("F.Cu");
    // `prepareInteractive`: `ImportSizes` (the user's dimensions, when sent) and `UpdateSizes` before `StartRouting`, whose checks judge them (r5 R5-4)
    router.user_diff_pair = eda_pns::dp_placer::UserDpSizes::of(req.get("width").and_then(Value::as_i64).map(Nm::new), req.get("gap").and_then(Value::as_i64).map(Nm::new), req.get("via_gap").and_then(Value::as_i64).map(Nm::new));
    match router.start_diff_pair(at, layer) {
        Ok(()) => {
            let mut reply = router.diff_pair_preview(at).map(|p| dp_preview_json(&router, &p)).unwrap_or_else(|| err("internal: started but no preview"));
            // `UpdateMessagePanel` for a pair (r5 R5-8): "Track Width" / "Diff Pair Gap" with `GetDiffPairWidthSource` / `GetDiffPairGapSource`
            // ("user choice" with the user's dimensions), "Min Clearance", and "Resolved Netclass" of the two nets
            if let Some(s) = router.import_sizes(at, layer) {
                let user = router.user_diff_pair;
                let (a, b) = router.diff_pair_nets().unwrap_or((None, None));
                let class = |n: &Option<String>| n.as_deref().map(|n| human_readable_class(&model.board, n)).unwrap_or_default();
                let (ca, cb) = (class(&a), class(&b));
                reply["sizes"] = json!({
                    "width_source": if user.is_some() { "user choice".to_string() } else { s.diff_pair_width_source.clone() },
                    "gap_source": if user.is_some() { "user choice".to_string() } else { s.diff_pair_gap_source.clone() },
                    "clearance": s.clearance,
                    "clearance_source": s.clearance_source,
                    "netclass": if ca == cb { ca } else { format!("{ca}, {cb}") },
                    "rule_width": s.diff_pair_width,
                    "rule_gap": s.diff_pair_gap,
                    "rule_via_gap": s.diff_pair_via_gap,
                    "rule_width_source": s.diff_pair_width_source,
                    "rule_gap_source": s.diff_pair_gap_source,
                });
                // "DP Max Uncoupled-length: %s" (`CT_MAX_UNCOUPLED` of the two traces on the current layer), UI-LEFT-2 RR6
                if let Some((max, rule)) = router.diff_pair_max_uncoupled() {
                    reply["sizes"]["max_uncoupled"] = json!(max);
                    reply["sizes"]["max_uncoupled_source"] = json!(rule);
                }
            }
            *cell.lock().unwrap_or_else(|e| e.into_inner()) = Some(router);
            reply
        }
        Err(message) => err(message),
    }
}

/// `POST /api/route/dp_dims`: `{width?, gap?, via_gap?}` -- `ROUTER_TOOL::DpDimensionsDialog` (`m_router->UpdateSizes`) for the pair being routed now.
pub fn dp_dims(cell: &RouteCell, body: &[u8]) -> Value {
    let req = body_json(body);
    let mut guard = cell.lock().unwrap_or_else(|e| e.into_inner());
    let Some(router) = guard.as_mut() else { return err("not routing a diff pair") };
    let (width, gap, via_gap) = (req.get("width").and_then(Value::as_i64).map(Nm::new), req.get("gap").and_then(Value::as_i64).map(Nm::new), req.get("via_gap").and_then(Value::as_i64).map(Nm::new));
    if router.set_diff_pair_sizes(width, gap, via_gap) {
        // `UseNetClassDiffPair()` from now on: false for a pre-defined pair or custom dimensions, true for the list's first entry (`use_net_class`), which
        // `updateSizesAfterRouterEvent` reads (UI-LEFT R5)
        router.user_diff_pair = if req.get("use_net_class").and_then(Value::as_bool).unwrap_or(false) { None } else { eda_pns::dp_placer::UserDpSizes::of(width, gap, via_gap) };
        json!({ "ok": true })
    } else {
        err("not routing a diff pair")
    }
}

/// `POST /api/route/dp_move`: `{x, y, flip_posture?}`.
pub fn dp_move(cell: &RouteCell, body: &[u8]) -> Value {
    let req = body_json(body);
    let mut guard = cell.lock().unwrap_or_else(|e| e.into_inner());
    let Some(router) = guard.as_mut() else { return err("not routing a diff pair") };
    if req.get("flip_posture").and_then(Value::as_bool).unwrap_or(false) {
        router.flip_diff_pair_posture();
    }
    let at = point_of(&req);
    router.diff_pair_preview(at).map(|p| dp_preview_json(router, &p)).unwrap_or_else(|| err("not routing a diff pair"))
}

/// `POST /api/route/dp_via`: `{enabled, diameter?, drill?, to_layer?, via_type?}` -- `V` for a pair (`ROUTER::ToggleViaPlacement`): the head ends in a
/// pair of vias a `viaGap()` apart, and a fix places them and goes on from them on `to_layer`. No preview here; the next `dp_move` has it.
/// `via_type` (`through`, `blind`, `buried`, `micro`) is the router tool's via commands in the pair tool (`handleLayerSwitch`, the same in both modes:
/// `sizes.SetViaType( viaType )`, UI-LEFT R2); a blind, buried or micro pair sent no size takes the rules' for a dummy via of that type and layers
/// (`bds.UseNetClassVia() || viaType == VIATYPE::MICROVIA`), as `via`'s; a through pair sent none keeps the size the pair started with.
pub fn dp_via(cell: &RouteCell, body: &[u8]) -> Value {
    let req = body_json(body);
    let mut guard = cell.lock().unwrap_or_else(|e| e.into_inner());
    let Some(router) = guard.as_mut() else { return err("not routing a diff pair") };
    if !router.is_routing_diff_pair() {
        return err("not routing a diff pair");
    }
    let enabled = req.get("enabled").and_then(Value::as_bool).unwrap_or(true);
    let to_layer = req.get("to_layer").and_then(Value::as_str).and_then(|n| router.layer_index(n));
    let kind = match req.get("via_type").and_then(Value::as_str) {
        None | Some("through") => ViaKind::Through,
        Some(word) => match ViaKind::from_file_word(word) {
            Some(kind) => kind,
            None => return err(format!("unknown via type {word:?}")),
        },
    };
    let (mut diameter, mut drill) = (req.get("diameter").and_then(Value::as_i64).map(Nm::new), req.get("drill").and_then(Value::as_i64).map(Nm::new));
    if kind != ViaKind::Through && enabled && (diameter.is_none() || drill.is_none()) {
        // `DIFF_PAIR_PLACER::makeVia`: the vias span the sizes' layer pair, `( currentLayer, targetLayer )`
        let span = router.diff_pair_current_layer().map(|l| (l, to_layer.unwrap_or(l)));
        if let Some((d, h)) = router.net_class_via_size(kind, span, to_layer) {
            diameter = diameter.or(Some(d));
            drill = drill.or(Some(h));
        }
    }
    router.toggle_diff_pair_via_typed(enabled, diameter, drill, to_layer, kind);
    json!({ "ok": true })
}

/// `POST /api/route/dp_fix`: `{x, y}`.
pub fn dp_fix(cell: &RouteCell, body: &[u8]) -> Value {
    let req = body_json(body);
    let mut guard = cell.lock().unwrap_or_else(|e| e.into_inner());
    let Some(router) = guard.as_mut() else { return err("not routing a diff pair") };
    let at = point_of(&req);
    match router.fix_diff_pair(at) {
        Some(FixOutcome::Fixed { real_end }) => {
            // as a track's fix: `updateSizesAfterRouterEvent` on the layer the pair goes on on (UI-LEFT R5)
            let sizes = (!real_end).then(|| router.current_layer().and_then(|l| router.update_sizes_after_router_event(l, at))).flatten().map(|s| event_sizes_json(&s));
            let preview = router.diff_pair_preview(at).map(|p| dp_preview_json(router, &p)).unwrap_or_else(|| json!({}));
            json!({ "ok": true, "blocked": false, "real_end": real_end, "preview": preview, "sizes": sizes })
        }
        Some(FixOutcome::Blocked) => json!({ "ok": true, "blocked": true, "message": "still colliding; not fixed" }),
        None => err("not routing a diff pair"),
    }
}

/// `POST /api/route/dp_undo_segment` (Backspace): no body.
pub fn dp_undo_segment(cell: &RouteCell) -> Value {
    let mut guard = cell.lock().unwrap_or_else(|e| e.into_inner());
    let Some(router) = guard.as_mut() else { return err("not routing a diff pair") };
    let popped = router.undo_diff_pair_segment();
    json!({ "ok": true, "popped": popped })
}

/// `POST /api/route/dp_attempt_finish`: `{x, y}` -- AttemptFinish (`F`) while a pair is routed: `routerAttemptFinish` -> `ROUTER::Finish`, which takes the
/// placer's first trace, the pair's P line (`Router::attempt_finish_diff_pair`). The pair is moved to the nearest unconnected anchor of the P net and, when
/// it reaches the coupled pair there, finished and committed (`finished`, one undo step); otherwise the pair goes on, with what the fix at the anchor placed
/// kept, and the reply carries where its end is (`warp`, where KiCad warps the cursor: `WarpMouseCursor( m_router->Placer()->CurrentEnd() )`) and the
/// preview there. Nothing is ever finished at the cursor (UI-LEFT R2).
pub fn dp_attempt_finish(dir: &Path, cell: &RouteCell, body: &[u8]) -> Value {
    let req = body_json(body);
    let at = point_of(&req);
    let mut guard = cell.lock().unwrap_or_else(|e| e.into_inner());
    let Some(router) = guard.as_mut() else { return err("not routing a diff pair") };
    if !router.is_routing_diff_pair() {
        return err("not routing a diff pair");
    }
    match router.attempt_finish_diff_pair(at) {
        Ok(commit) => {
            let (append_undo, group) = (router.append_undo, router.entered_group.clone());
            *guard = None;
            drop(guard);
            match commit_route(dir, cell, commit, append_undo, group, strict_of(&req)) {
                Ok(summary) => json!({ "ok": true, "finished": true, "message": summary }),
                Err(e) => err(e),
            }
        }
        Err(end) => {
            let preview = router.diff_pair_preview(end).map(|p| dp_preview_json(router, &p)).unwrap_or_else(|| json!({}));
            json!({ "ok": true, "finished": false, "warp": [end.x, end.y], "preview": preview })
        }
    }
}

/// `POST /api/route/dp_finish`: `{x, y}`.
pub fn dp_finish(dir: &Path, cell: &RouteCell, body: &[u8]) -> Value {
    let req = body_json(body);
    let mut router = match cell.lock().unwrap_or_else(|e| e.into_inner()).take() {
        Some(r) => r,
        None => return err("not routing a diff pair"),
    };
    let at = point_of(&req);
    let Some(commit) = router.finish_diff_pair(at) else {
        // as a single track's finish: the legs fixed before are committed (`CommitRouting()` after the loop)
        let committed = match router.commit_fixed().map(|c| commit_route(dir, cell, c, router.append_undo, router.entered_group.clone(), strict_of(&req))) {
            Some(Err(e)) => return err(e),
            Some(Ok(_)) => true,
            None => false,
        };
        let message = if committed { "the pair still collides; the legs fixed before it are committed" } else { "the pair still collides; left uncommitted" };
        return json!({ "ok": false, "committed": committed, "message": message });
    };
    let cmd = commit_cmd(commit, router.entered_group.clone());
    match board::step(dir, cmd, strict_of(&req), "ui") {
        Ok(summary) => {
            // a pair restarted from the other end is one undo with the part that was committed when it restarted
            if router.append_undo {
                board::append_to_previous_undo(dir);
            }
            json!({ "ok": true, "message": summary })
        }
        Err(e) => json!({ "ok": false, "message": board::reasons(&e) }),
    }
}

/// `POST /api/route/dp_continue_from_end`: `{x, y}` -- Route From Other End (Ctrl+E) for a pair. `ROUTER::ContinueFromEnd` restarts the placer of the same
/// mode, so the pair continues as a pair: what it has fixed is committed (`CommitRouting()`; one `Cmd::CommitRoute`, nothing at all if nothing was fixed),
/// and a new pair starts at the far end of the P net's connection and heads for where the old head ended. The reply is the new pair's preview (as
/// `dp_start`'s), plus `committed` and `from`. A far end the pair cannot start on (no coupled partner, a neck-down) ends the routing, after the commit, with
/// KiCad's own message; "nothing is left to connect to" leaves the session as it was.
pub fn dp_continue_from_end(dir: &Path, cell: &RouteCell, body: &[u8]) -> Value {
    let req = body_json(body);
    let at = point_of(&req);
    let (continuation, settings, append_undo, group) = {
        let mut guard = cell.lock().unwrap_or_else(|e| e.into_inner());
        let Some(router) = guard.as_mut() else { return err("not routing a diff pair") };
        match router.continue_diff_pair_from_end(at) {
            Ok(c) => (c, router.settings.clone(), router.append_undo, router.entered_group.clone()),
            Err(message) => return err(message),
        }
    };
    let committed = !continuation.commit.tracks.is_empty() || !continuation.commit.vias.is_empty() || !continuation.commit.remove_track_ids.is_empty();
    if committed {
        let cmd = commit_cmd(continuation.commit, group.clone());
        if let Err(e) = board::step(dir, cmd, strict_of(&req), "ui") {
            return err(board::reasons(&e));
        }
        if append_undo {
            board::append_to_previous_undo(dir);
        }
    }
    let (_, design, model) = match board::load(dir) {
        Ok(v) => v,
        Err(e) => return err(board::reasons(&e)),
    };
    let mut router = Router::new(&design, &model);
    router.settings = settings;
    router.entered_group = group;
    router.append_undo = append_undo || committed;
    // the sizes the pair was routed at go on (`UpdateSizes`), and the restart's checks judge them
    router.user_diff_pair = Some(eda_pns::dp_placer::UserDpSizes { width: Some(continuation.width), gap: Some(continuation.gap), via_gap: Some(continuation.via_gap) });
    if let Err(message) = router.start_diff_pair(continuation.from, &continuation.layer) {
        *cell.lock().unwrap_or_else(|e| e.into_inner()) = None;
        return json!({ "ok": false, "committed": committed, "message": message });
    }
    let mut reply = router.diff_pair_preview(continuation.to).map(|p| dp_preview_json(&router, &p)).unwrap_or_else(|| err("internal: restarted but no preview"));
    *cell.lock().unwrap_or_else(|e| e.into_inner()) = Some(router);
    if let Some(obj) = reply.as_object_mut() {
        obj.insert("committed".into(), json!(committed));
        obj.insert("from".into(), json!([continuation.from.x, continuation.from.y]));
    }
    reply
}

#[cfg(test)]
mod tests {
    use eda_model::units::{mm, Nm};
    use super::*;
    use eda_model::ir::{Design, PlacementSection, Provenance, RoutingSection, Track, Via};
    use eda_model::ConstraintModel;

    /// A scratch project directory, removed again when the test ends.
    struct Scratch(std::path::PathBuf);
    impl std::ops::Deref for Scratch {
        type Target = std::path::PathBuf;
        fn deref(&self) -> &Self::Target {
            &self.0
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn scratch(name: &str) -> Scratch {
        let d = std::env::temp_dir().join(format!("eda_cli_route_test_{}_{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Scratch(d)
    }

    fn p(x: Nm, y: Nm) -> Point {
        Point { x, y }
    }

    /// A point the API sent back: its x and y, nanometres.
    fn p_json(x: &Value, y: &Value) -> Point {
        p(Nm::new(x.as_i64().unwrap()), Nm::new(y.as_i64().unwrap()))
    }

    /// `corner_mode`: the Track Corner Mode the studio sends with a route's settings; an unknown name keeps the default.
    #[test]
    fn the_corner_mode_is_read_from_the_settings() {
        use eda_pns::direction45::CornerMode;
        for (name, mode) in [("mitered_45", CornerMode::Mitered45), ("rounded_45", CornerMode::Rounded45), ("mitered_90", CornerMode::Mitered90), ("rounded_90", CornerMode::Rounded90)] {
            assert_eq!(settings_of(&json!({ "settings": { "corner_mode": name } })).corner_mode, mode);
        }
        assert_eq!(settings_of(&json!({ "settings": { "corner_mode": "fillet" } })).corner_mode, CornerMode::Mitered45);
        assert_eq!(settings_over(&json!({ "settings": { "mode": "shove" } }), RoutingSettings { corner_mode: CornerMode::Rounded90, ..RoutingSettings::default() }).corner_mode, CornerMode::Rounded90, "a live session keeps it");
    }

    /// The cursor as the studio sends it after Backspace (`32000000.000000004`) is the point it is, rounded -- it used to be read as missing,
    /// and the head went to y = 0.
    #[test]
    fn a_cursor_that_is_not_a_whole_nanometre_is_rounded() {
        let req = body_json(br#"{"x": 25000000, "y": 32000000.000000004}"#);
        assert_eq!(point_of(&req), p(mm(25.0), mm(32.0)));
        assert_eq!(point_of(&body_json(br#"{"x": -10.6, "y": 7.4}"#)), p(Nm::new(-11), Nm::new(7)));
        assert_eq!(point_of(&body_json(br#"{}"#)), p(Nm::ZERO, Nm::ZERO));
    }

    /// A 20 mm board with a SIG stub ending at (10000, 8000) and a GND via at (10000, 5000), right in the way of SIG going down.
    fn setup(dir: &Path) {
        let stub = Track { id: "sig".into(), net: "SIG".into(), pins: vec![], layer: "F.Cu".into(), width: mm(0.2), pts: vec![p(mm(10.0), mm(9.0)), p(mm(10.0), mm(8.0))], arc_mid_offset: None };
        let via = Via { id: "v_gnd".into(), net: "GND".into(), at: p(mm(10.0), mm(5.0)), drill: mm(0.3), diameter: mm(0.6), from_layer: "F.Cu".into(), to_layer: "B.Cu".into() };
        setup_board(dir, vec![stub], vec![via]);
    }

    /// A 20 mm board with these tracks and vias.
    fn setup_board(dir: &Path, tracks: Vec<Track>, vias: Vec<Via>) {
        setup_board_on(dir, tracks, vias, &["F.Cu", "B.Cu"]);
    }

    /// [`setup_board`] with these copper layers.
    fn setup_board_on(dir: &Path, tracks: Vec<Track>, vias: Vec<Via>, layers: &[&str]) {
        let mut model = ConstraintModel { nets: ["SIG", "GND", "USB_DP", "USB_DN"].iter().map(|n| eda_model::Net { name: n.to_string(), pins: vec![] }).collect(), ..ConstraintModel::default() };
        model.board.layers = layers.iter().map(|l| l.to_string()).collect();
        let intent_path = dir.join("intent.yaml");
        std::fs::write(&intent_path, serde_yaml::to_string(&model).unwrap()).unwrap();
        let design = Design {
            footprint_library: None,
            sheet_contents: None,
            bus_aliases: vec![],
            symbol_library: None,
            schema: eda_model::ir::SCHEMA_VERSION,
            provenance: Provenance { engine_version: "t".into(), intent_hash: "x".into(), seed: 0, stage_hashes: vec![] },
            schematic: None,
            nets: None,
            placement: Some(PlacementSection { outline: vec![p(Nm::ZERO, Nm::ZERO), p(mm(20.0), Nm::ZERO), p(mm(20.0), mm(20.0)), p(Nm::ZERO, mm(20.0))], footprints: vec![], modules: vec![] }),
            routing: Some(RoutingSection { tracks, vias, zones: vec![], track_width_presets: vec![], via_presets: vec![], diff_pair_presets: vec![], teardrop_settings: Default::default() }),
            drawings: None,
        };
        board::save(dir, &design).unwrap();
        let meta = board::Meta { intent: intent_path.display().to_string(), snap_nm: mm(0.1), spacing_nm: mm(0.3) };
        std::fs::write(dir.join("board.json"), serde_json::to_string_pretty(&meta).unwrap()).unwrap();
    }

    fn body(v: Value) -> Vec<u8> {
        v.to_string().into_bytes()
    }

    fn start_with(dir: &Path, cell: &RouteCell, settings: Value) {
        let reply = start(dir, cell, &body(json!({ "x": 10_000_000, "y": 8_000_000, "layer": "F.Cu", "width": 200_000, "settings": settings })));
        assert_eq!(reply["ok"], json!(true), "{reply}");
    }

    /// r3 R3-3: a start without a width (the width list on "use net class") takes the start net's class width through the rules
    /// (`ImportSizes`), and the reply says it; with a width, that width -- both with "Use Starting Track Width" off, which on (the default) takes the
    /// stub's width over either (r4 R4-1). A via armed without a size has the net class's (`handleLayerSwitch`).
    #[test]
    fn a_start_without_a_width_takes_the_nets_class_width() {
        let dir = scratch("class_width");
        let stub = Track { id: "sig".into(), net: "SIG".into(), pins: vec![], layer: "F.Cu".into(), width: mm(0.2), pts: vec![p(mm(10.0), mm(9.0)), p(mm(10.0), mm(8.0))], arc_mid_offset: None };
        setup_board(&dir, vec![stub], vec![]);
        let intent = dir.join("intent.yaml");
        let mut model: ConstraintModel = serde_yaml::from_str(&std::fs::read_to_string(&intent).unwrap()).unwrap();
        model.board.net_classes.push(eda_model::NetClass { name: "Power".into(), nets: vec!["SIG".into()], track_width: Some(mm(0.5)), clearance: None, via_diameter: Some(mm(0.9)), via_drill: Some(mm(0.45)), microvia_diameter: None, microvia_drill: None, diff_pair_width: None, diff_pair_gap: None, diff_pair_via_gap: None, priority: 0 });
        std::fs::write(&intent, serde_yaml::to_string(&model).unwrap()).unwrap();
        let cell = RouteCell::default();
        // r4 R4-1: with "Use Starting Track Width" on (the default) the start on the stub's end takes its 0.2 mm, a chosen width too
        let reply = start(&dir, &cell, &body(json!({ "x": 10_000_000, "y": 8_000_000, "layer": "F.Cu" })));
        assert_eq!((reply["ok"].clone(), reply["width"].clone()), (json!(true), json!(200_000)), "{reply}");
        let reply = start(&dir, &cell, &body(json!({ "x": 10_000_000, "y": 8_000_000, "layer": "F.Cu", "width": 300_000 })));
        assert_eq!(reply["width"], json!(200_000), "{reply}");
        let reply = start(&dir, &cell, &body(json!({ "x": 10_000_000, "y": 8_000_000, "layer": "F.Cu", "auto_track_width": false })));
        assert_eq!((reply["ok"].clone(), reply["width"].clone()), (json!(true), json!(500_000)), "{reply}");
        assert_eq!(via(&cell, &body(json!({ "enabled": true, "to_layer": "B.Cu" })))["ok"], json!(true));
        let pv = mv(&cell, &body(json!({ "x": 10_000_000, "y": 5_000_000 })));
        assert_eq!((pv["via"]["diameter"].clone(), pv["via"]["drill"].clone()), (json!(900_000), json!(450_000)), "{pv}");
        let reply = start(&dir, &cell, &body(json!({ "x": 10_000_000, "y": 8_000_000, "layer": "F.Cu", "width": 300_000, "auto_track_width": false })));
        assert_eq!(reply["width"], json!(300_000), "{reply}");
    }

    /// r5 R5-8: a start's reply carries what `ROUTER_TOOL::UpdateMessagePanel` shows -- the width's source ("existing track", "user choice", the
    /// rule's: "netclass 'Power'"), the clearance and its source, the net's resolved class -- and the width the route takes when the list goes back
    /// to its net-class entry while routing (the rule's, with the connected width overridden).
    #[test]
    fn a_start_says_where_its_width_and_clearance_come_from() {
        let dir = scratch("sizes_sources");
        let stub = Track { id: "sig".into(), net: "SIG".into(), pins: vec![], layer: "F.Cu".into(), width: mm(0.2), pts: vec![p(mm(10.0), mm(9.0)), p(mm(10.0), mm(8.0))], arc_mid_offset: None };
        setup_board(&dir, vec![stub], vec![]);
        let intent = dir.join("intent.yaml");
        let mut model: ConstraintModel = serde_yaml::from_str(&std::fs::read_to_string(&intent).unwrap()).unwrap();
        model.board.net_classes.push(eda_model::NetClass { name: "Power".into(), nets: vec!["SIG".into()], track_width: Some(mm(0.5)), clearance: Some(mm(0.3)), via_diameter: None, via_drill: None, microvia_diameter: None, microvia_drill: None, diff_pair_width: None, diff_pair_gap: None, diff_pair_via_gap: None, priority: 0 });
        std::fs::write(&intent, serde_yaml::to_string(&model).unwrap()).unwrap();
        let cell = RouteCell::default();
        let at = |extra: Value| {
            let mut req = json!({ "x": 10_000_000, "y": 8_000_000, "layer": "F.Cu" });
            for (k, v) in extra.as_object().unwrap() {
                req[k] = v.clone();
            }
            start(&dir, &cell, &body(req))
        };
        let reply = at(json!({}));
        let sizes = &reply["sizes"];
        assert_eq!(sizes["width_source"], json!("existing track"), "{reply}");
        assert_eq!((sizes["clearance"].clone(), sizes["clearance_source"].clone()), (json!(300_000), json!("netclass 'Power'")), "{reply}");
        assert_eq!((sizes["rule_width"].clone(), sizes["rule_width_source"].clone()), (json!(500_000), json!("netclass 'Power'")), "{reply}");
        assert_eq!(sizes["netclass"], json!("Power and Default"), "the class sets no via sizes: the Default class completes it");
        assert_eq!(at(json!({ "auto_track_width": false, "width": 400_000 }))["sizes"]["width_source"], json!("user choice"));
        assert_eq!(at(json!({ "auto_track_width": false }))["sizes"]["width_source"], json!("netclass 'Power'"));
    }

    /// UI-LEFT-3 P3-6 (`ROUTER::movePlacing`): every preview carries the head's own clearance (`Clearance( line, nullptr )`, the net class's 0.3 mm
    /// here) and, with a via armed, the via's -- its copper's, or its hole's clearance less the annular ring when that is more (`excessHoleClearance`).
    #[test]
    fn a_preview_carries_the_clearance_of_its_head_and_its_via() {
        let dir = scratch("preview_clearance");
        let stub = Track { id: "sig".into(), net: "SIG".into(), pins: vec![], layer: "F.Cu".into(), width: mm(0.2), pts: vec![p(mm(10.0), mm(9.0)), p(mm(10.0), mm(8.0))], arc_mid_offset: None };
        setup_board(&dir, vec![stub], vec![]);
        let intent = dir.join("intent.yaml");
        let mut model: ConstraintModel = serde_yaml::from_str(&std::fs::read_to_string(&intent).unwrap()).unwrap();
        model.board.net_classes.push(eda_model::NetClass { name: "Power".into(), nets: vec!["SIG".into()], track_width: None, clearance: Some(mm(0.3)), via_diameter: None, via_drill: None, microvia_diameter: None, microvia_drill: None, diff_pair_width: None, diff_pair_gap: None, diff_pair_via_gap: None, priority: 0 });
        std::fs::write(&intent, serde_yaml::to_string(&model).unwrap()).unwrap();
        let cell = RouteCell::default();
        let reply = start(&dir, &cell, &body(json!({ "x": 10_000_000, "y": 8_000_000, "layer": "F.Cu", "width": 200_000 })));
        assert_eq!((reply["clearance"].clone(), reply["via_clearance"].clone()), (json!(300_000), Value::Null), "{reply}");
        // a 0.6 mm via of 0.3 mm drill: a 0.15 mm ring; the hole clearance (0.25 mm by default) less the ring is 0.1 mm, under the 0.3 mm
        assert_eq!(via(&cell, &body(json!({ "enabled": true, "to_layer": "B.Cu", "diameter": 600_000, "drill": 300_000 })))["ok"], json!(true));
        let pv = mv(&cell, &body(json!({ "x": 10_000_000, "y": 5_000_000 })));
        assert_eq!((pv["clearance"].clone(), pv["via_clearance"].clone()), (json!(300_000), json!(300_000)), "{pv}");
        // a hole clearance of 0.6 mm: 0.6 - 0.15 = 0.45 mm wins
        model.board.hole_clearance_nm = mm(0.6);
        std::fs::write(&intent, serde_yaml::to_string(&model).unwrap()).unwrap();
        start(&dir, &cell, &body(json!({ "x": 10_000_000, "y": 8_000_000, "layer": "F.Cu", "width": 200_000 })));
        via(&cell, &body(json!({ "enabled": true, "to_layer": "B.Cu", "diameter": 600_000, "drill": 300_000 })));
        let pv = mv(&cell, &body(json!({ "x": 10_000_000, "y": 5_000_000 })));
        assert_eq!(pv["via_clearance"], json!(450_000), "{pv}");
    }

    /// R6-R2 (`ImportSizes`: `trackWidth = bds.m_TrackMinWidth`, then `std::max( trackWidth, bds.GetCurrentTrackWidth() )`): a chosen width below
    /// the board's minimum track width routes at the minimum, "(from board minimum track width)"; at or above it, as chosen, "user choice". A width
    /// chosen while routing (W, the width menu: `onTrackViaSizeChanged` imports the sizes again) is raised the same way, and the reply says so.
    #[test]
    fn a_chosen_width_below_the_board_minimum_routes_at_the_minimum() {
        let dir = scratch("min_width");
        setup_board(&dir, vec![], vec![]);
        let intent = dir.join("intent.yaml");
        let mut model: ConstraintModel = serde_yaml::from_str(&std::fs::read_to_string(&intent).unwrap()).unwrap();
        model.board.track_width_min_nm = mm(0.2);
        std::fs::write(&intent, serde_yaml::to_string(&model).unwrap()).unwrap();
        let cell = RouteCell::default();
        let reply = start(&dir, &cell, &body(json!({ "x": 5_000_000, "y": 5_000_000, "layer": "F.Cu", "width": 100_000, "auto_track_width": false })));
        assert_eq!((reply["width"].clone(), reply["sizes"]["width_source"].clone()), (json!(200_000), json!("board minimum track width")), "{reply}");
        let pv = mv(&cell, &body(json!({ "x": 9_000_000, "y": 5_000_000, "width": 100_000 })));
        assert_eq!((pv["width"].clone(), pv["width_source"].clone()), (json!(200_000), json!("board minimum track width")), "{pv}");
        let pv = mv(&cell, &body(json!({ "x": 9_000_000, "y": 5_000_000, "width": 300_000 })));
        assert_eq!((pv["width"].clone(), pv["width_source"].clone()), (json!(300_000), json!("user choice")), "{pv}");
        let reply = start(&dir, &cell, &body(json!({ "x": 5_000_000, "y": 5_000_000, "layer": "F.Cu", "width": 200_000, "auto_track_width": false })));
        assert_eq!((reply["width"].clone(), reply["sizes"]["width_source"].clone()), (json!(200_000), json!("user choice")), "{reply}");
    }

    /// R6-R3 (`LINE_PLACER::SetLayer`): a layer key while routing moves the head to that layer while the route started on a via or pad that is on it
    /// too, or in empty space; once a fix chains the route to a segment, or when it started on a track, it is refused (the studio then arms a via).
    #[test]
    fn a_layer_key_moves_the_head_to_the_layer_until_a_fix_chains_it() {
        let dir = scratch("layer_key");
        let via = Via { id: "v_sig".into(), net: "SIG".into(), at: p(mm(5.0), mm(5.0)), drill: mm(0.3), diameter: mm(0.6), from_layer: "F.Cu".into(), to_layer: "B.Cu".into() };
        let stub = Track { id: "sig".into(), net: "SIG".into(), pins: vec![], layer: "F.Cu".into(), width: mm(0.2), pts: vec![p(mm(10.0), mm(15.0)), p(mm(12.0), mm(15.0))], arc_mid_offset: None };
        setup_board_on(&dir, vec![stub], vec![via], &["F.Cu", "In1.Cu", "B.Cu"]);
        let cell = RouteCell::default();
        let started = start(&dir, &cell, &body(json!({ "x": 5_000_000, "y": 5_000_000, "layer": "F.Cu", "width": 200_000, "auto_track_width": false })));
        assert_eq!(started["ok"], json!(true), "{started}");
        mv(&cell, &body(json!({ "x": 9_000_000, "y": 5_000_000 })));
        let switched = layer(&cell, &body(json!({ "layer": "B.Cu" })));
        assert_eq!((switched["ok"].clone(), switched["switched"].clone()), (json!(true), json!(true)), "a through via is on every layer: {switched}");
        // `updateSizesAfterRouterEvent( targetLayer, .. )` after the switch (UI-LEFT R5): the clearance asked again on B.Cu
        assert_eq!((switched["sizes"]["clearance"].clone(), switched["sizes"]["clearance_source"].clone()), (json!(200_000), json!("netclass 'Default'")), "{switched}");
        assert_eq!(mv(&cell, &body(json!({ "x": 9_000_000, "y": 5_000_000 })))["layer"], json!("B.Cu"));
        assert_eq!(fix(&cell, &body(json!({ "x": 9_000_000, "y": 5_000_000 })))["ok"], json!(true));
        let refused = layer(&cell, &body(json!({ "layer": "In1.Cu" })));
        assert_eq!((refused["ok"].clone(), refused["switched"].clone(), refused["sizes"].clone()), (json!(true), json!(false), Value::Null), "chained to the fixed segment: {refused}");
        // a start on a track's end is held to the track's layer
        let started = start(&dir, &cell, &body(json!({ "x": 12_000_000, "y": 15_000_000, "layer": "F.Cu", "width": 200_000 })));
        assert_eq!(started["ok"], json!(true), "{started}");
        assert_eq!(layer(&cell, &body(json!({ "layer": "B.Cu" })))["switched"], json!(false));
        assert_eq!(layer(&cell, &body(json!({ "layer": "Nope" })))["ok"], json!(false));
    }

    /// findings p5 F2-9: `F` routes to the nearest unconnected anchor and commits, or leaves the route going with the head where it got.
    #[test]
    fn attempt_finish_commits_at_the_nearest_unconnected_anchor() {
        let dir = scratch("attempt_finish");
        // a SIG stub to reach, and the GND via of `setup` out of the way
        let stub = Track { id: "sig".into(), net: "SIG".into(), pins: vec![], layer: "F.Cu".into(), width: mm(0.2), pts: vec![p(mm(10.0), mm(9.0)), p(mm(10.0), mm(8.0))], arc_mid_offset: None };
        let other = Track { id: "sig2".into(), net: "SIG".into(), pins: vec![], layer: "F.Cu".into(), width: mm(0.2), pts: vec![p(mm(15.0), mm(12.0)), p(mm(16.0), mm(12.0))], arc_mid_offset: None };
        setup_board(&dir, vec![stub, other], vec![]);
        let cell: RouteCell = Mutex::new(None);
        start_with(&dir, &cell, json!({ "mode": "walkaround" }));
        mv(&cell, &body(json!({ "x": 12_000_000, "y": 8_000_000 })));
        let reply = attempt_finish(&dir, &cell, &body(json!({ "x": 12_000_000, "y": 8_000_000 })));
        assert_eq!((reply["ok"].clone(), reply["finished"].clone()), (json!(true), json!(true)), "{reply}");
        let (_, design, _) = board::load(&dir).unwrap();
        let reached = design.routing.as_ref().unwrap().tracks.iter().filter(|t| t.id != "sig" && t.id != "sig2").any(|t| t.pts.contains(&p(mm(15.0), mm(12.0))));
        assert!(reached, "the new track ends on the other stub: {:?}", design.routing.as_ref().unwrap().tracks);
        assert!(cell.lock().unwrap().is_none());
    }

    /// R6-R4 (`ROUTER_TOOL::RouteSelected`: `if( groupStart ) groupStart = false; else m_iface->SetCommitFlags( APPEND_UNDO );`): Autoroute's connections
    /// each go through `ROUTER::Finish` (`attempt_finish`), and those it routes are one undo step -- the first commits a step, the others join it.
    #[test]
    fn autoroute_of_three_free_connections_is_one_undo_step() {
        let dir = scratch("autoroute_undo");
        let stub = |id: &str, net: &str, x: f64, y: f64| Track { id: id.into(), net: net.into(), pins: vec![], layer: "F.Cu".into(), width: mm(0.2), pts: vec![p(mm(x), mm(y)), p(mm(x + 1.0), mm(y))], arc_mid_offset: None };
        let mut stubs = Vec::new();
        for (i, (net, y)) in [("SIG", 2.0), ("GND", 6.0), ("USB_DP", 10.0)].into_iter().enumerate() {
            stubs.push(stub(&format!("a{i}"), net, 2.0, y));
            stubs.push(stub(&format!("b{i}"), net, 8.0, y));
        }
        setup_board(&dir, stubs, vec![]);
        let tracks = || board::load(&dir).unwrap().1.routing.unwrap().tracks;
        let before = tracks();
        let cell = RouteCell::default();
        for (i, y) in [2_000_000, 6_000_000, 10_000_000].into_iter().enumerate() {
            let started = start(&dir, &cell, &body(json!({ "x": 3_000_000, "y": y, "layer": "F.Cu", "width": 200_000, "settings": { "mode": "walkaround" } })));
            assert_eq!(started["ok"], json!(true), "{started}");
            let reply = attempt_finish(&dir, &cell, &body(json!({ "x": 8_000_000, "y": y, "append_undo": i > 0 })));
            assert_eq!(reply["finished"], json!(true), "{reply}");
        }
        assert_ne!(tracks(), before, "the routes were committed");
        board::undo(&dir, "test", Some(eda_ops::Domain::Pcb)).unwrap();
        assert_eq!(tracks(), before, "one undo takes the three autorouted connections away");
    }

    /// R7-R4 (`performRouting`: `m_iface->SetCommitFlags( 0 )` when `Finish` fails during Autoroute): connection 1 routed by `Finish`, connection 2
    /// blocked so that `Finish` stops short and finished by hand -- one undo takes connection 2 away and leaves connection 1 on the board.
    #[test]
    fn a_hand_finished_autoroute_connection_is_its_own_undo_step() {
        let dir = scratch("autoroute_hand");
        let stub = |id: &str, net: &str, x: f64, y: f64| Track { id: id.into(), net: net.into(), pins: vec![], layer: "F.Cu".into(), width: mm(0.2), pts: vec![p(mm(x), mm(y)), p(mm(x + 1.0), mm(y))], arc_mid_offset: None };
        // connection 2 (GND, y = 6) has a wall of another net across its way, from y = 3 to y = 9, so walk around cannot reach the far stub
        let wall = Track { id: "wall".into(), net: "USB_DP".into(), pins: vec![], layer: "F.Cu".into(), width: mm(0.5), pts: vec![p(mm(5.5), mm(4.0)), p(mm(5.5), mm(8.0))], arc_mid_offset: None };
        setup_board(&dir, vec![stub("a0", "SIG", 2.0, 2.0), stub("b0", "SIG", 8.0, 2.0), stub("a1", "GND", 2.0, 6.0), stub("b1", "GND", 8.0, 6.0), wall], vec![]);
        let tracks = || board::load(&dir).unwrap().1.routing.unwrap().tracks;
        let cell = RouteCell::default();
        let start_at = |y: i64| start(&dir, &cell, &body(json!({ "x": 3_000_000, "y": y, "layer": "F.Cu", "width": 200_000, "settings": { "mode": "mark_obstacles" } })));
        assert_eq!(start_at(2_000_000)["ok"], json!(true));
        assert_eq!(attempt_finish(&dir, &cell, &body(json!({ "x": 8_000_000, "y": 2_000_000, "append_undo": false })))["finished"], json!(true));
        let after_one = tracks();
        assert_eq!(start_at(6_000_000)["ok"], json!(true));
        let reply = attempt_finish(&dir, &cell, &body(json!({ "x": 8_000_000, "y": 6_000_000, "append_undo": true })));
        assert_eq!(reply["finished"], json!(false), "the wall stops Finish: {reply}");
        // by hand: round the wall, then to the stub
        for (x, y) in [(4_000_000, 6_000_000), (4_000_000, 10_000_000), (8_000_000, 10_000_000)] {
            mv(&cell, &body(json!({ "x": x, "y": y })));
            assert_eq!(fix(&cell, &body(json!({ "x": x, "y": y })))["blocked"], json!(false), "fix at {x},{y}");
        }
        mv(&cell, &body(json!({ "x": 8_000_000, "y": 6_000_000 })));
        assert_eq!(finish(&dir, &cell, &body(json!({ "x": 8_000_000, "y": 6_000_000 })))["ok"], json!(true));
        assert_ne!(tracks(), after_one, "connection 2 is on the board");
        board::undo(&dir, "test", Some(eda_ops::Domain::Pcb)).unwrap();
        assert_eq!(tracks(), after_one, "one undo takes the hand-finished connection away, and connection 1 stays");
    }

    /// R7-R1 (`frame()->UndoRedoBlock( true )` while routing): with a route session open, an undo or a redo of the board is refused and the board
    /// stays as it is; the footprint and symbol editors' own undo is not the board's; once the session ends, undo works again.
    #[test]
    fn an_undo_is_refused_while_a_route_session_is_open() {
        let dir = scratch("undo_blocked");
        setup(&dir);
        let cell: RouteCell = Mutex::new(None);
        assert!(undo_redo_blocked(&cell, Some(eda_ops::Domain::Pcb)).is_none(), "no session, nothing blocked");
        start_with(&dir, &cell, json!({ "mode": "walkaround" }));
        let refused = undo_redo_blocked(&cell, Some(eda_ops::Domain::Pcb)).expect("blocked while routing");
        assert_eq!((refused["ok"].clone(), refused["route_session"].clone()), (json!(false), json!(true)), "{refused}");
        assert!(undo_redo_blocked(&cell, None).is_some() && undo_redo_blocked(&cell, Some(eda_ops::Domain::Schematic)).is_some());
        assert!(undo_redo_blocked(&cell, Some(eda_ops::Domain::FootprintEditor)).is_none());
        assert!(undo_redo_blocked(&cell, Some(eda_ops::Domain::SymbolEditor)).is_none());
        cancel(&dir, &cell, b"{}");
        assert!(undo_redo_blocked(&cell, Some(eda_ops::Domain::Pcb)).is_none(), "the session ended");
    }

    /// findings p5 F2-3: Esc commits what the clicks fixed (`ROUTER_TOOL::performRouting`: the cancel branch breaks out of the loop, and
    /// `CommitRouting()` follows), as one undo step; only the head is dropped.
    #[test]
    fn cancel_after_two_fixes_keeps_the_fixed_runs() {
        let dir = scratch("cancel_keeps");
        setup(&dir);
        let cell: RouteCell = Mutex::new(None);
        start_with(&dir, &cell, json!({ "mode": "walkaround" }));
        for (x, y) in [(13_000_000, 8_000_000), (13_000_000, 11_000_000)] {
            mv(&cell, &body(json!({ "x": x, "y": y })));
            assert_eq!(fix(&cell, &body(json!({ "x": x, "y": y })))["blocked"], json!(false));
        }
        mv(&cell, &body(json!({ "x": 16_000_000, "y": 11_000_000 })));
        let reply = cancel(&dir, &cell, b"{}");
        assert_eq!((reply["ok"].clone(), reply["committed"].clone()), (json!(true), json!(true)), "{reply}");
        let (_, design, _) = board::load(&dir).unwrap();
        let sig: Vec<&Track> = design.routing.as_ref().unwrap().tracks.iter().filter(|t| t.net == "SIG" && t.id != "sig").collect();
        let pts: Vec<Point> = sig.iter().flat_map(|t| t.pts.iter().copied()).collect();
        assert!(pts.contains(&p(mm(13.0), mm(8.0))) && pts.contains(&p(mm(13.0), mm(11.0))), "both fixed runs are on the board: {sig:?}");
        assert!(!pts.contains(&p(mm(16.0), mm(11.0))), "the head is not: {sig:?}");
        // nothing fixed: nothing committed
        start_with(&dir, &cell, json!({ "mode": "walkaround" }));
        mv(&cell, &body(json!({ "x": 13_000_000, "y": 8_000_000 })));
        assert_eq!(cancel(&dir, &cell, b"{}")["committed"], json!(false));
    }

    /// The same when the finish is refused because the last head collides: the runs fixed before it are committed (`FixRoute( .. ); break;`,
    /// then `CommitRouting()`).
    #[test]
    fn a_refused_finish_still_commits_the_fixed_runs() {
        let dir = scratch("refused_finish");
        setup(&dir);
        let cell: RouteCell = Mutex::new(None);
        start_with(&dir, &cell, json!({ "mode": "mark_obstacles" }));
        mv(&cell, &body(json!({ "x": 13_000_000, "y": 8_000_000 })));
        assert_eq!(fix(&cell, &body(json!({ "x": 13_000_000, "y": 8_000_000 })))["blocked"], json!(false));
        // the head now ends on the GND via (10000, 5000): it collides, and Highlight collisions without "allow DRC violations" refuses it
        mv(&cell, &body(json!({ "x": 10_000_000, "y": 5_000_000 })));
        let reply = finish(&dir, &cell, &body(json!({ "x": 10_000_000, "y": 5_000_000 })));
        assert_eq!((reply["ok"].clone(), reply["committed"].clone()), (json!(false), json!(true)), "{reply}");
        let (_, design, _) = board::load(&dir).unwrap();
        let pts: Vec<Point> = design.routing.as_ref().unwrap().tracks.iter().filter(|t| t.net == "SIG" && t.id != "sig").flat_map(|t| t.pts.iter().copied()).collect();
        assert!(pts.contains(&p(mm(13.0), mm(8.0))), "the fixed run is on the board: {pts:?}");
        assert!(!pts.contains(&p(mm(10.0), mm(5.0))), "the colliding head is not: {pts:?}");
        assert!(cell.lock().unwrap().is_none(), "the session has ended");
    }

    #[test]
    fn a_request_without_settings_is_kicads_defaults() {
        let s = settings_of(&json!({}));
        let d = RoutingSettings::default();
        assert_eq!((s.mode, s.optimizer_effort, s.shove_vias, s.jump_over_obstacles, s.remove_loops, s.smart_pads, s.can_violate_drc, s.free_angle_mode, s.fix_all_segments), (d.mode, d.optimizer_effort, true, false, true, true, false, false, true));
        assert_eq!((s.shove_iteration_limit, s.walkaround_iteration_limit, s.via_force_prop_iteration_limit, s.walkaround_hug_length_threshold), (250, 40, 40, 1.5));
        assert_eq!(s.shove_time_limit_ms, 1000, "ROUTING_SETTINGS: m_shoveTimeLimit = 1000");
        // the two a client sent before there was a `settings` object
        let legacy = settings_of(&json!({ "mode": "shove", "remove_loops": false }));
        assert_eq!((legacy.mode, legacy.remove_loops), (Mode::Shove, false));
    }

    #[test]
    fn every_setting_the_dialog_has_reaches_the_router() {
        let s = settings_of(&json!({ "settings": {
            "mode": "mark_obstacles", "optimizer_effort": "full", "shove_vias": false, "jump_over_obstacles": true, "remove_loops": false,
            "smart_pads": false, "allow_drc_violations": true, "free_angle_mode": true, "fix_all_segments": false,
            "shove_iteration_limit": 12, "shove_time_limit": 350, "walkaround_iteration_limit": 7, "via_force_prop_iteration_limit": 9, "walkaround_hug_length_threshold": 3.25,
        } }));
        assert_eq!((s.mode, s.optimizer_effort), (Mode::MarkObstacles, OptEffort::Full));
        assert_eq!((s.shove_vias, s.jump_over_obstacles, s.remove_loops, s.smart_pads, s.can_violate_drc, s.free_angle_mode, s.fix_all_segments), (false, true, false, false, true, true, false));
        assert_eq!((s.shove_iteration_limit, s.walkaround_iteration_limit, s.via_force_prop_iteration_limit, s.walkaround_hug_length_threshold), (12, 7, 9, 3.25));
        assert_eq!(s.shove_time_limit_ms, 350);
        assert!(s.allow_drc_violations() && s.free_angle(), "both only count in Highlight collisions mode");
        // nonsense is clamped, not trusted
        let wild = settings_of(&json!({ "settings": { "shove_iteration_limit": -5, "via_force_prop_iteration_limit": 0, "walkaround_hug_length_threshold": -1, "shove_time_limit": -40 } }));
        assert_eq!((wild.shove_iteration_limit, wild.via_force_prop_iteration_limit, wild.walkaround_hug_length_threshold), (1, 1, 0.0));
        assert_eq!(wild.shove_time_limit_ms, 1, "a clock below a millisecond is no clock to shove by");
    }

    #[test]
    fn shove_vias_decides_whether_a_via_in_the_way_is_pushed_or_walked_around() {
        let dir = scratch("shove_vias");
        setup(&dir);
        let cell: RouteCell = Mutex::new(None);
        // Shove: the GND via at (10000, 5000) sits right on SIG's way down and is pushed aside.
        start_with(&dir, &cell, json!({ "mode": "shove" }));
        let pushed = mv(&cell, &body(json!({ "x": 10_000_000, "y": 2_000_000 })));
        assert_eq!(pushed["colliding"], json!(false), "{pushed}");
        assert_eq!(pushed["displaced_vias"].as_array().unwrap().len(), 1, "the via is shoved: {pushed}");
        assert_eq!(pushed["head"].as_array().unwrap().len(), 2, "and SIG goes straight through where it was: {pushed}");
        // The same with "Shove vias" off: the via is an obstacle like a pad, the head walks around it.
        start_with(&dir, &cell, json!({ "mode": "shove", "shove_vias": false }));
        let hugged = mv(&cell, &body(json!({ "x": 10_000_000, "y": 2_000_000 })));
        assert_eq!(hugged["colliding"], json!(false), "{hugged}");
        assert!(hugged["displaced_vias"].as_array().unwrap().is_empty(), "the via stays: {hugged}");
        assert!(hugged["head"].as_array().unwrap().len() > 2, "the head goes around it: {hugged}");
        // Changing the setting under a running session takes effect on the next move, as upstream's dialog does.
        let live = set_settings(&cell, &body(json!({ "settings": { "mode": "shove", "shove_vias": true } })));
        assert_eq!(live["ok"], json!(true));
        let again = mv(&cell, &body(json!({ "x": 10_000_000, "y": 2_000_000 })));
        assert_eq!(again["displaced_vias"].as_array().unwrap().len(), 1, "{again}");
    }

    #[test]
    fn free_angle_mode_draws_the_head_at_any_angle_only_in_highlight_collisions_mode() {
        let dir = scratch("free_angle");
        setup(&dir);
        let cell: RouteCell = Mutex::new(None);
        // (3000, -1000) from the stub's end: not a multiple of 45 degrees.
        let target = body(json!({ "x": 13_000_000, "y": 7_000_000 }));
        start_with(&dir, &cell, json!({ "mode": "mark_obstacles", "free_angle_mode": true }));
        assert_eq!(mv(&cell, &target)["head"], json!([[10_000_000, 8_000_000], [13_000_000, 7_000_000]]), "one straight leg");
        start_with(&dir, &cell, json!({ "mode": "mark_obstacles" }));
        assert_eq!(mv(&cell, &target)["head"].as_array().unwrap().len(), 3, "an elbow of 45-degree legs");
        start_with(&dir, &cell, json!({ "mode": "walkaround", "free_angle_mode": true }));
        assert_eq!(mv(&cell, &target)["head"].as_array().unwrap().len(), 3, "the switch only counts when highlighting collisions");
    }

    #[test]
    fn allow_drc_violations_lets_a_colliding_head_be_fixed_in_highlight_collisions_mode() {
        let dir = scratch("drc_violations");
        setup(&dir);
        let cell: RouteCell = Mutex::new(None);
        let onto_the_via = body(json!({ "x": 10_000_000, "y": 5_000_000 }));
        start_with(&dir, &cell, json!({ "mode": "mark_obstacles" }));
        let preview = mv(&cell, &onto_the_via);
        assert_eq!(preview["colliding"], json!(true), "{preview}");
        assert_eq!(fix(&cell, &onto_the_via)["blocked"], json!(true), "a colliding head is refused by default");
        start_with(&dir, &cell, json!({ "mode": "mark_obstacles", "allow_drc_violations": true }));
        assert_eq!(fix(&cell, &onto_the_via)["blocked"], json!(false), "and fixed once violations are allowed");
    }

    fn tracks_of(dir: &Path) -> Vec<(String, Vec<Point>)> {
        let (_, design, _) = board::load(dir).unwrap();
        design.routing.unwrap().tracks.iter().map(|t| (t.net.clone(), t.pts.clone())).collect()
    }

    fn track(id: &str, net: &str, pts: &[Point]) -> Track {
        Track { id: id.into(), net: net.into(), pins: vec![], layer: "F.Cu".into(), width: mm(0.2), pts: pts.to_vec(), arc_mid_offset: None }
    }

    fn pts_of(reply: &Value, key: &str) -> Vec<Point> {
        reply[key].as_array().unwrap_or_else(|| panic!("{key} in {reply}")).iter().map(|v| p_json(&v[0], &v[1])).collect()
    }

    /// `DRAGGER::Start`: grabbing the middle of a segment slides it (`DM_SEGMENT`), its neighbours following; the commit replaces the
    /// track with the slid one.
    #[test]
    fn a_drag_grabbed_in_the_middle_of_a_segment_slides_it() {
        let dir = scratch("drag_segment");
        setup_board(&dir, vec![track("u", "SIG", &[p(mm(2.0), mm(12.0)), p(mm(2.0), mm(10.0)), p(mm(12.0), mm(10.0)), p(mm(12.0), mm(12.0))])], vec![]);
        let cell: RouteCell = Mutex::new(None);
        let started = drag_start(&dir, &cell, &body(json!({ "x": 7_000_000, "y": 10_000_000, "layer": "F.Cu" })));
        assert_eq!(started["ok"], json!(true), "{started}");
        assert_eq!(started["drag"], json!("segment"), "the middle of the 10 mm segment: {started}");
        assert_eq!(started["line_tracks"], json!(["u"]), "the track the cursor must not snap onto while it is dragged: {started}");
        let moved = drag_move(&cell, &body(json!({ "x": 7_000_000, "y": 8_000_000 })));
        assert_eq!(moved["colliding"], json!(false), "{moved}");
        assert_eq!(moved["restored"], json!(false));
        assert_eq!(pts_of(&moved, "pts"), vec![p(mm(2.0), mm(12.0)), p(mm(2.0), mm(8.0)), p(mm(12.0), mm(8.0)), p(mm(12.0), mm(12.0))]);
        let done = drag_finish(&dir, &cell, &body(json!({ "x": 7_000_000, "y": 8_000_000 })));
        assert_eq!(done["ok"], json!(true), "{done}");
        assert_eq!(tracks_of(&dir), vec![("SIG".to_string(), vec![p(mm(2.0), mm(12.0)), p(mm(2.0), mm(8.0)), p(mm(12.0), mm(8.0)), p(mm(12.0), mm(12.0))])]);
        // near an end it is the corner instead
        let near_end = drag_start(&dir, &cell, &body(json!({ "x": 2_000_000, "y": 8_050_000, "layer": "F.Cu" })));
        assert_eq!(near_end["drag"], json!("corner"), "{near_end}");
    }

    /// UI-LEFT-3 P3-6 (`ROUTER::moveDragging` -> `updateView( .., aDragging = true )`, `ROUTER::updateView` of a route): a drag's reply carries the
    /// dragged line's own clearance, a via drag the via's and its fanout lines'; a shove's moved via carries its own in the route's reply too.
    #[test]
    fn drag_and_shove_replies_carry_the_clearances_of_what_they_show() {
        let dir = scratch("drag_clearances");
        let via = Via { id: "v".into(), net: "SIG".into(), at: p(mm(10.0), mm(5.0)), drill: mm(0.3), diameter: mm(0.6), from_layer: "F.Cu".into(), to_layer: "B.Cu".into() };
        setup_board(&dir, vec![track("u", "SIG", &[p(mm(2.0), mm(12.0)), p(mm(2.0), mm(10.0)), p(mm(12.0), mm(10.0)), p(mm(12.0), mm(12.0))]), track("sig", "SIG", &[p(mm(10.0), mm(9.0)), p(mm(10.0), mm(5.0))])], vec![via]);
        let cell: RouteCell = Mutex::new(None);
        assert_eq!(drag_start(&dir, &cell, &body(json!({ "x": 7_000_000, "y": 10_000_000, "layer": "F.Cu" })))["drag"], json!("segment"));
        let moved = drag_move(&cell, &body(json!({ "x": 7_000_000, "y": 11_000_000 })));
        assert_eq!((moved["clearance"].clone(), moved["via_clearance"].clone()), (json!(200_000), Value::Null), "the Default class's 0.2 mm: {moved}");
        let v = drag_start(&dir, &cell, &body(json!({ "x": 10_000_000, "y": 5_000_000, "layer": "F.Cu", "item": "v" })));
        assert_eq!(v["drag"], json!("via"), "{v}");
        let moved = drag_move(&cell, &body(json!({ "x": 11_000_000, "y": 5_000_000 })));
        assert_eq!((moved["clearance"].clone(), moved["via_clearance"].clone()), (Value::Null, json!(200_000)), "{moved}");
        assert_eq!(moved["fanout_clearances"].as_array().map(Vec::len), moved["fanout"].as_array().map(Vec::len), "one per fanout line: {moved}");
        assert!(moved["fanout_clearances"].as_array().unwrap().iter().all(|c| c == &json!(200_000)), "{moved}");
        // a shove: the GND via in SIG's way is moved, with its clearance
        let dir = scratch("shove_clearances");
        setup(&dir);
        start_with(&dir, &cell, json!({ "mode": "shove" }));
        let pushed = mv(&cell, &body(json!({ "x": 10_000_000, "y": 2_000_000 })));
        assert_eq!(pushed["displaced_via_clearances"], json!([200_000]), "{pushed}");
        assert_eq!(pushed["displaced_clearances"].as_array().map(Vec::len), pushed["displaced"].as_array().map(Vec::len), "{pushed}");
    }

    /// `ROUTER_TOOL::InlineDrag` drags the selection (UI-LEFT-2 RR2): D on a track that ends on a via, pressed on the via, drags the selected track from
    /// its end (`snapToItem`: within half its width of an end, that end), where the point alone takes the via (`pickSingleItem`'s via before a track).
    #[test]
    fn d_drags_the_selected_track_not_the_via_found_again_at_the_point() {
        let dir = scratch("drag_item_via");
        let via = Via { id: "v".into(), net: "SIG".into(), at: p(mm(10.0), mm(5.0)), drill: mm(0.3), diameter: mm(0.6), from_layer: "F.Cu".into(), to_layer: "B.Cu".into() };
        setup_board(&dir, vec![track("sig", "SIG", &[p(mm(10.0), mm(9.0)), p(mm(10.0), mm(5.0))])], vec![via]);
        let cell: RouteCell = Mutex::new(None);
        let found_again = drag_start(&dir, &cell, &body(json!({ "x": 10_050_000, "y": 5_050_000, "layer": "F.Cu" })));
        assert_eq!(found_again["drag"], json!("via"), "the point alone takes the via: {found_again}");
        assert!(found_again.get("start").is_none(), "no item, no snapped start: {found_again}");
        let selected = drag_start(&dir, &cell, &body(json!({ "x": 10_050_000, "y": 5_050_000, "layer": "F.Cu", "item": "sig" })));
        assert_eq!(selected["ok"], json!(true), "{selected}");
        assert_eq!(selected["drag"], json!("corner"), "the selected track, from its end on the via: {selected}");
        assert_eq!(selected["start"], json!([10_000_000, 5_000_000]), "snapped onto the track's end: {selected}");
        assert_eq!(selected["line_tracks"], json!(["sig"]), "{selected}");
        // the via selected is the via, wherever on it the press is
        let via_selected = drag_start(&dir, &cell, &body(json!({ "x": 10_100_000, "y": 5_000_000, "layer": "F.Cu", "item": "v" })));
        assert_eq!(via_selected["drag"], json!("via"), "{via_selected}");
        assert_eq!(via_selected["start"], json!([10_000_000, 5_000_000]), "a via snaps to its centre: {via_selected}");
        // an id the board has no track or via of
        assert_eq!(drag_start(&dir, &cell, &body(json!({ "x": 10_000_000, "y": 7_000_000, "layer": "F.Cu", "item": "nope" })))["ok"], json!(false));
    }

    /// A drag's commit follows the Strict switch the studio sends (`"strict"`, as `/api/cmd` takes it): Highlight collisions with Allow DRC violations
    /// commits a segment dragged onto another net's track; with Strict on the gates refuse what that does to the board, with it off it is committed.
    #[test]
    fn a_drag_commit_follows_the_strict_switch() {
        for strict in [true, false] {
            let dir = scratch(if strict { "drag_strict_on" } else { "drag_strict_off" });
            setup_board(&dir, vec![track("u", "SIG", &[p(mm(2.0), mm(12.0)), p(mm(2.0), mm(10.0)), p(mm(12.0), mm(10.0)), p(mm(12.0), mm(12.0))]), track("w", "GND", &[p(mm(4.0), mm(8.0)), p(mm(10.0), mm(8.0))])], vec![]);
            let cell: RouteCell = Mutex::new(None);
            let started = drag_start(&dir, &cell, &body(json!({ "x": 7_000_000, "y": 10_000_000, "layer": "F.Cu", "item": "u", "settings": { "mode": "mark_obstacles", "allow_drc_violations": true } })));
            assert_eq!(started["ok"], json!(true), "{started}");
            drag_move(&cell, &body(json!({ "x": 7_000_000, "y": 8_000_000 })));
            let done = drag_finish(&dir, &cell, &body(json!({ "x": 7_000_000, "y": 8_000_000, "strict": strict })));
            if strict {
                assert_eq!(done["ok"], json!(false), "{done}");
                assert!(done["message"].as_str().is_some_and(|m| m.contains("refused because --strict")), "{done}");
            } else {
                assert_eq!(done["ok"], json!(true), "Strict off: committed, violation and all: {done}");
                assert!(tracks_of(&dir).iter().any(|(net, pts)| net == "SIG" && pts.iter().any(|q| q.y == mm(8.0))));
            }
        }
    }

    /// `snapToItem` of the selected track: off its centre line the drag starts on the nearest point of the segment nearest the press (the polyline's
    /// segments are KiCad's `PCB_TRACK`s), and slides that segment; the commit replaces the track with the slid one.
    #[test]
    fn d_on_a_selected_track_starts_on_the_nearest_point_of_its_nearest_segment() {
        let dir = scratch("drag_item_snap");
        setup_board(&dir, vec![track("u", "SIG", &[p(mm(2.0), mm(12.0)), p(mm(2.0), mm(10.0)), p(mm(12.0), mm(10.0)), p(mm(12.0), mm(12.0))]), track("w", "GND", &[p(mm(4.0), mm(10.5)), p(mm(10.0), mm(10.5))])], vec![]);
        let cell: RouteCell = Mutex::new(None);
        // 0.4 mm below u's middle segment, on w: the point alone takes w, the selected u is dragged all the same
        let found_again = drag_start(&dir, &cell, &body(json!({ "x": 7_000_000, "y": 10_400_000, "layer": "F.Cu" })));
        assert_eq!(found_again["line_tracks"], json!(["w"]), "{found_again}");
        let started = drag_start(&dir, &cell, &body(json!({ "x": 7_000_000, "y": 10_400_000, "layer": "F.Cu", "item": "u" })));
        assert_eq!(started["ok"], json!(true), "{started}");
        assert_eq!(started["drag"], json!("segment"), "{started}");
        assert_eq!(started["start"], json!([7_000_000, 10_000_000]), "on u's centre line: {started}");
        assert_eq!(started["line_tracks"], json!(["u"]), "{started}");
        let moved = drag_move(&cell, &body(json!({ "x": 7_000_000, "y": 8_000_000 })));
        assert_eq!(pts_of(&moved, "pts"), vec![p(mm(2.0), mm(12.0)), p(mm(2.0), mm(8.0)), p(mm(12.0), mm(8.0)), p(mm(12.0), mm(12.0))], "{moved}");
        assert_eq!(drag_finish(&dir, &cell, &body(json!({ "x": 7_000_000, "y": 8_000_000 })))["ok"], json!(true));
        let tracks = tracks_of(&dir);
        assert!(tracks.contains(&("SIG".to_string(), vec![p(mm(2.0), mm(12.0)), p(mm(2.0), mm(8.0)), p(mm(12.0), mm(8.0)), p(mm(12.0), mm(12.0))])), "{tracks:?}");
        assert!(tracks.contains(&("GND".to_string(), vec![p(mm(4.0), mm(10.5)), p(mm(10.0), mm(10.5))])), "w untouched: {tracks:?}");
    }

    /// A locked selected track: refused with `locked` (the studio asks "Drag Anyway"), dragged with `drag_locked`.
    #[test]
    fn d_on_a_selected_locked_track_is_refused_until_drag_anyway() {
        let dir = scratch("drag_item_locked");
        setup_board(&dir, vec![track("u", "SIG", &[p(mm(2.0), mm(10.0)), p(mm(12.0), mm(10.0))])], vec![]);
        let (_, mut design, _) = board::load(&dir).unwrap();
        design.drawings = Some(eda_model::ir::DrawingsSection { locked_ids: vec!["u".into()], ..Default::default() });
        board::save(&dir, &design).unwrap();
        let cell: RouteCell = Mutex::new(None);
        let refused = drag_start(&dir, &cell, &body(json!({ "x": 7_000_000, "y": 10_000_000, "layer": "F.Cu", "item": "u" })));
        assert_eq!((refused["ok"].clone(), refused["locked"].clone()), (json!(false), json!(true)), "{refused}");
        let anyway = drag_start(&dir, &cell, &body(json!({ "x": 7_000_000, "y": 10_000_000, "layer": "F.Cu", "item": "u", "drag_locked": true })));
        assert_eq!(anyway["ok"], json!(true), "{anyway}");
        assert_eq!(anyway["drag"], json!("segment"), "{anyway}");
    }

    /// `DRAGGER::Drag` / `FixRoute`: the cursor goes somewhere the drag cannot be resolved and the line stays at the last valid position;
    /// letting go there commits that one.
    #[test]
    fn an_illegal_position_shows_the_last_valid_one_and_a_release_commits_it() {
        let dir = scratch("drag_restore");
        setup(&dir);
        let cell: RouteCell = Mutex::new(None);
        // the end of the SIG stub, with the GND via at (10000, 5000) below it
        let started = drag_start(&dir, &cell, &body(json!({ "x": 10_000_000, "y": 8_000_000, "layer": "F.Cu" })));
        assert_eq!(started["drag"], json!("corner"), "{started}");
        let valid = drag_move(&cell, &body(json!({ "x": 12_000_000, "y": 6_500_000 })));
        assert_eq!((valid["colliding"].clone(), valid["restored"].clone()), (json!(false), json!(false)), "{valid}");
        let on_the_via = drag_move(&cell, &body(json!({ "x": 10_000_000, "y": 5_000_000 })));
        assert_eq!(on_the_via["restored"], json!(true), "{on_the_via}");
        assert_eq!(on_the_via["colliding"], json!(false));
        // Walk around mode (the default): `DRAGGER::Drag`'s restore shows `m_lastDragSolution`, which `dragWalkaround` never sets -- the line
        // where the drag started (round-2 R-7); a release still commits the last valid position
        assert_eq!(on_the_via["pts"], json!([[10_000_000, 9_000_000], [10_000_000, 8_000_000]]), "the line is where it started");
        let done = drag_finish(&dir, &cell, &body(json!({ "x": 10_000_000, "y": 5_000_000 })));
        assert_eq!(done["ok"], json!(true), "{done}");
        let tracks = tracks_of(&dir);
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].1.last(), Some(&p(mm(12.0), mm(6.5))), "committed at the last valid point: {tracks:?}");
    }

    /// `GetForceMarkObstaclesMode`: a drag whose first position is already a violation only marks obstacles; Ctrl+click commits it.
    #[test]
    fn a_drag_that_starts_in_violation_only_marks_and_ctrl_click_commits_it() {
        let dir = scratch("drag_force");
        // the stub's end sits on the GND via: it is in violation where it starts
        setup_board(&dir, vec![track("sig", "SIG", &[p(mm(10.0), mm(9.0)), p(mm(10.0), mm(5.2))])], vec![Via { id: "v".into(), net: "GND".into(), at: p(mm(10.0), mm(5.0)), drill: mm(0.3), diameter: mm(0.6), from_layer: "F.Cu".into(), to_layer: "B.Cu".into() }]);
        let cell: RouteCell = Mutex::new(None);
        let started = drag_start(&dir, &cell, &body(json!({ "x": 10_000_000, "y": 5_200_000, "layer": "F.Cu" })));
        assert_eq!(started["ok"], json!(true), "{started}");
        assert_eq!((started["forced_mark_obstacles"].clone(), started["colliding"].clone()), (json!(true), json!(true)), "{started}");
        let refused = drag_finish(&dir, &cell, &body(json!({ "x": 10_000_000, "y": 5_300_000 })));
        assert_eq!(refused["ok"], json!(false), "{refused}");
        assert_eq!(refused["message"], json!("Track violates DRC. (Ctrl+Click to commit anyway.)"), "{refused}");
        // findings p5 F3-2: the refused click leaves the drag going, in its forced-mark state (`performDragging` breaks only on a fix)
        assert_eq!(refused["dragging"], json!(true));
        let moved = drag_move(&cell, &body(json!({ "x": 10_000_000, "y": 5_300_000 })));
        assert_eq!(moved["ok"], json!(true), "{moved}");
        assert_eq!(moved["forced_mark_obstacles"], json!(true), "{moved}");
        let forced = drag_finish(&dir, &cell, &body(json!({ "x": 10_000_000, "y": 5_300_000, "force_commit": true })));
        assert_eq!(forced["ok"], json!(true), "{forced}");
    }

    /// `ROUTER_TOOL::routerContinueFromEnd`: with a leg fixed, the leg is committed and the route restarts at the far end, heading for
    /// where the old head ended.
    #[test]
    fn route_from_other_end_commits_what_is_fixed_and_restarts_at_the_far_end() {
        let dir = scratch("continue");
        // a SIG stub ending at (10000, 8000) and a SIG via at (10000, 2000) it is to be connected to
        setup_board(&dir, vec![track("sig", "SIG", &[p(mm(10.0), mm(9.0)), p(mm(10.0), mm(8.0))])], vec![Via { id: "far".into(), net: "SIG".into(), at: p(mm(10.0), mm(2.0)), drill: mm(0.3), diameter: mm(0.6), from_layer: "F.Cu".into(), to_layer: "B.Cu".into() }]);
        let cell: RouteCell = Mutex::new(None);
        start_with(&dir, &cell, json!({}));
        // nothing fixed: nothing is committed, the route restarts at the via
        let first = continue_from_end(&dir, &cell, &body(json!({ "x": 10_000_000, "y": 6_500_000 })));
        assert_eq!(first["ok"], json!(true), "{first}");
        assert_eq!(first["committed"], json!(false));
        assert_eq!(first["from"], json!([10_000_000, 2_000_000]));
        assert_eq!(pts_of(&first, "head").first(), Some(&p(mm(10.0), mm(2.0))), "the new head leaves the far end");
        assert_eq!(pts_of(&first, "head").last(), Some(&p(mm(10.0), mm(6.5))), "and heads for where the old one ended");
        assert_eq!(tracks_of(&dir).len(), 1);
        // fix a leg of a route started again from the stub, then continue from the other end
        start_with(&dir, &cell, json!({}));
        let fixed = fix(&cell, &body(json!({ "x": 12_000_000, "y": 8_000_000 })));
        assert_eq!((fixed["ok"].clone(), fixed["blocked"].clone()), (json!(true), json!(false)), "{fixed}");
        let second = continue_from_end(&dir, &cell, &body(json!({ "x": 12_000_000, "y": 5_000_000 })));
        assert_eq!(second["ok"], json!(true), "{second}");
        assert_eq!(second["committed"], json!(true), "the fixed leg is on the board now");
        let tracks = tracks_of(&dir);
        assert_eq!(tracks.len(), 2, "{tracks:?}");
        assert!(tracks.iter().any(|(_, pts)| pts.first() == Some(&p(mm(10.0), mm(8.0))) && pts.last() == Some(&p(mm(12.0), mm(8.0)))), "{tracks:?}");
        assert_eq!(pts_of(&second, "head").first(), Some(&p(mm(10.0), mm(2.0))));
        // a session is running again, from the far end
        let again = mv(&cell, &body(json!({ "x": 12_000_000, "y": 5_000_000 })));
        assert_eq!(again["ok"], json!(true), "{again}");
        // the leg committed when the route restarted and the route finished from the far end are one undo step (`APPEND_UNDO`)
        let finished = finish(&dir, &cell, &body(json!({ "x": 12_000_000, "y": 8_000_000 })));
        assert_eq!(finished["ok"], json!(true), "{finished}");
        assert_eq!(tracks_of(&dir).len(), 3, "the stub, the committed leg and the route from the via");
        let undone = board::undo(&dir, "test", Some(eda_ops::Domain::Pcb));
        assert!(undone.is_ok(), "{undone:?}");
        assert_eq!(tracks_of(&dir).len(), 1, "one undo took back both commits: {:?}", tracks_of(&dir));
        // nothing left to connect to is a refusal that leaves the session alone
        let nothing = continue_from_end(&dir, &Mutex::new(None), &body(json!({ "x": 0, "y": 0 })));
        assert_eq!(nothing["ok"], json!(false));
    }

    fn via_at(id: &str, net: &str, x: Nm, y: Nm) -> Via {
        Via { id: id.into(), net: net.into(), at: p(x, y), drill: mm(0.3), diameter: mm(0.6), from_layer: "F.Cu".into(), to_layer: "B.Cu".into() }
    }

    fn vias_of(dir: &Path) -> Vec<(String, Point)> {
        let (_, design, _) = board::load(dir).unwrap();
        design.routing.unwrap().vias.iter().map(|v| (v.net.clone(), v.at)).collect()
    }

    /// A pair of vias, USB_DP and USB_DN a millimetre apart, to start a pair from.
    fn pair_board(dir: &Path) {
        setup_board(dir, vec![], vec![via_at("dp", "USB_DP", mm(3.0), mm(5.0)), via_at("dn", "USB_DN", mm(3.0), mm(6.0))]);
    }

    /// `DIFF_PAIR_PLACER` through the HTTP calls the studio makes: start on one via of a pair, move, fix, finish. Both nets are committed in
    /// one step, P first in the reply, and one undo takes both back.
    #[test]
    fn a_pair_is_routed_over_http_and_committed_as_one_undo_step() {
        let dir = scratch("dp_http");
        pair_board(&dir);
        let cell: RouteCell = Mutex::new(None);
        let started = dp_start(&dir, &cell, &body(json!({ "x": 3_000_000, "y": 6_000_000, "layer": "F.Cu", "settings": { "mode": "walkaround" } })));
        assert_eq!(started["ok"], json!(true), "{started}");
        assert_eq!((started["net_a"].clone(), started["net_b"].clone()), (json!("USB_DP"), json!("USB_DN")), "P is the net named P, whichever via was clicked: {started}");
        let moved = dp_move(&cell, &body(json!({ "x": 12_000_000, "y": 5_500_000 })));
        assert_eq!((moved["ok"].clone(), moved["colliding"].clone()), (json!(true), json!(false)), "{moved}");
        let (a, b) = (pts_of(&moved, "head_a"), pts_of(&moved, "head_b"));
        assert_eq!((a.first(), b.first()), (Some(&p(mm(3.0), mm(5.0))), Some(&p(mm(3.0), mm(6.0)))), "the lines leave the vias' centres");
        let pitch = Nm::new(moved["width"].as_i64().unwrap() + moved["gap"].as_i64().unwrap());
        let (la, lb) = (a.last().unwrap(), b.last().unwrap());
        let apart = ((la.x - lb.x).area(la.x - lb.x) + (la.y - lb.y).area(la.y - lb.y)) as f64;
        let apart = apart.sqrt();
        assert!(apart >= pitch.as_f64() - 1.0 && apart <= pitch.as_f64() + 3.0, "they end a pitch ({pitch}) apart: {apart}");
        // the pair's preview items carry their own clearances (UI-LEFT-3 P3-6 for a pair: `ROUTER::movePlacing`'s `Clearance( item, nullptr )` of each line)
        assert_eq!((moved["clearance_a"].clone(), moved["clearance_b"].clone()), (json!(200_000), json!(200_000)), "the Default class's 0.2 mm: {moved}");
        assert_eq!((moved["via_clearances"].clone(), moved["displaced_clearances"].clone()), (json!([]), json!([])), "{moved}");
        let fixed = dp_fix(&cell, &body(json!({ "x": 12_000_000, "y": 5_500_000 })));
        assert_eq!((fixed["ok"].clone(), fixed["blocked"].clone(), fixed["real_end"].clone()), (json!(true), json!(false), json!(false)), "{fixed}");
        assert_eq!(fixed["preview"]["runs_a"].as_array().unwrap().len(), 1, "one leg fixed: {fixed}");
        let done = dp_finish(&dir, &cell, &body(json!({ "x": 12_000_000, "y": 5_500_000 })));
        assert_eq!(done["ok"], json!(true), "{done}");
        let tracks = tracks_of(&dir);
        assert_eq!(tracks.len(), 2, "{tracks:?}");
        assert!(tracks.iter().any(|(net, pts)| net == "USB_DP" && pts.first() == Some(&p(mm(3.0), mm(5.0)))) && tracks.iter().any(|(net, pts)| net == "USB_DN" && pts.first() == Some(&p(mm(3.0), mm(6.0)))), "{tracks:?}");
        let undone = board::undo(&dir, "test", Some(eda_ops::Domain::Pcb));
        assert!(undone.is_ok(), "{undone:?}");
        assert!(tracks_of(&dir).is_empty(), "one undo took both lines back");
    }

    /// `V`: the head ends in a pair of vias, a click places them and the route goes on from them on the other layer; the commit has the
    /// four tracks (two per layer) and the two new vias.
    #[test]
    fn v_places_a_pair_of_vias_and_the_pair_goes_on_on_the_other_layer() {
        let dir = scratch("dp_via");
        pair_board(&dir);
        let cell: RouteCell = Mutex::new(None);
        let started = dp_start(&dir, &cell, &body(json!({ "x": 3_000_000, "y": 5_000_000, "layer": "F.Cu" })));
        assert_eq!(started["ok"], json!(true), "{started}");
        assert_eq!(dp_via(&cell, &body(json!({ "enabled": true, "to_layer": "B.Cu" })))["ok"], json!(true));
        let at = body(json!({ "x": 9_000_000, "y": 5_500_000 }));
        let moved = dp_move(&cell, &at);
        assert_eq!((moved["placing_via"].clone(), moved["colliding"].clone()), (json!(true), json!(false)), "{moved}");
        let vias = moved["vias"].as_array().unwrap();
        assert_eq!(vias.len(), 2, "{moved}");
        assert_eq!((vias[0]["net"].clone(), vias[1]["net"].clone()), (json!("USB_DP"), json!("USB_DN")));
        assert_eq!((vias[0]["from_layer"].clone(), vias[0]["to_layer"].clone()), (json!("F.Cu"), json!("B.Cu")));
        assert_eq!(moved["via_clearances"].as_array().map(Vec::len), Some(2), "one clearance per via of the head: {moved}");
        assert!(moved["via_clearances"].as_array().unwrap().iter().all(|c| c.as_i64().is_some_and(|c| c >= 200_000)), "{moved}");
        let (la, lb) = (pts_of(&moved, "head_a").pop().unwrap(), pts_of(&moved, "head_b").pop().unwrap());
        assert_eq!((la, lb), (p_json(&vias[0]["x"], &vias[0]["y"]), p_json(&vias[1]["x"], &vias[1]["y"])), "each line ends in its via");
        let fixed = dp_fix(&cell, &at);
        assert_eq!((fixed["ok"].clone(), fixed["blocked"].clone()), (json!(true), json!(false)), "{fixed}");
        assert_eq!(fixed["preview"]["layer"], json!("B.Cu"), "the route goes on on the other layer: {fixed}");
        assert_eq!(fixed["preview"]["fixed_vias"].as_array().unwrap().len(), 2);
        assert_eq!(fixed["preview"]["placing_via"], json!(false));
        let on = dp_move(&cell, &body(json!({ "x": 15_000_000, "y": 5_500_000 })));
        assert_eq!((on["layer"].clone(), on["colliding"].clone()), (json!("B.Cu"), json!(false)), "{on}");
        assert_eq!(pts_of(&on, "head_a").first().copied(), Some(p_json(&vias[0]["x"], &vias[0]["y"])), "from the via");
        let done = dp_finish(&dir, &cell, &body(json!({ "x": 15_000_000, "y": 5_500_000 })));
        assert_eq!(done["ok"], json!(true), "{done}");
        let (_, design, _) = board::load(&dir).unwrap();
        let routing = design.routing.unwrap();
        let on_layer = |layer: &str| routing.tracks.iter().filter(|t| t.layer == layer).count();
        assert_eq!((on_layer("F.Cu"), on_layer("B.Cu")), (2, 2), "two lines on each layer: {:?}", routing.tracks);
        assert_eq!(vias_of(&dir).len(), 4, "the two it started from and the two it placed: {:?}", vias_of(&dir));
    }

    /// UI-LEFT R2: `F` on a pair is `ROUTER::Finish` with the P line as the trace -- the pair is taken to the coupled pair at the nearest unconnected
    /// anchor of the P net and finished there, one undo step; it is never finished at the cursor. With nothing left to connect to, the pair goes on as
    /// it was, nothing committed.
    #[test]
    fn f_on_a_pair_finishes_it_on_the_coupled_pair_at_the_nearest_anchor_not_at_the_cursor() {
        let dir = scratch("dp_attempt_finish");
        setup_board(&dir, vec![], vec![via_at("dp", "USB_DP", mm(3.0), mm(5.0)), via_at("dn", "USB_DN", mm(3.0), mm(6.0)), via_at("dp2", "USB_DP", mm(15.0), mm(5.0)), via_at("dn2", "USB_DN", mm(15.0), mm(6.0))]);
        let cell: RouteCell = Mutex::new(None);
        let started = dp_start(&dir, &cell, &body(json!({ "x": 3_000_000, "y": 6_000_000, "layer": "F.Cu", "settings": { "mode": "walkaround" } })));
        assert_eq!(started["ok"], json!(true), "{started}");
        let at = body(json!({ "x": 8_000_000, "y": 5_500_000 }));
        assert_eq!(dp_move(&cell, &at)["colliding"], json!(false));
        let finished = dp_attempt_finish(&dir, &cell, &at);
        assert_eq!((finished["ok"].clone(), finished["finished"].clone()), (json!(true), json!(true)), "{finished}");
        assert!(cell.lock().unwrap().is_none(), "the session is over");
        let tracks = tracks_of(&dir);
        for (net, x, y) in [("USB_DP", mm(15.0), mm(5.0)), ("USB_DN", mm(15.0), mm(6.0))] {
            assert!(tracks.iter().any(|(n, pts)| n == net && pts.last() == Some(&p(x, y))), "{net} ends on its far via: {tracks:?}");
        }
        let undone = board::undo(&dir, "test", Some(eda_ops::Domain::Pcb));
        assert!(undone.is_ok(), "{undone:?}");
        assert!(tracks_of(&dir).is_empty(), "one undo step");

        // nothing to finish on: the pair goes on, nothing is committed, and the reply says where its end is
        let dir = scratch("dp_attempt_finish_nothing");
        pair_board(&dir);
        let cell: RouteCell = Mutex::new(None);
        assert_eq!(dp_start(&dir, &cell, &body(json!({ "x": 3_000_000, "y": 6_000_000, "layer": "F.Cu" })))["ok"], json!(true));
        let at = body(json!({ "x": 9_000_000, "y": 5_500_000 }));
        dp_move(&cell, &at);
        let refused = dp_attempt_finish(&dir, &cell, &at);
        assert_eq!((refused["ok"].clone(), refused["finished"].clone()), (json!(true), json!(false)), "{refused}");
        assert_eq!(refused["warp"], json!([9_000_000, 5_500_000]), "{refused}");
        assert!(cell.lock().unwrap().as_ref().is_some_and(|r| r.is_routing_diff_pair()), "the pair goes on");
        assert!(tracks_of(&dir).is_empty(), "nothing committed at the cursor");
    }

    /// UI-LEFT R2: the router's via commands in the pair tool (`handleLayerSwitch`, `DIFF_PAIR_PLACER::makeVia`'s `m_sizes.ViaType()`): a pair of
    /// microvias armed with no size takes the class's microvia size (`bds.UseNetClassVia() || viaType == VIATYPE::MICROVIA`), spans the sizes' layer
    /// pair and commits as microvias, the pair going on on the other layer.
    #[test]
    fn a_pair_of_microvias_is_committed_with_its_type_layers_and_the_class_size() {
        let dir = scratch("dp_micro");
        setup_board_on(&dir, vec![], vec![via_at("dp", "USB_DP", mm(3.0), mm(5.0)), via_at("dn", "USB_DN", mm(3.0), mm(6.0))], &["F.Cu", "In1.Cu", "In2.Cu", "B.Cu"]);
        let cell: RouteCell = Mutex::new(None);
        assert_eq!(dp_start(&dir, &cell, &body(json!({ "x": 3_000_000, "y": 6_000_000, "layer": "F.Cu", "settings": { "mode": "walkaround" } })))["ok"], json!(true));
        assert_eq!(dp_via(&cell, &body(json!({ "enabled": true, "to_layer": "In1.Cu", "via_type": "micro" })))["ok"], json!(true));
        assert_eq!(dp_via(&cell, &body(json!({ "enabled": true, "via_type": "tented" })))["ok"], json!(false), "the board's words only");
        let at = body(json!({ "x": 9_000_000, "y": 5_500_000 }));
        let moved = dp_move(&cell, &at);
        assert_eq!(moved["colliding"], json!(false), "{moved}");
        let fixed = dp_fix(&cell, &at);
        assert_eq!(fixed["preview"]["layer"], json!("In1.Cu"), "{fixed}");
        dp_move(&cell, &body(json!({ "x": 14_000_000, "y": 5_500_000 })));
        let done = dp_finish(&dir, &cell, &body(json!({ "x": 14_000_000, "y": 5_500_000 })));
        assert_eq!(done["ok"], json!(true), "{done}");
        let (_, design, _) = board::load(&dir).unwrap();
        let kind = |id: &str| design.drawings.as_ref().and_then(|d| d.via_extra(id)).map(|e| e.kind).unwrap_or_default();
        let placed: Vec<_> = design.routing.as_ref().unwrap().vias.iter().filter(|v| v.id != "dp" && v.id != "dn").map(|v| (v.from_layer.as_str(), v.to_layer.as_str(), v.diameter, v.drill, kind(&v.id))).collect();
        assert_eq!(placed, vec![("F.Cu", "In1.Cu", mm(0.3), mm(0.1), ViaKind::Micro); 2], "{:?}", design.routing.as_ref().unwrap().vias);
        assert!(design.routing.as_ref().unwrap().tracks.iter().any(|t| t.layer == "In1.Cu"), "on on In1.Cu");
    }

    /// `ROUTER::ContinueFromEnd` restarts the placer of the same mode: Route From Other End on a pair commits the fixed leg of both nets and starts a
    /// pair at the far end -- the two vias of the other pair -- heading for where the old head ended; the commits are one undo step.
    #[test]
    fn route_from_other_end_continues_a_pair_as_a_pair_and_the_two_commits_are_one_undo_step() {
        let dir = scratch("dp_continue");
        setup_board(&dir, vec![], vec![via_at("dp", "USB_DP", mm(3.0), mm(5.0)), via_at("dn", "USB_DN", mm(3.0), mm(6.0)), via_at("dp2", "USB_DP", mm(15.0), mm(5.0)), via_at("dn2", "USB_DN", mm(15.0), mm(6.0))]);
        let cell: RouteCell = Mutex::new(None);
        let started = dp_start(&dir, &cell, &body(json!({ "x": 3_000_000, "y": 6_000_000, "layer": "F.Cu", "settings": { "mode": "walkaround" } })));
        assert_eq!(started["ok"], json!(true), "{started}");
        let at = body(json!({ "x": 8_000_000, "y": 5_500_000 }));
        let moved = dp_move(&cell, &at);
        assert_eq!(moved["colliding"], json!(false), "{moved}");
        let fixed = dp_fix(&cell, &at);
        assert_eq!((fixed["ok"].clone(), fixed["blocked"].clone()), (json!(true), json!(false)), "{fixed}");
        // from the other end: the fixed leg of both nets is on the board, a pair starts on the far vias
        let on = dp_continue_from_end(&dir, &cell, &body(json!({ "x": 9_000_000, "y": 5_500_000 })));
        assert_eq!(on["ok"], json!(true), "{on}");
        assert_eq!((on["committed"].clone(), on["from"].clone()), (json!(true), json!([15_000_000, 5_000_000])), "{on}");
        assert_eq!(tracks_of(&dir).len(), 2, "one leg per net: {:?}", tracks_of(&dir));
        assert_eq!((pts_of(&on, "head_a").first().copied(), pts_of(&on, "head_b").first().copied()), (Some(p(mm(15.0), mm(5.0))), Some(p(mm(15.0), mm(6.0)))), "the pair leaves the far vias: {on}");
        assert_eq!((on["net_a"].clone(), on["net_b"].clone()), (json!("USB_DP"), json!("USB_DN")));
        assert_eq!(pts_of(&on, "head_a").last().map(|q| q.x), Some(mm(9.0)), "and heads for where the old head ended");
        // a pair is running again; finish it, and one undo takes both commits back
        let done = dp_finish(&dir, &cell, &body(json!({ "x": 9_000_000, "y": 5_500_000 })));
        assert_eq!(done["ok"], json!(true), "{done}");
        assert_eq!(tracks_of(&dir).len(), 4, "{:?}", tracks_of(&dir));
        let undone = board::undo(&dir, "test", Some(eda_ops::Domain::Pcb));
        assert!(undone.is_ok(), "{undone:?}");
        assert!(tracks_of(&dir).is_empty(), "the leg committed when the pair restarted and the pair from the far end are one undo step: {:?}", tracks_of(&dir));
        // nothing routing: refused
        let nothing = dp_continue_from_end(&dir, &Mutex::new(None), &body(json!({ "x": 0, "y": 0 })));
        assert_eq!(nothing["ok"], json!(false));
    }

    /// `FindDpPrimitivePair`'s refusals reach the studio in KiCad's words.
    #[test]
    fn a_pair_cannot_start_from_a_net_that_is_not_half_of_one() {
        let dir = scratch("dp_refused");
        setup_board(&dir, vec![], vec![via_at("g", "GND", mm(3.0), mm(5.0))]);
        let cell: RouteCell = Mutex::new(None);
        let refused = dp_start(&dir, &cell, &body(json!({ "x": 3_000_000, "y": 5_000_000, "layer": "F.Cu" })));
        assert_eq!(refused["ok"], json!(false));
        assert!(refused["message"].as_str().unwrap().contains("Unable to find complementary differential pair nets"), "{refused}");
        assert!(cell.lock().unwrap().is_none(), "no session is left");
        let nothing = dp_start(&dir, &cell, &body(json!({ "x": 15_000_000, "y": 15_000_000, "layer": "F.Cu" })));
        assert_eq!(nothing["ok"], json!(false), "{nothing}");
    }

    /// The settings the dragger and the end-of-route snapping read are in the request's `settings`.
    #[test]
    fn the_drag_and_snap_settings_reach_the_router() {
        let s = settings_of(&json!({ "settings": { "smooth_dragged_segments": false, "snap_to_tracks": false, "optimize_entire_dragged_track": true, "auto_posture": false } }));
        assert_eq!((s.smooth_dragged_segments, s.snap_to_tracks, s.optimize_entire_dragged_track, s.auto_posture), (false, false, true, false));
        let d = settings_of(&json!({}));
        assert_eq!((d.smooth_dragged_segments, d.snap_to_tracks, d.optimize_entire_dragged_track, d.auto_posture), (true, true, false, true), "KiCad's defaults");
    }

    /// `ROUTER_TOOL::handleLayerSwitch` arming a blind via (F.Cu .. In1.Cu, the route going on on In1.Cu) and then a microvia (In1.Cu .. In2.Cu): the commit
    /// has both with their own layers, sizes and types (`(via blind ..)`, `(via micro ..)` in the board file), as one step that one undo takes back.
    #[test]
    fn a_blind_via_and_a_microvia_are_committed_with_their_type_layers_and_size_as_one_undo_step() {
        let dir = scratch("typed_vias");
        let stub = Track { id: "sig".into(), net: "SIG".into(), pins: vec![], layer: "F.Cu".into(), width: mm(0.2), pts: vec![p(mm(2.0), mm(8.0)), p(mm(4.0), mm(8.0))], arc_mid_offset: None };
        setup_board_on(&dir, vec![stub], vec![], &["F.Cu", "In1.Cu", "In2.Cu", "B.Cu"]);
        let cell: RouteCell = Mutex::new(None);
        let started = start(&dir, &cell, &body(json!({ "x": 4_000_000, "y": 8_000_000, "layer": "F.Cu", "width": 200_000, "settings": { "mode": "walkaround" } })));
        assert_eq!(started["ok"], json!(true), "{started}");
        let armed = via(&cell, &body(json!({ "enabled": true, "diameter": 500_000, "drill": 250_000, "to_layer": "In1.Cu", "via_type": "blind", "span": ["F.Cu", "In1.Cu"] })));
        assert_eq!(armed["ok"], json!(true), "{armed}");
        assert_eq!(fix(&cell, &body(json!({ "x": 8_000_000, "y": 8_000_000 })))["ok"], json!(true));
        let micro = via(&cell, &body(json!({ "enabled": true, "diameter": 300_000, "drill": 100_000, "to_layer": "In2.Cu", "via_type": "micro", "span": ["In1.Cu", "In2.Cu"] })));
        assert_eq!(micro["ok"], json!(true), "{micro}");
        assert_eq!(fix(&cell, &body(json!({ "x": 12_000_000, "y": 8_000_000 })))["ok"], json!(true));
        let finished = finish(&dir, &cell, &body(json!({ "x": 15_000_000, "y": 8_000_000 })));
        assert_eq!(finished["ok"], json!(true), "{finished}");
        let (_, design, _) = board::load(&dir).unwrap();
        let vias = &design.routing.as_ref().unwrap().vias;
        let kind = |id: &str| design.drawings.as_ref().and_then(|d| d.via_extra(id)).map(|e| e.kind).unwrap_or_default();
        let mut got: Vec<(Point, &str, &str, Nm, Nm, ViaKind)> = vias.iter().map(|v| (v.at, v.from_layer.as_str(), v.to_layer.as_str(), v.diameter, v.drill, kind(&v.id))).collect();
        got.sort_by_key(|g| g.0.x);
        assert_eq!(got, vec![(p(mm(8.0), mm(8.0)), "F.Cu", "In1.Cu", mm(0.5), mm(0.25), ViaKind::Blind), (p(mm(12.0), mm(8.0)), "In1.Cu", "In2.Cu", mm(0.3), mm(0.1), ViaKind::Micro)]);
        let layers: Vec<String> = design.routing.as_ref().unwrap().tracks.iter().filter(|t| t.id != "sig").map(|t| t.layer.clone()).collect();
        assert!(layers.contains(&"In1.Cu".to_string()) && layers.contains(&"In2.Cu".to_string()), "the route went on on the via's other layer: {layers:?}");
        let undone = board::undo(&dir, "test", Some(eda_ops::Domain::Pcb));
        assert!(undone.is_ok(), "{undone:?}");
        let (_, design, _) = board::load(&dir).unwrap();
        assert!(design.routing.as_ref().unwrap().vias.is_empty(), "one undo took the route back");
        assert!(design.drawings.as_ref().is_none_or(|d| d.via_extras.is_empty()), "and the types with it");
    }

    /// UI-LEFT-3 X3-1: Place Microvia Stack at Track End with a stacked preset (`onViaStackCommand`): the route's microvia over the whole span becomes a stack of the
    /// preset when the route is committed (`finishInteractive`'s `ExpandMultiHopMicrovias`), in the route's one undo step (APPEND_UNDO).
    #[test]
    fn a_stacked_drop_is_expanded_into_a_stack_when_the_route_is_committed() {
        let dir = scratch("stack_drop");
        let stub = Track { id: "sig".into(), net: "SIG".into(), pins: vec![], layer: "F.Cu".into(), width: mm(0.2), pts: vec![p(mm(2.0), mm(8.0)), p(mm(4.0), mm(8.0))], arc_mid_offset: None };
        setup_board_on(&dir, vec![stub], vec![], &["F.Cu", "In1.Cu", "In2.Cu", "B.Cu"]);
        let cell: RouteCell = Mutex::new(None);
        assert_eq!(start(&dir, &cell, &body(json!({ "x": 4_000_000, "y": 8_000_000, "layer": "F.Cu", "width": 200_000, "settings": { "mode": "walkaround" } })))["ok"], json!(true));
        let preset = json!({ "name": "HDI", "start_layer": "F.Cu", "end_layer": "In2.Cu", "staggered": false, "via_size_nm": 300_000, "via_drill_nm": 100_000, "use_netclass": false, "filled": true, "capped": true, "pitch_nm": 0 });
        let armed = via(&cell, &body(json!({ "enabled": true, "diameter": 300_000, "drill": 100_000, "to_layer": "In2.Cu", "via_type": "micro", "span": ["F.Cu", "In2.Cu"], "stack": { "start": "F.Cu", "end": "In2.Cu", "preset": preset } })));
        assert_eq!(armed["ok"], json!(true), "{armed}");
        assert_eq!(fix(&cell, &body(json!({ "x": 8_000_000, "y": 8_000_000 })))["ok"], json!(true));
        let finished = finish(&dir, &cell, &body(json!({ "x": 12_000_000, "y": 8_000_000 })));
        assert_eq!(finished["ok"], json!(true), "{finished}");
        let (_, design, _) = board::load(&dir).unwrap();
        let stacks = &design.drawings.as_ref().unwrap().board_items.via_stacks;
        assert_eq!(stacks.len(), 1, "the drop is a stack");
        assert_eq!((stacks[0].start_layer.as_str(), stacks[0].end_layer.as_str(), stacks[0].preset.as_str(), stacks[0].origin), ("F.Cu", "In2.Cu", "HDI", p(mm(8.0), mm(8.0))));
        let vias = &design.routing.as_ref().unwrap().vias;
        assert_eq!(vias.len(), 2, "two single-hop microvias in place of the route's one: {vias:?}");
        assert!(board::undo(&dir, "test", Some(eda_ops::Domain::Pcb)).is_ok());
        let (_, design, _) = board::load(&dir).unwrap();
        assert!(design.routing.as_ref().unwrap().vias.is_empty() && design.drawings.as_ref().is_none_or(|d| d.board_items.via_stacks.is_empty()), "one undo takes the route and the stack back");
    }

    /// `via_type` is one of the words the board file has for a via's type (`through`, `blind`, `buried`, `micro`), and `span` two copper layers
    /// of the board: anything else is refused, and nothing is armed.
    #[test]
    fn a_via_request_names_its_type_and_span_in_the_boards_words() {
        let dir = scratch("typed_via_words");
        setup(&dir);
        let cell: RouteCell = Mutex::new(None);
        start_with(&dir, &cell, json!({}));
        assert_eq!(via(&cell, &body(json!({ "enabled": true, "via_type": "blind", "span": ["F.Cu", "In7.Cu"] })))["ok"], json!(false));
        assert_eq!(via(&cell, &body(json!({ "enabled": true, "via_type": "tented" })))["ok"], json!(false));
        assert_eq!(via(&cell, &body(json!({ "enabled": true, "via_type": "through", "span": ["F.Cu", "B.Cu"] })))["ok"], json!(true));
    }

    /// A 20 mm board with `R1` (two 1 mm SMD pads 2 mm apart, at (5, 10) and (7, 10)), `R2` and `R3` (one pad each, at (15, 10) and (15, 16)),
    /// N1 routed from R1.1 to R2.1 and N2 from R1.2 to R3.1, and the `tracks` given besides.
    fn setup_footprints(dir: &Path, mut tracks: Vec<Track>) {
        use eda_model::footprint::{Footprint, Pad, PadKind, PadShape};
        let smd = |n: &str, x: Nm| Pad { opposite_side: false, ext: Default::default(), number: n.into(), at: (x, Nm::ZERO), size: (mm(1.0), mm(1.0)), shape: PadShape::Rect, kind: PadKind::Smd, drill: None, drill_slot: None, rot: 0, roundrect_ratio: None };
        let fp = |name: &str, pads: Vec<Pad>| Footprint { name: name.into(), pads, courtyard: None, model: None, courtyard_outlines: vec![], models3d: vec![], art: Default::default(), library: None };
        let part = |r: &str, f: &str, pins: usize| eda_model::Part { reference: r.into(), mpn: None, lcsc: None, value: None, package: None, footprint: Some(f.into()), pins: (1..=pins).map(|i| eda_model::Pin { number: i.to_string(), name: None, kind: eda_model::PinKind::Passive }).collect(), body_nm: None, symbol: None, datasheet: None, edge: None };
        let net = |n: &str, pins: &[&str]| eda_model::Net { name: n.into(), pins: pins.iter().map(|s| s.to_string()).collect() };
        let model = ConstraintModel {
            parts: vec![part("R1", "TWO", 2), part("R2", "PAD1", 1), part("R3", "PAD1", 1)],
            nets: vec![net("N1", &["R1.1", "R2.1"]), net("N2", &["R1.2", "R3.1"]), net("GND", &[])],
            footprints: vec![fp("TWO", vec![smd("1", Nm::ZERO), smd("2", mm(2.0))]), fp("PAD1", vec![smd("1", Nm::ZERO)])],
            ..ConstraintModel::default()
        };
        let intent_path = dir.join("intent.yaml");
        std::fs::write(&intent_path, serde_yaml::to_string(&model).unwrap()).unwrap();
        tracks.push(track("t1", "N1", &[p(mm(5.0), mm(10.0)), p(mm(5.0), mm(8.0)), p(mm(13.0), mm(8.0)), p(mm(15.0), mm(10.0))]));
        tracks.push(track("t2", "N2", &[p(mm(7.0), mm(10.0)), p(mm(7.0), mm(16.0)), p(mm(15.0), mm(16.0))]));
        let at = |id: &str, x: f64, y: f64| eda_model::ir::FootprintInstance { id: id.into(), at: p(mm(x), mm(y)), rot: 0, side: eda_model::ir::Side::Top, label: Default::default() };
        let design = Design {
            footprint_library: None,
            sheet_contents: None,
            bus_aliases: vec![],
            symbol_library: None,
            schema: eda_model::ir::SCHEMA_VERSION,
            provenance: Provenance { engine_version: "t".into(), intent_hash: "x".into(), seed: 0, stage_hashes: vec![] },
            schematic: None,
            nets: None,
            placement: Some(PlacementSection { outline: vec![p(Nm::ZERO, Nm::ZERO), p(mm(20.0), Nm::ZERO), p(mm(20.0), mm(20.0)), p(Nm::ZERO, mm(20.0))], footprints: vec![at("R1", 5.0, 10.0), at("R2", 15.0, 10.0), at("R3", 15.0, 16.0)], modules: vec![] }),
            routing: Some(RoutingSection { tracks, vias: vec![], zones: vec![], track_width_presets: vec![], via_presets: vec![], diff_pair_presets: vec![], teardrop_settings: Default::default() }),
            drawings: None,
        };
        board::save(dir, &design).unwrap();
        let meta = board::Meta { intent: intent_path.display().to_string(), snap_nm: mm(0.1), spacing_nm: mm(0.3) };
        std::fs::write(dir.join("board.json"), serde_json::to_string_pretty(&meta).unwrap()).unwrap();
    }

    fn footprint_at(dir: &Path, id: &str) -> Point {
        let (_, design, _) = board::load(dir).unwrap();
        design.placement.unwrap().footprints.iter().find(|f| f.id == id).unwrap().at
    }

    /// D on a footprint (`drag_start` with `footprints`: `COMPONENT_DRAGGER`): the drag starts at the footprint's anchor (where `InlineDrag` warps
    /// the cursor), each move reports how far the footprint has gone and the lines that follow its pads, and the release moves the footprint and
    /// replaces its tracks in ONE undo step (`Cmd::Batch` of `MoveItems` and `CommitRoute`).
    #[test]
    fn a_footprint_dragged_with_d_takes_its_tracks_along_in_one_undo_step() {
        let dir = scratch("component_drag");
        setup_footprints(&dir, vec![]);
        let before = tracks_of(&dir);
        let cell: RouteCell = Mutex::new(None);
        let started = drag_start(&dir, &cell, &body(json!({ "x": 5_200_000, "y": 10_100_000, "layer": "F.Cu", "footprints": ["R1"] })));
        assert_eq!((started["ok"].clone(), started["drag"].clone()), (json!(true), json!("component")), "{started}");
        assert_eq!(started["start"], json!([5_000_000, 10_000_000]), "the footprint's anchor: {started}");
        assert_eq!(started["footprints"], json!(["R1"]));
        let moved = drag_move(&cell, &body(json!({ "x": 6_000_000, "y": 12_000_000 })));
        assert_eq!(moved["offset"], json!([1_000_000, 2_000_000]), "{moved}");
        assert_eq!(moved["colliding"], json!(false), "{moved}");
        assert_eq!(moved["fanout"].as_array().map(Vec::len), Some(2), "both tracks follow: {moved}");
        // Strict off: the move costs the board a `placement_net_compactness` failure, so Strict refuses it now that `routing_over_refdes`
        // (silk over a track, no fault in KiCad) is a warning and no longer counts among the failures Strict weighs before and after.
        let done = drag_finish(&dir, &cell, &body(json!({ "x": 6_000_000, "y": 12_000_000, "strict": false })));
        assert_eq!(done["ok"], json!(true), "{done}");
        assert!(cell.lock().unwrap().is_none(), "the session is over");
        assert_eq!(footprint_at(&dir, "R1"), p(mm(6.0), mm(12.0)));
        let after = tracks_of(&dir);
        assert_eq!(after.len(), 2, "{after:?}");
        // each track now ends on its moved pad, its far end where it was
        let ends = |net: &str| after.iter().find(|(n, _)| n == net).map(|(_, pts)| (pts[0], *pts.last().unwrap())).unwrap_or_else(|| panic!("{net}: {after:?}"));
        // (the board's net names are KiCad's: `/N1`)
        let (a, b) = ends("/N1");
        assert!([a, b].contains(&p(mm(6.0), mm(12.0))) && [a, b].contains(&p(mm(15.0), mm(10.0))), "N1: {after:?}");
        let (a, b) = ends("/N2");
        assert!([a, b].contains(&p(mm(8.0), mm(12.0))) && [a, b].contains(&p(mm(15.0), mm(16.0))), "N2: {after:?}");
        // one undo puts the footprint and both tracks back
        board::undo(&dir, "test", None).expect("undo");
        assert_eq!(footprint_at(&dir, "R1"), p(mm(5.0), mm(10.0)));
        assert_eq!(tracks_of(&dir), before);
    }

    /// `InlineDrag`: a click `COMPONENT_DRAGGER::FixRoute` refuses (a pad on another net's track) ends the drag with nothing committed and no
    /// message (`refused`, `dragging: false`). (Ctrl+click commits it in the router -- `eda_pns`'s `a_refused_component_drag_ends_and_ctrl_commits_it`
    /// -- and the studio's gates then judge the violation, as they judge every commit.)
    #[test]
    fn a_refused_footprint_drag_ends_without_a_commit() {
        let dir = scratch("component_drag_refused");
        setup_footprints(&dir, vec![track("g", "GND", &[p(mm(1.0), mm(4.0)), p(mm(12.0), mm(4.0))])]);
        let cell: RouteCell = Mutex::new(None);
        drag_start(&dir, &cell, &body(json!({ "x": 5_000_000, "y": 10_000_000, "layer": "F.Cu", "footprints": ["R1"] })));
        let moved = drag_move(&cell, &body(json!({ "x": 5_000_000, "y": 4_000_000 })));
        assert_eq!(moved["colliding"], json!(true), "R1 on the GND track: {moved}");
        let done = drag_finish(&dir, &cell, &body(json!({ "x": 5_000_000, "y": 4_000_000 })));
        assert_eq!((done["ok"].clone(), done["refused"].clone(), done["dragging"].clone()), (json!(false), json!(true), json!(false)), "{done}");
        assert!(cell.lock().unwrap().is_none(), "the drag is over");
        assert_eq!(footprint_at(&dir, "R1"), p(mm(5.0), mm(10.0)));
    }

    /// D on two selected tracks (`drag_start` with `tracks`: `MULTI_DRAGGER`): they move together, one undo step.
    #[test]
    fn two_selected_tracks_are_dragged_together() {
        let dir = scratch("multi_drag");
        setup_board(&dir, vec![track("a", "SIG", &[p(mm(2.0), mm(10.0)), p(mm(18.0), mm(10.0))]), track("b", "GND", &[p(mm(2.0), mm(12.0)), p(mm(18.0), mm(12.0))])], vec![]);
        let cell: RouteCell = Mutex::new(None);
        let started = drag_start(&dir, &cell, &body(json!({ "x": 10_000_000, "y": 10_050_000, "layer": "F.Cu", "tracks": ["a", "b"] })));
        assert_eq!((started["ok"].clone(), started["drag"].clone()), (json!(true), json!("multi")), "{started}");
        assert_eq!(started["start"], json!([10_000_000, 10_000_000]), "snapped onto a: {started}");
        let mut lines = started["line_tracks"].as_array().unwrap().clone();
        lines.sort_by_key(|v| v.to_string());
        assert_eq!(lines, vec![json!("a"), json!("b")]);
        // `InlineDrag`: the net of the item nearest the cursor is highlighted while dragging (UI-LEFT-2 RR1)
        assert_eq!(started["highlight_net"], json!("SIG"), "{started}");
        let moved = drag_move(&cell, &body(json!({ "x": 10_000_000, "y": 8_000_000 })));
        assert_eq!(moved["fanout"].as_array().map(Vec::len), Some(2), "{moved}");
        let done = drag_finish(&dir, &cell, &body(json!({ "x": 10_000_000, "y": 8_000_000 })));
        assert_eq!(done["ok"], json!(true), "{done}");
        // the leader segments' tracks are selected after the commit (`GetLastCommittedLeaderSegments`, `selectItems`): the two new tracks
        let (_, design, _) = board::load(&dir).unwrap();
        let ids: Vec<String> = design.routing.as_ref().unwrap().tracks.iter().map(|t| t.id.clone()).collect();
        let mut select: Vec<String> = done["select"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect();
        select.sort();
        let mut all = ids.clone();
        all.sort();
        assert_eq!(select, all, "{done}");
        assert!(!select.contains(&"a".to_string()) && !select.contains(&"b".to_string()), "new ids, not the dragged ones: {done}");
        let after = tracks_of(&dir);
        assert!(after.iter().any(|(n, pts)| n == "SIG" && pts.iter().any(|q| q.y == mm(8.0))), "{after:?}");
        assert!(after.iter().any(|(n, pts)| n == "GND" && pts.iter().any(|q| q.y == mm(10.0))), "b follows 2 mm below a: {after:?}");
        board::undo(&dir, "test", None).expect("undo");
        assert_eq!(tracks_of(&dir).len(), 2);
        assert!(tracks_of(&dir).iter().all(|(_, pts)| pts.len() == 2), "one undo puts both back");
    }
}
