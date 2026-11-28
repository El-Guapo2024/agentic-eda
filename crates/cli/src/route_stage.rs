//! Staged autoroute runs: `POST /api/route` and `eda board route` with a set of nets, the existing copper kept, a rip-up window round the
//! missing connections and width overrides (`docs/parity/findings/dog-board-todo.md` item 11; CLAUDE.md "Routing a board", step 5).
//!
//! KiCad has no staged autoroute: its interactive router works net by net ("Route Selected"), and its FreeRouting round trip (Specctra
//! export, FreeRouting, session import) replaces the whole routing. What is here follows FreeRouting's own means, as the router port has
//! them (`eda_freeroute::design::Stage`): existing wires fixed (`fix`) or free (`route`), only the selected nets autorouted
//! (`SelectedItemState.autoroute`), unfinished other nets ignored by the autorouter. The run's result is one undo step -- a
//! `Cmd::CommitRoute` of the copper it laid and the ids of what it ripped up -- and the response names both, with the unconnected count
//! before and after (and, when asked, kicad-cli's DRC counts) so a client can undo a run that made the board worse.

use crate::board;
use eda_model::units::Nm;
use eda_model::CheckResult;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// What a `POST /api/route` body (or `eda board route`'s flags) asks for. `{}` routes the board afresh, as before.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct RouteRequest {
    /// The batch passes at most (`max_passes`).
    pub max_passes: Option<i32>,
    /// Route only these nets (`nets`); every other net's pads and copper are obstacles.
    pub nets: Option<Vec<String>>,
    /// Every existing track and via is fixed, except those in the rip-up window (`keep_existing`).
    pub keep_existing: bool,
    /// The rip-up window: the box round each missing connection of the stage's nets, grown by this many mm (`window_mm`). Copper of
    /// the stage's nets inside it may be ripped up and routed again; another net's copper never is, as the run does not route it.
    pub window_mm: Option<f64>,
    /// The longest missing connection, mm, that gets one window over its whole box (`max_window_mm`, default
    /// [`DEFAULT_MAX_WINDOW_MM`]). A longer one gets a window round each end only: the box of a connection across the board would free
    /// most of the board's copper (scratchpad `stage.py --maxwin`, which leaves such a connection without a window).
    pub max_window_mm: Option<f64>,
    /// Nets routed at a width of their own, nm (`width_override: {net: nm}`).
    pub width_override: BTreeMap<String, Nm>,
    /// Overrides `RoutingTuning::zones_are_obstacles` for this run (`zones_are_obstacles`).
    pub zones_are_obstacles: Option<bool>,
    /// Run kicad-cli's DRC (zones refilled) before and after, and report its counts (`drc`).
    pub drc: bool,
    /// The optimizer's passes for this run in place of the tuning's (`optimizer_passes`, 0 skips it). On a dense board one optimizer
    /// pass over a staged run's free copper can take minutes.
    pub optimizer_passes: Option<i32>,
    /// Leave the board as it was when the run would leave more connections missing than it found, lose a connection of any net, or add
    /// a copper clearance error or short (`discard_if_worse`, dog-board bugs 20 and 22): the routed board is judged before anything is
    /// applied, by the ratsnest and by the in-process copper check ([`copper_errors`]). CLAUDE.md's "keep a run only if DRC improves";
    /// kicad-cli's DRC counts (`drc`) are only reported, as they need the board applied.
    pub discard_if_worse: bool,
    /// Fan out the SMD pins of the run's nets before the batch passes (`fanout`): FreeRouting 2.5's fanout pre-pass
    /// (`eda_freeroute::autoroute::fanout`). `None` takes [`eda::ROUTE_FANOUT_DEFAULT`].
    pub fanout: Option<bool>,
}

impl RouteRequest {
    /// Whether the run keeps the board's copper and routes on top of it.
    pub fn is_staged(&self) -> bool {
        self.nets.is_some() || self.keep_existing
    }

    /// The request in a `POST /api/route` body: `{}` (or no body) for a plain run.
    pub fn from_json(body: &[u8]) -> Result<RouteRequest, String> {
        if body.iter().all(u8::is_ascii_whitespace) {
            return Ok(RouteRequest::default());
        }
        let req: Value = serde_json::from_slice(body).map_err(|e| format!("the request is not JSON: {e}"))?;
        let Some(obj) = req.as_object() else { return Err("the request must be a JSON object".into()) };
        let mut out = RouteRequest::default();
        for (k, v) in obj {
            if v.is_null() {
                continue;
            }
            match k.as_str() {
                "max_passes" => match v.as_i64() {
                    Some(n) if (1..=i64::from(i32::MAX)).contains(&n) => out.max_passes = Some(n as i32),
                    _ => return Err(format!("max_passes must be a whole number from 1, not {v}")),
                },
                "nets" => {
                    let names: Option<Vec<String>> = v.as_array().map(|a| a.iter().map(|n| n.as_str().map(String::from)).collect()).flatten();
                    match names {
                        Some(n) if !n.is_empty() => out.nets = Some(n),
                        _ => return Err(format!("nets must be a list of net names, not {v}")),
                    }
                }
                "keep_existing" => out.keep_existing = v.as_bool().ok_or_else(|| format!("keep_existing must be true or false, not {v}"))?,
                "window_mm" => match v.as_f64() {
                    Some(w) if w >= 0.0 && w.is_finite() => out.window_mm = Some(w),
                    _ => return Err(format!("window_mm must be a length in mm from 0, not {v}")),
                },
                "max_window_mm" => match v.as_f64() {
                    Some(w) if w >= 0.0 && w.is_finite() => out.max_window_mm = Some(w),
                    _ => return Err(format!("max_window_mm must be a length in mm from 0, not {v}")),
                },
                "width_override" => {
                    let Some(m) = v.as_object() else { return Err(format!("width_override must map net names to widths in nm, not {v}")) };
                    for (net, w) in m {
                        match w.as_f64() {
                            Some(w) if w >= 1.0 && w.fract() == 0.0 && w <= i64::MAX as f64 => out.width_override.insert(net.clone(), Nm::new(w as i64)),
                            _ => return Err(format!("width_override for {net} must be a whole number of nm from 1, not {w}")),
                        };
                    }
                }
                "zones_are_obstacles" => out.zones_are_obstacles = Some(v.as_bool().ok_or_else(|| format!("zones_are_obstacles must be true or false, not {v}"))?),
                "drc" => out.drc = v.as_bool().ok_or_else(|| format!("drc must be true or false, not {v}"))?,
                "discard_if_worse" => out.discard_if_worse = v.as_bool().ok_or_else(|| format!("discard_if_worse must be true or false, not {v}"))?,
                "fanout" => out.fanout = Some(v.as_bool().ok_or_else(|| format!("fanout must be true or false, not {v}"))?),
                "optimizer_passes" => match v.as_i64() {
                    Some(n) if (0..=i64::from(i32::MAX)).contains(&n) => out.optimizer_passes = Some(n as i32),
                    _ => return Err(format!("optimizer_passes must be a whole number from 0, not {v}")),
                },
                other => return Err(format!("unknown route option {other:?}")),
            }
        }
        if out.optimizer_passes.is_some() && !out.is_staged() {
            return Err("optimizer_passes needs nets or keep_existing (a plain run takes the tuning's)".into());
        }
        if out.max_window_mm.is_some() && out.window_mm.is_none() {
            return Err("max_window_mm needs window_mm".into());
        }
        if out.window_mm.is_some() && !out.is_staged() {
            return Err("window_mm needs nets or keep_existing: a run that routes the board afresh has no copper to keep".into());
        }
        if !out.width_override.is_empty() && !out.is_staged() {
            return Err("width_override needs nets or keep_existing".into());
        }
        Ok(out)
    }

    /// The request in `eda board route`'s flags: `--nets A,B`, `--keep-existing`, `--window-mm F`, `--max-window-mm F`, `--width NET=MM[,NET=MM]`,
    /// `--max-passes N`, `--optimizer-passes N`, `--zones-cross`, `--discard-if-worse`, `--drc`, `--fanout` / `--no-fanout`.
    pub fn from_args(rest: &[String]) -> Result<RouteRequest, String> {
        let flag = |name: &str| rest.iter().position(|a| a == name).and_then(|i| rest.get(i + 1)).cloned();
        let has = |name: &str| rest.iter().any(|a| a == name);
        let mut body = serde_json::Map::new();
        if let Some(n) = flag("--max-passes") {
            body.insert("max_passes".into(), json!(n.parse::<i64>().map_err(|_| format!("--max-passes {n}: not a whole number"))?));
        }
        if let Some(n) = flag("--nets") {
            body.insert("nets".into(), json!(n.split(',').map(str::trim).filter(|s| !s.is_empty()).collect::<Vec<_>>()));
        }
        if let Some(n) = flag("--optimizer-passes") {
            body.insert("optimizer_passes".into(), json!(n.parse::<i64>().map_err(|_| format!("--optimizer-passes {n}: not a whole number"))?));
        }
        if has("--keep-existing") {
            body.insert("keep_existing".into(), json!(true));
        }
        if let Some(w) = flag("--window-mm") {
            body.insert("window_mm".into(), json!(w.parse::<f64>().map_err(|_| format!("--window-mm {w}: not a number"))?));
        }
        if let Some(w) = flag("--max-window-mm") {
            body.insert("max_window_mm".into(), json!(w.parse::<f64>().map_err(|_| format!("--max-window-mm {w}: not a number"))?));
        }
        if let Some(w) = flag("--width") {
            let mut m = serde_json::Map::new();
            for pair in w.split(',') {
                let (net, mm) = pair.rsplit_once('=').ok_or_else(|| format!("--width {pair}: expected NET=MM"))?;
                let mm: f64 = mm.parse().map_err(|_| format!("--width {pair}: {mm} is not a number"))?;
                m.insert(net.to_string(), json!((mm * 1e6).round() as i64));
            }
            body.insert("width_override".into(), Value::Object(m));
        }
        if has("--zones-cross") {
            body.insert("zones_are_obstacles".into(), json!(false));
        }
        if has("--discard-if-worse") {
            body.insert("discard_if_worse".into(), json!(true));
        }
        if has("--drc") {
            body.insert("drc".into(), json!(true));
        }
        if has("--fanout") {
            body.insert("fanout".into(), json!(true));
        }
        if has("--no-fanout") {
            body.insert("fanout".into(), json!(false));
        }
        RouteRequest::from_json(Value::Object(body).to_string().as_bytes())
    }
}

/// An axis-aligned box, nm: `(x0, y0, x1, y1)`.
type Rect = (i64, i64, i64, i64);

/// [`RouteRequest::max_window_mm`]'s default.
pub(crate) const DEFAULT_MAX_WINDOW_MM: f64 = 10.0;

/// The rip-up windows of missing connections `(from, to)` (nm), each box grown by `grow`: one over the connection's box, or, for one
/// longer than `max_len`, one round each end.
fn rip_up_windows(connections: impl Iterator<Item = ((i64, i64), (i64, i64))>, grow: i64, max_len: i64) -> Vec<Rect> {
    let mut out = Vec::new();
    for ((ax, ay), (bx, by)) in connections {
        if ((bx - ax) as f64).hypot((by - ay) as f64) > max_len as f64 {
            out.push((ax - grow, ay - grow, ax + grow, ay + grow));
            out.push((bx - grow, by - grow, bx + grow, by + grow));
        } else {
            out.push((ax.min(bx) - grow, ay.min(by) - grow, ax.max(bx) + grow, ay.max(by) + grow));
        }
    }
    out
}

/// Whether the segment `a`-`b` meets the box `r` (Liang-Barsky clipping).
fn segment_meets(a: (i64, i64), b: (i64, i64), r: Rect) -> bool {
    let (x0, y0) = (a.0 as f64, a.1 as f64);
    let (dx, dy) = ((b.0 - a.0) as f64, (b.1 - a.1) as f64);
    let (mut t0, mut t1) = (0.0f64, 1.0f64);
    for (p, q) in [(-dx, x0 - r.0 as f64), (dx, r.2 as f64 - x0), (-dy, y0 - r.1 as f64), (dy, r.3 as f64 - y0)] {
        if p == 0.0 {
            if q < 0.0 {
                return false;
            }
        } else {
            let t = q / p;
            if p < 0.0 {
                t0 = t0.max(t);
            } else {
                t1 = t1.min(t);
            }
            if t0 > t1 {
                return false;
            }
        }
    }
    true
}

/// Which existing tracks and vias a staged run may rip up: without `keep_existing`, the copper of the stage's nets; and the stage
/// nets' copper in a rip-up window. Another net's copper is never free: the run does not route that net, so what it ripped up would
/// stay missing (dog-board bug 20, a hand-routed DGATE track lost to an OV stage). A locked track or via (`BOARD_ITEM::IsLocked`,
/// exported `(type fix)` by `specctra_export.cpp`) is never free.
pub(crate) fn free_copper(design: &eda_model::ir::Design, stage_nets: Option<&BTreeSet<String>>, keep_existing: bool, windows: &[Rect]) -> (BTreeSet<String>, BTreeSet<String>) {
    let locked: BTreeSet<&str> = design.drawings.as_ref().map(|d| d.locked_ids.iter().map(String::as_str).collect()).unwrap_or_default();
    let in_stage = |net: &str| stage_nets.is_none_or(|s| s.contains(net));
    let windowed = |net: &str| in_stage(net) && !windows.is_empty();
    let (mut tracks, mut vias) = (BTreeSet::new(), BTreeSet::new());
    let Some(rt) = design.routing.as_ref() else { return (tracks, vias) };
    for t in &rt.tracks {
        if locked.contains(t.id.as_str()) {
            continue;
        }
        let own = !keep_existing && stage_nets.is_some_and(|s| s.contains(&t.net));
        let in_window = windowed(&t.net) && t.pts.windows(2).any(|w| windows.iter().any(|&r| segment_meets((w[0].x.get(), w[0].y.get()), (w[1].x.get(), w[1].y.get()), r)));
        if own || in_window {
            tracks.insert(t.id.clone());
        }
    }
    for v in &rt.vias {
        if locked.contains(v.id.as_str()) {
            continue;
        }
        let own = !keep_existing && stage_nets.is_some_and(|s| s.contains(&v.net));
        let (x, y) = (v.at.x.get(), v.at.y.get());
        let in_window = windowed(&v.net) && windows.iter().any(|r| r.0 <= x && x <= r.2 && r.1 <= y && y <= r.3);
        if own || in_window {
            vias.insert(v.id.clone());
        }
    }
    (tracks, vias)
}

/// The board's connectivity as KiCad's ratsnest has it (`eda_connectivity`, through the zones' last fills): the missing connections.
fn ratsnest(dir: &Path, design: &eda_model::ir::Design, model: &eda_model::ConstraintModel) -> Vec<eda_connectivity::RatsnestEdge> {
    let copper = crate::fill_api::cached(dir).map(|k| k.copper(design)).unwrap_or_default();
    eda_connectivity::analyze(design, model, &copper).ratsnest
}

/// The nets with more missing connections in `after` than in `before`.
fn lost_nets(before: &[eda_connectivity::RatsnestEdge], after: &[eda_connectivity::RatsnestEdge]) -> BTreeSet<String> {
    lost_net_names(before.iter().map(|e| e.net.as_str()), after.iter().map(|e| e.net.as_str()))
}

/// [`lost_nets`] on the missing connections' net names.
fn lost_net_names<'a>(before: impl Iterator<Item = &'a str>, after: impl Iterator<Item = &'a str>) -> BTreeSet<String> {
    let count = |nets: &mut dyn Iterator<Item = &'a str>| {
        let mut m: BTreeMap<String, usize> = BTreeMap::new();
        for n in nets {
            *m.entry(n.to_string()).or_default() += 1;
        }
        m
    };
    let (mut before, mut after) = (before, after);
    let b = count(&mut before);
    count(&mut after).into_iter().filter(|(net, n)| *n > b.get(net).copied().unwrap_or(0)).map(|(net, _)| net).collect()
}

/// The copper clearance findings of `design`'s routing (a short is a gap of 0 or less), each by the pair of item ids it names (track and
/// via ids, `REF.PIN` for a pad), counted: `eda_gates::check_routing`'s `routing_clearance`, the in-process copper-to-copper check
/// `eda::route_checked` holds the router to, measured exactly and pad by pad on the pad's own copper layers. Its one flat clearance is
/// taken here as the least the board's rules or any net class asks, so a run whose net class allows closer copper is never refused for
/// it; a gap past that, and every short, is caught. Zones are not in it (the router keeps off other nets' zones).
fn copper_errors(design: &eda_model::ir::Design, model: &eda_model::ConstraintModel) -> BTreeMap<(String, String), usize> {
    let mut model = model.clone();
    let least = model.board.net_classes.iter().filter_map(|c| c.clearance).fold(model.board.clearance, Nm::min);
    model.board.clearance = least;
    let mut out: BTreeMap<(String, String), usize> = BTreeMap::new();
    for c in eda_gates::check_routing(design, &model) {
        if c.status != eda_model::CheckStatus::Fail || c.check != "routing_clearance" {
            continue;
        }
        let items: Vec<String> = c.detail.as_ref().and_then(|d| d["items"].as_array()).map(|a| a.iter().filter_map(|i| i.as_str().map(String::from)).collect()).unwrap_or_default();
        let (a, b) = match items.as_slice() {
            [a, b] => (a.clone(), b.clone()),
            _ => (c.location.clone().unwrap_or_default(), String::new()),
        };
        *out.entry(if a <= b { (a, b) } else { (b, a) }).or_default() += 1;
    }
    out
}

/// The copper findings in `after` that `before` does not have: the pairs of items a run brought too close, or more of them.
fn new_copper_errors(before: &BTreeMap<(String, String), usize>, after: &BTreeMap<(String, String), usize>) -> Vec<(String, String)> {
    after.iter().filter(|(k, n)| **n > before.get(*k).copied().unwrap_or(0)).map(|(k, _)| k.clone()).collect()
}

/// kicad-cli's DRC counts in a report: its `counts` by severity and the unconnected items.
fn drc_counts(report: &Value) -> Value {
    if let Some(e) = report.get("error") {
        return json!({ "error": e });
    }
    json!({ "counts": report["counts"], "unconnected_items": report["unconnected_items"].as_array().map_or(0, Vec::len) })
}

fn fail(check: &str, msg: impl Into<String>) -> Vec<CheckResult> {
    vec![CheckResult::fail(check, "route", msg.into())]
}

/// A staged run on the board in `dir`, logged as `by` did it: route, apply the changes as one `CommitRoute` step, and report
/// `{ summary, added: {tracks, vias}, removed: {tracks, vias}, unconnected: {before, after}, router_unrouted, passes, worse, drc? }`. `drc`
/// runs kicad-cli's DRC (the studio sends it through its kicad-cli lane); it is asked only when `req.drc` is.
pub(crate) fn route_staged(dir: &Path, by: &str, req: &RouteRequest, progress: Option<std::sync::Arc<eda::RouteProgress>>, drc: &dyn Fn(&Path) -> Value) -> Result<Value, Vec<CheckResult>> {
    let r = (|| {
        let t = std::time::Instant::now();
        let drc_before = req.drc.then(|| drc_counts(&drc(dir)));
        let (_, design, model) = board::load(dir)?;
        let known: BTreeSet<&str> = model.nets.iter().map(|n| n.name.as_str()).collect();
        for net in req.nets.iter().flatten().chain(req.width_override.keys()) {
            if !known.contains(net.as_str()) {
                return Err(fail("route_unknown_net", format!("no net {net:?} on the board")));
            }
        }
        let edges = ratsnest(dir, &design, &model);
        let unconnected_before = edges.len();
        let stage_nets: Option<BTreeSet<String>> = req.nets.as_ref().map(|n| n.iter().cloned().collect());
        let grow = (req.window_mm.unwrap_or(0.0) * 1e6).round() as i64;
        let max_len = (req.max_window_mm.unwrap_or(DEFAULT_MAX_WINDOW_MM) * 1e6).round() as i64;
        let windows: Vec<Rect> = if req.window_mm.is_some() {
            let stage_edges = edges.iter().filter(|e| stage_nets.as_ref().is_none_or(|s| s.contains(&e.net)));
            rip_up_windows(stage_edges.map(|e| ((e.from.x.get(), e.from.y.get()), (e.to.x.get(), e.to.y.get()))), grow, max_len)
        } else {
            Vec::new()
        };
        let (free_tracks, free_vias) = free_copper(&design, stage_nets.as_ref(), req.keep_existing, &windows);
        let stage = eda::Stage { nets: stage_nets.clone(), free_tracks, free_vias, width_override: req.width_override.clone() };
        let mut rules = model.board.clone();
        if let Some(z) = req.zones_are_obstacles {
            rules.tuning.zones_are_obstacles = z;
        }
        let zone_windows = board::zone_windows(dir, &design);
        let mut opts = eda::default_route_options(&rules);
        if let Some(n) = req.max_passes {
            opts.max_passes = n;
        }
        if let Some(n) = req.optimizer_passes {
            opts.optimizer_passes = n;
        }
        opts.zone_windows = (!zone_windows.is_empty()).then_some(&zone_windows);
        opts.progress = progress.clone();
        opts.stage = Some(&stage);
        if let Some(f) = req.fanout {
            opts.fanout = f;
        }
        let routed = eda::route_design_with(&design, &model, &rules, &opts).map_err(|e| fail("route_precondition", e))?;
        let changes = routed.stage.clone().unwrap_or_default();
        let stopped = progress.as_ref().is_some_and(|p| p.stop_requested());
        let mut changed = !(changes.added_tracks.is_empty() && changes.added_vias.is_empty() && changes.removed_tracks.is_empty() && changes.removed_vias.is_empty());
        // the routed board's unconnected count, before anything is applied (through the zones' last fills, as `before`)
        let projected_edges = if changed {
            let mut trial = design.clone();
            trial.routing = Some(routed.routing.clone());
            Some(ratsnest(dir, &trial, &model))
        } else {
            None
        };
        let projected = projected_edges.as_ref().map_or(unconnected_before, Vec::len);
        // the nets the routed board has more connections missing on than before: a connection that was routed and no longer is
        let lost = projected_edges.as_ref().map(|after| lost_nets(&edges, after)).unwrap_or_default();
        // the copper errors the routed board has that the board had not (dog-board bug 22: SCL across a B.Cu pad of GND, four shorts in
        // a run that lowered the unconnected count), by the in-process clearance check, before anything is applied
        let (copper_before, copper_new) = if changed {
            let mut trial = design.clone();
            trial.routing = Some(routed.routing.clone());
            let before = copper_errors(&design, &model);
            let after = copper_errors(&trial, &model);
            (before.values().sum::<usize>(), new_copper_errors(&before, &after))
        } else {
            (0, Vec::new())
        };
        let worse = projected > unconnected_before || !lost.is_empty() || !copper_new.is_empty();
        let discarded = changed && req.discard_if_worse && worse;
        changed &= !discarded;
        let before_ids = |d: &eda_model::ir::Design| -> (BTreeSet<String>, BTreeSet<String>) {
            d.routing.as_ref().map_or_else(Default::default, |r| (r.tracks.iter().map(|t| t.id.clone()).collect(), r.vias.iter().map(|v| v.id.clone()).collect()))
        };
        let (old_tracks, old_vias) = before_ids(&design);
        let (mut added_tracks, mut added_vias) = (Vec::new(), Vec::new());
        let mut unconnected_after = unconnected_before;
        if changed {
            // Routing takes a while; keep the result only if the board is still the one that was routed. The check and the commit are
            // two steps (`step_with` takes the design lock itself), as `route_board_with`'s check and save are under one lock.
            {
                let _lock = board::lock(dir);
                let (_, now, _) = board::load(dir)?;
                if serde_json::to_value(&now).ok() != serde_json::to_value(&design).ok() {
                    return Err(fail("board_changed", "the board changed while routing; route again"));
                }
            }
            let cmd = eda_ops::Cmd::CommitRoute {
                remove_track_ids: changes.removed_tracks.clone(),
                remove_via_ids: changes.removed_vias.clone(),
                tracks: changes.added_tracks.clone(),
                vias: changes.added_vias.clone(),
                lock_tracks: Vec::new(),
                via_kinds: Vec::new(),
                track_sources: Vec::new(),
                group: None,
                keep_track_ids: Vec::new(),
            };
            board::step_with(dir, cmd, board::Strictness::Off, by)?;
            let (_, after, _) = board::load(dir)?;
            let (new_tracks, new_vias) = before_ids(&after);
            added_tracks = new_tracks.difference(&old_tracks).cloned().collect();
            added_vias = new_vias.difference(&old_vias).cloned().collect();
            unconnected_after = ratsnest(dir, &after, &model).len();
        }
        let drc_after = (req.drc && changed).then(|| drc_counts(&drc(dir))).or_else(|| drc_before.clone());
        let summary = format!(
            "route{} (staged{}): +{} track(s) +{} via(s), -{} track(s) -{} via(s); unconnected {} -> {}{} in {:.1?}",
            if stopped { " (stopped)" } else { "" },
            stage_nets.as_ref().map_or(String::new(), |s| format!(", {} net(s)", s.len())),
            added_tracks.len(),
            added_vias.len(),
            if discarded { 0 } else { changes.removed_tracks.len() },
            if discarded { 0 } else { changes.removed_vias.len() },
            unconnected_before,
            unconnected_after,
            if discarded {
                format!(
                    " (discarded: the routed board had {projected}{}{})",
                    if lost.is_empty() { String::new() } else { format!(", connections lost on {}", lost.iter().cloned().collect::<Vec<_>>().join(", ")) },
                    if copper_new.is_empty() { String::new() } else { format!(", {} new copper clearance error(s)", copper_new.len()) }
                )
            } else {
                String::new()
            },
            t.elapsed()
        );
        let mut out = json!({
            "ok": true,
            "summary": summary,
            "staged": true,
            "changed": changed,
            "stopped": stopped,
            "added": { "tracks": added_tracks, "vias": added_vias },
            "removed": if discarded { json!({ "tracks": [], "vias": [] }) } else { json!({ "tracks": changes.removed_tracks, "vias": changes.removed_vias }) },
            "unconnected": { "before": unconnected_before, "after": unconnected_after, "routed": projected },
            "discarded": discarded,
            // the nets the router itself left apart, by its own contacts (a trace end at a pad centre, `Trace.get_normal_contacts`): it can
            // name a net KiCad's connectivity (`unconnected`) finds joined
            "router_unrouted": routed.unrouted,
            "passes": routed.passes.len(),
            "windows": windows.len(),
            "free": { "tracks": stage.free_tracks.len(), "vias": stage.free_vias.len() },
            "lost_nets": lost,
            // the in-process copper clearance check (shorts included) before the run and the item pairs the routed board adds to it
            "copper_errors": { "before": copper_before, "new": copper_new.iter().map(|(a, b)| json!([a, b])).collect::<Vec<_>>() },
            "worse": worse,
        });
        if let (Some(b), Some(a)) = (drc_before, drc_after) {
            let errors = |v: &Value| v["counts"]["error"].as_u64().unwrap_or(0);
            if errors(&a) > errors(&b) {
                out["worse"] = json!(true);
            }
            out["drc"] = json!({ "before": b, "after": a });
        }
        Ok(out)
    })();
    // A run that changed something is logged by its `CommitRoute` step; one that failed or changed nothing, here.
    match &r {
        Ok(v) if !v["changed"].as_bool().unwrap_or(false) => board::log_activity(dir, by, "route", true, v["summary"].as_str().unwrap_or("")),
        Ok(_) => {}
        Err(e) => board::log_activity(dir, by, "route", false, &board::reasons(e)),
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `POST /api/route`'s body: the staged options, each checked; `{}` is a plain run.
    #[test]
    fn a_route_request_reads_the_staged_options() {
        assert_eq!(RouteRequest::from_json(b""), Ok(RouteRequest::default()));
        assert_eq!(RouteRequest::from_json(b"{}"), Ok(RouteRequest::default()));
        let r = RouteRequest::from_json(br#"{"nets": ["VLEG1", "A"], "keep_existing": true, "window_mm": 3, "width_override": {"VLEG1": 300000}, "max_passes": 4, "zones_are_obstacles": false, "drc": true, "optimizer_passes": 0, "discard_if_worse": true, "fanout": true}"#).unwrap();
        assert_eq!(r.fanout, Some(true));
        assert_eq!(RouteRequest::from_json(b"{}").unwrap().fanout, None, "unset: the default");
        assert!(RouteRequest::from_json(br#"{"fanout": 1}"#).is_err());
        let args = |a: &[&str]| RouteRequest::from_args(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>()).unwrap().fanout;
        assert_eq!((args(&["--fanout"]), args(&["--no-fanout"]), args(&[])), (Some(true), Some(false), None));
        assert!(r.discard_if_worse);
        assert_eq!(r.optimizer_passes, Some(0));
        assert_eq!(r.nets, Some(vec!["VLEG1".to_string(), "A".to_string()]));
        assert!(r.keep_existing && r.drc && r.is_staged());
        assert_eq!((r.window_mm, r.max_passes, r.zones_are_obstacles), (Some(3.0), Some(4), Some(false)));
        assert_eq!(r.width_override.get("VLEG1"), Some(&Nm::new(300_000)));
        for bad in [
            &br#"{"max_passes": 0}"#[..],
            br#"{"nets": []}"#,
            br#"{"nets": "A"}"#,
            br#"{"window_mm": 2}"#,
            br#"{"nets": ["A"], "window_mm": -1}"#,
            br#"{"nets": ["A"], "width_override": {"A": 0.3}}"#,
            br#"{"width_override": {"A": 300000}}"#,
            br#"{"keep": true}"#,
            br#"{"optimizer_passes": 1}"#,
            br#"{"nets": ["A"], "optimizer_passes": -1}"#,
            b"[1]",
        ] {
            assert!(RouteRequest::from_json(bad).is_err(), "{}", String::from_utf8_lossy(bad));
        }
        let args: Vec<String> = ["--nets", "VLEG1,B", "--keep-existing", "--window-mm", "3", "--width", "VLEG1=0.3", "--max-passes", "2"].map(String::from).to_vec();
        let a = RouteRequest::from_args(&args).unwrap();
        assert_eq!((a.nets.clone(), a.keep_existing, a.window_mm, a.max_passes), (Some(vec!["VLEG1".to_string(), "B".to_string()]), true, Some(3.0), Some(2)));
        assert_eq!(a.width_override.get("VLEG1"), Some(&Nm::new(300_000)));
    }

    /// The free copper: the stage's own without `keep_existing`, and the stage nets' in a window; never a locked item, never another
    /// net's (dog-board bug 20: two nets cross the window, only one is routed; the other's track and via survive).
    #[test]
    fn the_free_copper_is_the_windows_and_the_stages() {
        use eda_model::ir::{Point, RoutingSection, Track, Via};
        use eda_model::units::mm;
        let track = |id: &str, net: &str, x0: f64, x1: f64| Track { id: id.into(), net: net.into(), pins: vec![], layer: "F.Cu".into(), width: mm(0.2), pts: vec![Point { x: mm(x0), y: mm(5.0) }, Point { x: mm(x1), y: mm(5.0) }], arc_mid_offset: None };
        let via = |id: &str, net: &str, x: f64| Via { id: id.into(), net: net.into(), at: Point { x: mm(x), y: mm(5.0) }, drill: mm(0.3), diameter: mm(0.6), from_layer: "F.Cu".into(), to_layer: "B.Cu".into() };
        let mut design: eda_model::ir::Design = serde_json::from_value(json!({
            "schema": eda_model::ir::SCHEMA_VERSION,
            "provenance": { "engine_version": "t", "intent_hash": "x", "seed": 0, "stage_hashes": [] }
        }))
        .unwrap();
        design.routing = Some(RoutingSection {
            tracks: vec![
                track("t_s", "S", 0.0, 1.0),
                track("t_swin", "S", 9.5, 10.5),
                track("t_win", "F", 9.0, 11.0),
                track("t_far", "F", 30.0, 31.0),
                track("t_un", "U", 9.0, 11.0),
                track("t_lock", "S", 10.0, 10.5),
            ],
            vias: vec![via("v_swin", "S", 9.8), via("v_win", "F", 10.0), via("v_far", "F", 40.0)],
            zones: vec![],
            track_width_presets: Default::default(),
            via_presets: Default::default(),
            diff_pair_presets: Default::default(),
            teardrop_settings: Default::default(),
        });
        let mut drawings = eda_model::ir::DrawingsSection::default();
        drawings.locked_ids = vec!["t_lock".into()];
        design.drawings = Some(drawings);
        let stage: BTreeSet<String> = ["S".to_string()].into();
        let window = [(mm(8.0).get(), mm(4.0).get(), mm(12.0).get(), mm(6.0).get())];
        let (t, v) = free_copper(&design, Some(&stage), false, &window);
        assert_eq!(t, ["t_s", "t_swin"].map(String::from).into());
        assert_eq!(v, ["v_swin"].map(String::from).into(), "the other nets' via in the window stays");
        let (t, v) = free_copper(&design, Some(&stage), true, &window);
        assert_eq!(t, ["t_swin"].map(String::from).into(), "kept: the stage's own copper is fixed outside the window; F and U are not routed");
        assert_eq!(v, ["v_swin"].map(String::from).into());
        let (t, v) = free_copper(&design, Some(&stage), true, &[]);
        assert!(t.is_empty() && v.is_empty(), "no window, nothing free");
        // every net routed (no `nets`): every unlocked net's copper in the window is free
        let (t, v) = free_copper(&design, None, true, &window);
        assert_eq!(t, ["t_swin", "t_un", "t_win"].map(String::from).into());
        assert_eq!(v, ["v_swin", "v_win"].map(String::from).into());
        assert!(segment_meets((0, 0), (10, 10), (4, 4, 6, 6)) && !segment_meets((0, 0), (10, 0), (4, 1, 6, 6)) && segment_meets((5, -5), (5, 5), (0, 0, 10, 1)));
    }

    /// A long connection gets a window round each end, not its whole box (bug 11's leftover; `stage.py --maxwin`).
    #[test]
    fn a_long_connection_gets_a_window_at_each_end() {
        let mm = |v: f64| (v * 1e6) as i64;
        let short = ((mm(1.0), mm(1.0)), (mm(4.0), mm(5.0)));
        let long = ((mm(0.0), mm(0.0)), (mm(60.0), mm(40.0)));
        let w = rip_up_windows([short, long].into_iter(), mm(2.0), mm(10.0));
        assert_eq!(w, vec![(mm(-1.0), mm(-1.0), mm(6.0), mm(7.0)), (mm(-2.0), mm(-2.0), mm(2.0), mm(2.0)), (mm(58.0), mm(38.0), mm(62.0), mm(42.0))]);
        assert_eq!(rip_up_windows([long].into_iter(), mm(2.0), mm(100.0)), vec![(mm(-2.0), mm(-2.0), mm(62.0), mm(42.0))], "under the cap: the box");
        let r = RouteRequest::from_json(br#"{"nets": ["A"], "window_mm": 2, "max_window_mm": 5}"#).unwrap();
        assert_eq!(r.max_window_mm, Some(5.0));
        assert!(RouteRequest::from_json(br#"{"nets": ["A"], "max_window_mm": 5}"#).is_err(), "needs a window");
        assert!(RouteRequest::from_json(br#"{"nets": ["A"], "window_mm": 2, "max_window_mm": -5}"#).is_err());
        let args: Vec<String> = ["--nets", "A", "--window-mm", "2", "--max-window-mm", "8"].map(String::from).to_vec();
        assert_eq!(RouteRequest::from_args(&args).unwrap().max_window_mm, Some(8.0));
    }

    /// `discard_if_worse` refuses a run that adds a copper error (bug 22: four SCL tracks across a GND pad, kept because the unconnected
    /// count fell). On the two-part test board a VCC track across U1's GND pad is a new error; one already on the board before the run
    /// is not, nor is a track 2 mm clear; and a net class that allows closer copper is never judged by the board's clearance.
    #[test]
    fn a_run_that_adds_a_copper_error_is_worse() {
        use eda_model::ir::{Point, RoutingSection, Track};
        use eda_model::units::mm;
        let dir = crate::board::tests::scratch("route_stage_copper_errors");
        crate::board::tests::setup(&dir);
        let (_, mut design, mut model) = crate::board::load(&dir).unwrap();
        let track = |id: &str, net: &str, (x0, y0): (f64, f64), (x1, y1): (f64, f64)| Track { id: id.into(), net: net.into(), pins: vec![], layer: "F.Cu".into(), width: mm(0.2), pts: vec![Point { x: mm(x0), y: mm(y0) }, Point { x: mm(x1), y: mm(y1) }], arc_mid_offset: None };
        let routing = |tracks: Vec<Track>| RoutingSection { tracks, ..serde_json::from_value(json!({ "tracks": [], "vias": [] })).unwrap() };
        // U1's pad 1 (GND) is at (4, 5), U2's pad 1 at (14, 5); a GND track already crosses U2's pad 2 (VCC, at (16, 5))
        design.routing = Some(routing(vec![track("t_old", "GND", (16.0, 3.0), (16.0, 7.0))]));
        let before = copper_errors(&design, &model);
        assert_eq!(before.keys().cloned().collect::<Vec<_>>(), vec![("U2.2".to_string(), "t_old".to_string())], "{before:?}");
        let mut clear = design.clone();
        clear.routing.as_mut().unwrap().tracks.push(track("t_clear", "VCC", (2.0, 8.0), (8.0, 8.0)));
        assert!(new_copper_errors(&before, &copper_errors(&clear, &model)).is_empty(), "2 mm clear of everything, and the old error is not new");
        let mut short = design.clone();
        short.routing.as_mut().unwrap().tracks.push(track("t_new", "VCC", (4.0, 3.0), (4.0, 7.0)));
        assert_eq!(new_copper_errors(&before, &copper_errors(&short, &model)), vec![("U1.1".to_string(), "t_new".to_string())]);
        // a VCC track 0.15 mm from U1's GND pad's edge: a clearance error at the board's 0.2 mm, none when a class allows 0.1 mm
        let mut near = design.clone();
        near.routing.as_mut().unwrap().tracks.push(track("t_near", "VCC", (4.65, 3.0), (4.65, 7.0)));
        model.board.clearance = mm(0.2);
        assert_eq!(new_copper_errors(&before, &copper_errors(&near, &model)).len(), 1);
        model.board.net_classes.push(eda_model::NetClass { name: "tight".into(), nets: vec!["VCC".into()], track_width: None, clearance: Some(mm(0.1)), via_diameter: None, via_drill: None, microvia_diameter: None, microvia_drill: None, diff_pair_width: None, diff_pair_gap: None, diff_pair_via_gap: None, priority: 0 });
        assert!(new_copper_errors(&before, &copper_errors(&near, &model)).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `discard_if_worse` refuses a run that leaves a net with more connections missing, even when the total falls (bug 20: 314 -> 310
    /// with a DGATE connection lost).
    #[test]
    fn a_net_with_more_missing_connections_is_lost() {
        let before = ["OV", "OV", "EN", "X"];
        let after = ["OV", "DGATE", "X"];
        assert_eq!(lost_net_names(before.into_iter(), after.into_iter()), ["DGATE".to_string()].into());
        assert!(lost_net_names(before.into_iter(), ["OV", "X"].into_iter()).is_empty());
        assert_eq!(lost_net_names(["X"].into_iter(), ["X", "X"].into_iter()), ["X".to_string()].into());
    }
}
