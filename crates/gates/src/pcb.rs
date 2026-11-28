//! T3 gates for the physical stages: placement and routing.
//!
//! These are exact-geometry judges, deliberately independent of how the
//! placer/router reached their answer (no grid, no occupancy map): copper
//! edge-to-edge distances against `BoardRules::clearance` (every pad by its
//! exact outline, the geometry core's `Shape`s the router collides),
//! union-find connectivity over real pad copper, courtyard overlap and
//! outline containment. The generators are free to change; this is what has
//! to hold.

use eda_drc::kimath::Shape;
use eda_model::footprint::{placed_courtyard, placed_pads};
use eda_model::ir::{Design, FootprintInstance, Point, Side, Track, Nm, Via};
use eda_model::{CheckResult, ConstraintModel, PlacementRule};
use std::collections::{BTreeMap, HashMap};

// ------------------------------------------------------------- geometry

fn point_in_polygon(p: Point, poly: &[Point]) -> bool {
    let mut inside = false;
    let n = poly.len();
    // a board with no outline (KiCad's via_stacks.kicad_pcb has no Edge.Cuts) holds nothing
    if n == 0 {
        return false;
    }
    let mut j = n - 1;
    for i in 0..n {
        let (xi, yi) = (poly[i].x, poly[i].y);
        let (xj, yj) = (poly[j].x, poly[j].y);
        if (yi > p.y) != (yj > p.y) {
            let x_int = xi.as_f64() + (p.y - yi).as_f64() * (xj - xi).as_f64() / (yj - yi).as_f64();
            if (p.x.as_f64()) < x_int {
                inside = !inside;
            }
        }
        j = i;
    }
    inside
}

/// Inside the zone's outline and in none of its holes.
fn in_zone(p: Point, z: &eda_model::ir::Zone) -> bool {
    point_in_polygon(p, &z.outline) && !z.holes.iter().any(|h| h.len() >= 3 && point_in_polygon(p, h))
}

/// What `kicad-cli pcb drc` reports as `invalid_outline` ("Board has malformed outline") for the board's Edge.Cuts, from the live port of the same
/// check (`eda_drc::outline::check_board_outline`): a gap wider than the chaining epsilon, a chain that crosses itself, a contour that crosses another,
/// a line a few nanometres long. One finding per place, located at the Edge.Cuts items it names (or `outline`). A board whose outline is its polygon has
/// nothing to check, and says nothing; one with other Edge.Cuts items passes once when they chain cleanly. This is not a second DRC -- kicad-cli's
/// run on the exported file is the judge -- it is the outline the router and the 3D view are working from, reported while it is drawn.
fn outline_malformed(design: &Design, model: &ConstraintModel) -> Vec<CheckResult> {
    if !(eda_model::outline::has_edge_cuts_shapes(design) || eda_model::outline::outline_is_shapes(design) || has_footprint_edges(design, model)) {
        return Vec::new();
    }
    let errors = eda_drc::outline::check_board_outline_with(design, Some(model));
    if errors.is_empty() {
        return vec![CheckResult::pass("placement_outline_malformed")];
    }
    errors
        .iter()
        .map(|e| {
            let mut ids: Vec<&str> = e.item_a.iter().chain(e.item_b.iter()).map(String::as_str).collect();
            ids.sort_unstable();
            ids.dedup();
            let location = if ids.is_empty() { "outline".to_string() } else { ids.join("/") };
            CheckResult::fail("placement_outline_malformed", location, format!("{} at ({:.3}, {:.3}) mm", e.describe(), eda_model::units::to_mm(e.at.x), eda_model::units::to_mm(e.at.y)))
        })
        .collect()
}

/// Some footprint has Edge.Cuts of its own (a slot, a notch), which the outline takes in.
fn has_footprint_edges(design: &Design, model: &ConstraintModel) -> bool {
    !eda_drc::outline::footprint_edge_cuts_shapes(design, model).is_empty()
}

/// Where the board's parts and copper must lie: `placement.outline` as the plain polygon it is for a board that has nothing else on Edge.Cuts, or,
/// when Edge.Cuts has cutouts, arcs or several outlines, the outline KiCad builds from them (`eda_drc::outline`) -- a courtyard in a cutout is not
/// on the board. A malformed outline (it does not chain) falls back to the polygon, which is then the rectangle round the edges.
enum Region<'a> {
    Plain(&'a [Point]),
    Complex(eda_drc::outline::BoardOutline),
}

impl<'a> Region<'a> {
    fn of(design: &Design, model: &ConstraintModel, polygon: &'a [Point]) -> Region<'a> {
        if eda_model::outline::has_edge_cuts_shapes(design) || eda_model::outline::outline_is_shapes(design) || has_footprint_edges(design, model) {
            let outline = eda_drc::outline::board_outline_with(design, Some(model), false);
            if outline.valid && !outline.polys.is_empty() {
                return Region::Complex(outline);
            }
        }
        Region::Plain(polygon)
    }

    /// Strictly inside the board: a point on the edge is not (for the polygon, the long-standing half-open test of `point_in_polygon`).
    fn inside(&self, p: Point) -> bool {
        match self {
            Region::Plain(poly) => point_in_polygon(p, poly),
            Region::Complex(outline) => outline.contains_strictly(p),
        }
    }

    /// Inside the board or on its edge.
    fn inside_or_on(&self, p: Point) -> bool {
        match self {
            Region::Plain(poly) => point_in_polygon(p, poly) || on_boundary(p, poly),
            Region::Complex(outline) => outline.contains(p),
        }
    }
}

fn seg_point_dist(a: Point, b: Point, p: Point) -> f64 {
    let (ax, ay, bx, by, px, py) = (a.x.as_f64(), a.y.as_f64(), b.x.as_f64(), b.y.as_f64(), p.x.as_f64(), p.y.as_f64());
    let (dx, dy) = (bx - ax, by - ay);
    let len2 = dx * dx + dy * dy;
    let t = if len2 == 0.0 { 0.0 } else { (((px - ax) * dx + (py - ay) * dy) / len2).clamp(0.0, 1.0) };
    let (cx, cy) = (ax + t * dx, ay + t * dy);
    ((px - cx).powi(2) + (py - cy).powi(2)).sqrt()
}

fn orient(a: Point, b: Point, c: Point) -> i128 {
    (b.x - a.x).area(c.y - a.y) - (b.y - a.y).area(c.x - a.x)
}

fn segments_intersect(a: Point, b: Point, c: Point, d: Point) -> bool {
    let o1 = orient(a, b, c).signum();
    let o2 = orient(a, b, d).signum();
    let o3 = orient(c, d, a).signum();
    let o4 = orient(c, d, b).signum();
    if o1 != o2 && o3 != o4 {
        return true;
    }
    let on = |p: Point, q: Point, r: Point| {
        orient(p, q, r) == 0 && r.x >= p.x.min(q.x) && r.x <= p.x.max(q.x) && r.y >= p.y.min(q.y) && r.y <= p.y.max(q.y)
    };
    on(a, b, c) || on(a, b, d) || on(c, d, a) || on(c, d, b)
}

fn seg_seg_dist(a: Point, b: Point, c: Point, d: Point) -> f64 {
    if segments_intersect(a, b, c, d) {
        return 0.0;
    }
    seg_point_dist(a, b, c).min(seg_point_dist(a, b, d)).min(seg_point_dist(c, d, a)).min(seg_point_dist(c, d, b))
}

/// Axis-aligned rectangle (min_x, min_y, max_x, max_y).
#[derive(Debug, Clone, Copy)]
pub struct Rect(pub Nm, pub Nm, pub Nm, pub Nm);

impl Rect {
    fn centered(c: Point, size: (Nm, Nm)) -> Self {
        Rect(c.x - size.0 / 2, c.y - size.1 / 2, c.x + size.0 / 2, c.y + size.1 / 2)
    }
    fn corners(&self) -> [Point; 4] {
        [Point { x: self.0, y: self.1 }, Point { x: self.2, y: self.1 }, Point { x: self.2, y: self.3 }, Point { x: self.0, y: self.3 }]
    }
    fn contains(&self, p: Point) -> bool {
        p.x >= self.0 && p.x <= self.2 && p.y >= self.1 && p.y <= self.3
    }
    fn gap(&self, o: &Rect) -> f64 {
        let dx = ((self.0 - o.2).max(o.0 - self.2).max(Nm::ZERO)).as_f64();
        let dy = ((self.1 - o.3).max(o.1 - self.3).max(Nm::ZERO)).as_f64();
        (dx * dx + dy * dy).sqrt()
    }
}

fn seg_rect_dist(a: Point, b: Point, r: &Rect) -> f64 {
    if r.contains(a) || r.contains(b) {
        return 0.0;
    }
    let c = r.corners();
    let mut best = f64::MAX;
    for i in 0..4 {
        best = best.min(seg_seg_dist(a, b, c[i], c[(i + 1) % 4]));
    }
    best
}

// ------------------------------------------------------------ lint adapters
//
// `eda-lint`'s findings come back as the `CheckResult` shape this module has
// always returned, so nothing downstream (the repair loop, the build
// placer's per-step gate loop, existing tests) has to change. The gates
// KiCad owns (courtyard overlap, copper-to-edge clearance) are in
// `crate::kicad`, answered by kicad-cli.

/// One [`eda_lint::Finding`] as the `CheckResult` this module has always
/// produced for `check_name`. `location` joins every referenced item's id
/// (this module's own "A/B" pair convention); a lint finding is always a
/// hard `Fail`, like every gate here. `fix`, when present, becomes
/// `detail.suggest` -- the field `eda::print_checks` reads back out -- plus
/// the mover/toward/distance a repair pass acts on.
fn from_lint(f: &eda_lint::Finding, check_name: &str) -> CheckResult {
    let location = f.items.iter().map(|it| it.id.as_str()).collect::<Vec<_>>().join("/");
    let mut cr = CheckResult { check: check_name.to_string(), status: eda_model::CheckStatus::Fail, location: Some(location), hint: Some(f.description.clone()), detail: None };
    if let Some(fix) = &f.fix {
        cr = cr.with_detail(serde_json::json!({
            "mover": fix.mover, "toward": fix.toward, "distance_to_close_nm": fix.distance_to_close_nm,
            "suggest": fix.suggested_command,
        }));
    }
    cr
}

/// The lint findings named `key`, translated to `check_name`, with a single
/// `CheckResult::pass(check_name)` appended when there are none.
fn lint_check(findings: &[eda_lint::Finding], key: &str, check_name: &str, out: &mut Vec<CheckResult>) {
    let mut any = false;
    for f in findings.iter().filter(|f| f.check == key) {
        any = true;
        out.push(from_lint(f, check_name));
    }
    if !any {
        out.push(CheckResult::pass(check_name));
    }
}

// ------------------------------------------------------------- placement

/// Placement gate: every model part placed exactly once, every placed part
/// has real footprint geometry, courtyards inside the outline and not
/// overlapping (per side), proximity rules honoured.
pub fn check_placement(design: &Design, model: &ConstraintModel) -> Vec<CheckResult> {
    let mut out = Vec::new();
    let Some(pl) = design.placement.as_ref() else {
        out.push(CheckResult::fail("placement_present", "design", "design has no placement section"));
        return out;
    };
    if pl.outline.len() < 3 {
        out.push(CheckResult::fail("placement_outline", "design.placement.outline", "outline needs at least 3 points"));
        return out;
    }
    out.extend(outline_malformed(design, model));

    // Coverage.
    let mut seen: HashMap<&str, usize> = HashMap::new();
    for fp in &pl.footprints {
        *seen.entry(fp.id.as_str()).or_default() += 1;
    }
    let mut coverage_ok = true;
    for part in &model.parts {
        match seen.get(part.reference.as_str()) {
            None => {
                coverage_ok = false;
                out.push(CheckResult::fail("placement_coverage", &part.reference, "part is not placed"));
            }
            Some(n) if *n > 1 => {
                coverage_ok = false;
                out.push(CheckResult::fail("placement_coverage", &part.reference, format!("part placed {n} times")));
            }
            _ => {}
        }
    }
    for fp in &pl.footprints {
        if model.part(&fp.id).is_none() {
            coverage_ok = false;
            out.push(CheckResult::fail("placement_coverage", &fp.id, "placed footprint has no part in the model"));
        }
    }
    if coverage_ok {
        out.push(CheckResult::pass("placement_coverage"));
    }

    // Courtyards.
    let mut courtyards: BTreeMap<String, (Rect, Side)> = BTreeMap::new();
    let mut fp_ok = true;
    for fp in &pl.footprints {
        let Some(part) = model.part(&fp.id) else { continue };
        match placed_courtyard(model, part, fp) {
            Some((x0, y0, x1, y1)) => {
                courtyards.insert(fp.id.clone(), (Rect(x0, y0, x1, y1), fp.side));
            }
            None => {
                fp_ok = false;
                out.push(CheckResult::fail(
                    "placement_footprint",
                    &fp.id,
                    format!("no footprint geometry (footprint={:?}, package={:?})", part.footprint, part.package),
                ));
            }
        }
    }
    if fp_ok {
        out.push(CheckResult::pass("placement_footprint"));
    }

    let mut inside_ok = true;
    let region = Region::of(design, model, &pl.outline);
    for (id, (r, _)) in &courtyards {
        if !r.corners().iter().all(|c| region.inside(*c)) {
            inside_ok = false;
            out.push(CheckResult::fail("placement_within_outline", id, "courtyard extends outside the board outline"));
        }
    }
    if inside_ok {
        out.push(CheckResult::pass("placement_within_outline"));
    }

    // Refdes labels over neighbouring courtyards and the proximity rules are
    // `eda-lint`'s. Courtyard overlap and pad-to-edge clearance are KiCad's
    // (`crate::kicad`): they need a kicad-cli run, which does not belong in
    // a gate the placer runs on every step.
    let lint = eda_lint::placement::check(design, model);
    lint_check(&lint, "placement_refdes_clear", "placement_refdes_clear", &mut out);
    lint_check(&lint, "placement_proximity", "placement_proximity", &mut out);

    // Separation: the repulsive mirror. Thermal, noise coupling and
    // high-voltage clearance all want parts *apart*, and the failure
    // carries the rule's stated reason because a separation rule is
    // usually a judgement call rather than a datasheet number.
    let mut sep_ok = true;
    for rule in &model.placement_rules {
        if let PlacementRule::Separation { a, b, min_mm, reason } = rule {
            if let (Some((ra, _)), Some((rb, _))) = (courtyards.get(a), courtyards.get(b)) {
                let d = ra.gap(rb) / 1e6;
                if d < *min_mm {
                    sep_ok = false;
                    let under = *min_mm - d;
                    out.push(
                        CheckResult::fail("placement_separation", format!("{a}/{b}"), format!("{d:.2} mm apart, rule wants at least {min_mm} mm"))
                            .with_detail(serde_json::json!({
                                "pair": [a, b], "gap_mm": (d * 100.0).round() / 100.0, "min_mm": min_mm,
                                "under_mm": (under * 100.0).round() / 100.0, "reason": reason,
                                "suggest": "the placer pulls these together to shorten wire; give one of them somewhere else to be, or relax min_mm if the separation was a guess",
                            })),
                    );
                }
            }
        }
    }
    if sep_ok {
        out.push(CheckResult::pass("placement_separation"));
    }
    out.extend(placement_region(design, model));
    // Locality: connectors on the edge, board used, decoupling close, nets
    // compact, no crossed stubs. One gate, so no caller can forget them.
    out.extend(locality_with(design, model, &lint));
    out
}

/// A placement built under a floorplan must respect it. The plan gave each
/// module a rectangle; a part that has drifted out of its block means the
/// placement and the floorplan disagree, and shipping either one alone is
/// not an answer. A part the floorplan left free is not judged here --
/// the plan never claimed to know where it goes.
///
/// A design with no recorded modules is not floorplanned and this gate has
/// nothing to say about it.
pub fn placement_region(design: &Design, model: &ConstraintModel) -> Vec<CheckResult> {
    let Some(pl) = design.placement.as_ref() else { return Vec::new() };
    if pl.modules.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut ok = true;
    for m in &pl.modules {
        for id in &m.refs {
            let Some(fp) = pl.footprints.iter().find(|f| &f.id == id) else {
                out.push(CheckResult::fail("placement_region", format!("{}/{id}", m.name), "the floorplan assigns this part to a module but the placement does not contain it"));
                ok = false;
                continue;
            };
            let Some(part) = model.part(id) else { continue };
            let Some(c) = placed_courtyard(model, part, fp) else { continue };
            let outx = ((m.rect.0 - c.0).max(Nm::ZERO) + (c.2 - m.rect.2).max(Nm::ZERO)).mm();
            let outy = ((m.rect.1 - c.1).max(Nm::ZERO) + (c.3 - m.rect.3).max(Nm::ZERO)).mm();
            if outx > 0.0 || outy > 0.0 {
                ok = false;
                out.push(
                    CheckResult::fail(
                        "placement_region",
                        format!("{}/{id}", m.name),
                        format!("courtyard escapes its module region by {outx:.2} mm in x, {outy:.2} mm in y"),
                    )
                    .with_detail(serde_json::json!({
                        "module": m.name, "part": id, "rect_nm": [m.rect.0, m.rect.1, m.rect.2, m.rect.3],
                        "courtyard_nm": [c.0, c.1, c.2, c.3],
                        "out_x_mm": (outx * 100.0).round() / 100.0, "out_y_mm": (outy * 100.0).round() / 100.0,
                        "suggest": "far miss: the block is too small for its parts or too tightly boxed by its neighbours. Re-run the floorplan under another seed, or raise floorplan fill headroom",
                    })),
                );
            }
        }
    }
    if ok {
        out.push(CheckResult::pass("placement_region"));
    }
    out
}

/// Placement quality gate: catches layouts that pass the hard geometric
/// checks but are locally bad in ways that should still fail the run.
///
/// * `placement_isolation` — a part whose *only* connection to the rest of
///   the board is a single point-to-point (2-pin) net must sit reasonably
///   close to that one neighbour; parked far across the board is a
///   regression even though it is legal.
/// * `placement_edge_connector` — a part flagged in `model` as an edge
///   connector (its reference or value contains "connector"/"conn" and it
///   has a through-hole pad, i.e. headers/jacks meant for cable access)
///   must have at least one courtyard edge on the board outline's bounding
///   box, not stranded in the interior.
pub fn check_placement_locality(design: &Design, model: &ConstraintModel) -> Vec<CheckResult> {
    locality_with(design, model, &eda_lint::placement::check(design, model))
}

/// [`check_placement_locality`] over lint findings the caller already has.
fn locality_with(design: &Design, model: &ConstraintModel, lint: &[eda_lint::Finding]) -> Vec<CheckResult> {
    let mut out = Vec::new();
    let Some(pl) = design.placement.as_ref() else {
        out.push(CheckResult::fail("placement_isolation", "design", "design has no placement section"));
        return out;
    };
    if pl.outline.len() < 3 {
        // Not a silent skip. Every distance in this gate is scaled by the
        // board diagonal, and an absent outline made that diagonal zero --
        // so the gate returned no checks at all: no pass, no fail, just a
        // hole where a reward signal should be.
        out.push(CheckResult::fail(
            "placement_outline",
            "design.placement.outline",
            "outline needs at least 3 points; every locality check here is measured against the board diagonal",
        ));
        return out;
    }
    let mut courtyards: BTreeMap<String, Rect> = BTreeMap::new();
    for fp in &pl.footprints {
        let Some(part) = model.part(&fp.id) else { continue };
        if let Some((x0, y0, x1, y1)) = placed_courtyard(model, part, fp) {
            courtyards.insert(fp.id.clone(), Rect(x0, y0, x1, y1));
        }
    }
    let bb = (
        pl.outline.iter().map(|p| p.x).min().unwrap_or(Nm::ZERO),
        pl.outline.iter().map(|p| p.y).min().unwrap_or(Nm::ZERO),
        pl.outline.iter().map(|p| p.x).max().unwrap_or(Nm::ZERO),
        pl.outline.iter().map(|p| p.y).max().unwrap_or(Nm::ZERO),
    );
    let board_diag = ((bb.2 - bb.0).as_f64().powi(2) + (bb.3 - bb.1).as_f64().powi(2)).sqrt();
    // Allow a generous multiple of the two courtyards' own extents before
    // calling a point-to-point net "far apart" — small parts on a huge
    // board can legitimately sit a good fraction of the diagonal apart, but
    // never further than the whole diagonal.
    let threshold = (board_diag * 0.75).max(20_000_000.0);

    let mut isolation_ok = true;
    for net in &model.nets {
        if net.pins.len() != 2 {
            continue;
        }
        let refs: Vec<&str> = net.pins.iter().filter_map(|p| p.split_once('.').map(|(r, _)| r)).collect();
        if refs.len() != 2 || refs[0] == refs[1] {
            continue;
        }
        let (Some(ra), Some(rb)) = (courtyards.get(refs[0]), courtyards.get(refs[1])) else { continue };
        let d = ra.gap(rb);
        if d > threshold {
            isolation_ok = false;
            out.push(CheckResult::fail(
                "placement_isolation",
                format!("{}/{}", refs[0], refs[1]),
                format!("only connection is net {:?}, but courtyards are {:.2} mm apart (board diagonal {:.2} mm)", net.name, d / 1e6, board_diag / 1e6),
            ));
        }
    }
    if isolation_ok {
        out.push(CheckResult::pass("placement_isolation"));
    }

    // Edge-connector placement, board use, decoupling distance, net
    // compactness and crossing stubs are `eda-lint`'s -- none of them looks
    // at copper, so they cost nothing on a routed design.
    let _ = (&courtyards, bb); // still built above for `placement_isolation`
    lint_check(lint, "placement_edge_connector", "placement_edge_connector", &mut out);
    lint_check(lint, "placement_board_use", "placement_board_use", &mut out);
    lint_check(lint, "placement_decoupling", "placement_decoupling", &mut out);
    lint_check(lint, "placement_net_compactness", "placement_net_compactness", &mut out);
    lint_check(lint, "placement_stub_crossings", "placement_stub_crossings", &mut out);
    out
}

pub use eda_lint::placement::{
    BOARD_USE_MAX_IMBALANCE, BOARD_USE_MIN_DENSITY_FRACTION, BOARD_USE_MIN_SPAN, DECOUPLING_MAX_GAP_NM, EDGE_CONNECTOR_MAX_GAP_NM,
    NET_COMPACTNESS_FLOOR_NM, NET_COMPACTNESS_MAX_MEMBERS, NET_COMPACTNESS_MAX_RATIO, STUB_CROSSING_MAX_RATIO,
};

/// See [`eda_model::is_free_two_pin`].
pub fn is_free_two_pin(part: &eda_model::Part) -> bool {
    eda_model::is_free_two_pin(part)
}

/// See [`eda_model::footprint::is_edge_connector`].
pub fn is_edge_connector(part: &eda_model::Part) -> bool {
    eda_model::footprint::is_edge_connector(part)
}

/// See [`eda_model::footprint::edge_connector_gap`].
pub fn edge_connector_gap(r: Rect, bb: (Nm, Nm, Nm, Nm)) -> Nm {
    eda_model::footprint::edge_connector_gap((r.0, r.1, r.2, r.3), bb)
}

/// See [`eda_model::decoupling_pairs`].
pub fn decoupling_pairs(model: &ConstraintModel) -> Vec<(String, String)> {
    eda_model::decoupling_pairs(model)
}

// --------------------------------------------------------------- routing

#[derive(Debug, Clone)]
struct PadItem {
    refpin: String,
    net: String,
    /// The axis-aligned bounding rectangle: what the workmanship gates that
    /// reason about a pad's footprint on the board (threading between pads,
    /// a label over a pad) still measure.
    rect: Rect,
    /// Shape-aware geometry for connectivity (KiCad semantics: the track
    /// end must lie in the pad copper).
    geom: eda_model::footprint::PlacedPad,
    /// The pad's exact copper outline, at its real rotation
    /// (`eda_drc::board::placed_pad_copper`, the shape the router collides
    /// and the DRC board is built from): what `routing_clearance` and
    /// `routing_via_in_pad` measure.
    copper: Shape,
    layers: Vec<String>,
    /// `UNCONNECTED_LAYER_MODE` of the pad this is a piece of (see [`apply_unconnected_layers`]).
    unconnected: eda_model::padstack::UnconnectedLayers,
    /// `PAD::IsFreePad` ([`eda_drc::board::free_pads`]): the first net whose track touches it is its net for `routing_clearance`.
    free: bool,
}

/// A padstack pad is one `PadItem` for each group of layers that shares a shape (`PADSTACK::ForEachUniqueLayer`), all with the pad's `refpin`: the connectivity
/// gate joins them, the clearance gate measures each on its own layers.
fn pad_pieces_by_layer(model: &ConstraintModel, fp: &FootprintInstance, source: &Option<eda_model::Pad>, g: eda_model::footprint::PlacedPad, copper: Shape, layers: Vec<String>) -> Vec<(eda_model::footprint::PlacedPad, Shape, Rect, Vec<String>)> {
    if let Some(pad) = source.as_ref().filter(|p| p.has_stack()) {
        return pad
            .shape_groups(fp.side, &model.board.layers)
            .into_iter()
            .map(|group| {
                let view = group.shape.lay_on(pad);
                let geom = eda_model::footprint::placed_pad_of(fp, &view);
                let shape = eda_drc::board::placed_pad_copper(fp, &view);
                let rect = Rect::centered(geom.center, geom.size);
                (geom, shape, rect, group.layers)
            })
            .collect();
    }
    let rect = Rect::centered(g.center, g.size);
    vec![(g, copper, rect, layers)]
}

/// `PAD::FlashLayer` for the plated through-hole pads that remove the copper of the layers nothing connects to (the Remove Unused Pads dialog,
/// `remove_unused_layers`): a layer where the pad's own settings do not decide keeps its copper when a track of the pad's net ends in it there or a via of its net
/// is at it (`CONNECTIVITY_DATA::IsConnectedOnLayer`), and has none otherwise, so a foreign track passing over the hole's place on such a layer is no conflict.
fn apply_unconnected_layers(pads: &mut [PadItem], rt: &eda_model::ir::RoutingSection, board_layers: &[String]) {
    use eda_model::padstack::UnconnectedLayers;
    let (Some(first), Some(last)) = (board_layers.first(), board_layers.last()) else { return };
    let index = |name: &str| board_layers.iter().position(|l| l == name);
    for i in 0..pads.len() {
        if pads[i].unconnected == UnconnectedLayers::KeepAll || !pads[i].geom.through_hole {
            continue;
        }
        let keep: Vec<String> = pads[i]
            .layers
            .iter()
            .filter(|layer| {
                let outer = *layer == first || *layer == last;
                match pads[i].unconnected {
                    UnconnectedLayers::KeepAll => true,
                    UnconnectedLayers::StartEndOnly => outer,
                    UnconnectedLayers::RemoveExceptStartAndEnd if outer => true,
                    _ => {
                        let p = &pads[i];
                        let on_track = rt.tracks.iter().any(|t| t.net == p.net && t.layer == **layer && t.pts.iter().any(|pt| p.geom.contains(*pt)));
                        let on_via = rt.vias.iter().any(|v| {
                            let (a, b) = (index(&v.from_layer), index(&v.to_layer));
                            let l = index(layer);
                            v.net == p.net && match (a, b, l) {
                                (Some(a), Some(b), Some(l)) => l >= a.min(b) && l <= a.max(b),
                                _ => true,
                            } && p.rect.gap(&Rect::centered(v.at, (v.diameter, v.diameter))) <= 0.0
                        });
                        on_track || on_via
                    }
                }
            })
            .cloned()
            .collect();
        pads[i].layers = keep;
    }
}

/// Distance from a segment's centreline to the pad's copper (0 = touches).
fn seg_pad_dist(a: Point, b: Point, pad: &PadItem) -> f64 {
    let g = &pad.geom;
    let center = g.center;
    if g.is_round() {
        let rmin = (g.size.0.min(g.size.1) / 2).as_f64();
        (seg_point_dist(a, b, center) - rmin).max(0.0)
    } else {
        let r = g.corner_radius();
        let inset = Rect(
            Nm::kiround(center.x.as_f64() - g.size.0.as_f64() / 2.0 + r),
            Nm::kiround(center.y.as_f64() - g.size.1.as_f64() / 2.0 + r),
            Nm::kiround(center.x.as_f64() + g.size.0.as_f64() / 2.0 - r),
            Nm::kiround(center.y.as_f64() + g.size.1.as_f64() / 2.0 - r),
        );
        (seg_rect_dist(a, b, &inset) - r).max(0.0)
    }
}

/// The footprint pad each of `placed` -- `placed_pads`' output, sorted by pad number (a stable sort) -- was made from, in the same order.
/// `None` for one that cannot be matched back, which does not happen for a footprint `placed_pads` itself resolved.
fn pad_sources(model: &ConstraintModel, part: &eda_model::Part, fp: &FootprintInstance, placed: &[eda_model::footprint::PlacedPad]) -> Vec<Option<eda_model::Pad>> {
    let Some(footprint) = model.footprint_of(part) else { return vec![None; placed.len()] };
    let mut order: Vec<usize> = (0..footprint.pads.len()).collect();
    order.sort_by(|&a, &b| footprint.pads[a].number.cmp(&footprint.pads[b].number));
    placed
        .iter()
        .enumerate()
        .map(|(i, g)| order.get(i).map(|&k| &footprint.pads[k]).filter(|p| p.number == g.number && eda_model::footprint::to_board(fp, p.at) == g.center).cloned())
        .collect()
}

struct Uf(Vec<usize>);
impl Uf {
    fn new(n: usize) -> Self {
        Uf((0..n).collect())
    }
    fn find(&mut self, x: usize) -> usize {
        if self.0[x] != x {
            let r = self.find(self.0[x]);
            self.0[x] = r;
        }
        self.0[x]
    }
    fn union(&mut self, a: usize, b: usize) {
        let (ra, rb) = (self.find(a), self.find(b));
        if ra != rb {
            self.0[ra] = rb;
        }
    }
}

/// Routing gate: connectivity per net, copper clearance between different
/// nets (tracks, vias, pads — exact edge-to-edge), outline containment,
/// minimum track width, plus an informational off-grid warning.
pub fn check_routing(design: &Design, model: &ConstraintModel) -> Vec<CheckResult> {
    let rules = &model.board;
    let mut out = Vec::new();
    let (Some(pl), Some(rt)) = (design.placement.as_ref(), design.routing.as_ref()) else {
        out.push(CheckResult::fail("routing_present", "design", "design needs both placement and routing sections"));
        return out;
    };
    // A board with no stackup is not a two-layer board, and guessing one
    // here put every SMD pad on an invented layer -- after which the
    // clearance gate compares copper that shares a name with nothing.
    if rules.layers.is_empty() {
        out.push(CheckResult::fail(
            "routing_stackup",
            "board.layers",
            "board declares no copper layers; there is no such thing as a default stackup",
        ));
        return out;
    }
    let outer_top = rules.layers[0].clone();
    let outer_bot = rules.layers[rules.layers.len() - 1].clone();

    // Pads.
    let mut pads: Vec<PadItem> = Vec::new();
    let mut fp_ok = true;
    let free_pads = eda_drc::board::free_pads(design, model);
    let lone_nets = eda_engine::nets::unconnected_pad_nets(design, model);
    let pin_net: std::collections::HashMap<String, String> = model.nets.iter().flat_map(|n| n.pins.iter().map(move |p| (p.clone(), n.name.clone()))).collect();
    for fp in &pl.footprints {
        let Some(part) = model.part(&fp.id) else { continue };
        let Some(geoms) = placed_pads(model, part, fp) else {
            fp_ok = false;
            out.push(CheckResult::fail("routing_footprint", &fp.id, "no footprint geometry"));
            continue;
        };
        let sources = pad_sources(model, part, fp, &geoms);
        let mut seen: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
        for (g, source) in geoms.into_iter().zip(sources) {
            let refpin = format!("{}.{}", fp.id, g.number);
            let nth = {
                let n = seen.entry(g.number.clone()).or_insert(0);
                *n += 1;
                *n
            };
            // the net the board file gives the pad (`eda_engine::nets::written_pad_net`): its pin's, else the `unconnected-(..)` net of a lone or
            // no-connect pin (a later pad of a no-connect pin `<name>_1`), which a route started on the pad takes (the router's `syncPad`)
            let net = eda_engine::nets::written_pad_net(|k| pin_net.get(k).map(String::as_str), &lone_nets, &fp.id, &g.number, nth)
                .map(str::to_string)
                .unwrap_or_else(|| format!("__unassigned__{refpin}"));
            let rect = Rect::centered(g.center, g.size);
            // The footprint's own pad, to take the exact outline and the copper side from. Without it
            // (it cannot be missing: `placed_pads` is built from the same list) the bounding rectangle
            // stands in, which can only read the pad closer than it is.
            let (copper, on_back) = match &source {
                Some(pad) => (eda_drc::board::placed_pad_copper(fp, pad), pad.on_back(fp.side)),
                None => (Shape::Rect { x0: rect.0, y0: rect.1, x1: rect.2, y1: rect.3 }, fp.side != Side::Top),
            };
            let layers = if g.through_hole {
                rules.layers.clone()
            } else {
                vec![if on_back { outer_bot.clone() } else { outer_top.clone() }]
            };
            let unconnected = source.as_ref().map(|p| p.ext.stack.unconnected).unwrap_or_default();
            for (geom, copper, rect, layers) in pad_pieces_by_layer(model, fp, &source, g, copper, layers) {
                pads.push(PadItem { refpin: refpin.clone(), net: net.clone(), rect, geom, copper, layers, unconnected, free: free_pads.contains(&refpin) });
            }
        }
    }
    if fp_ok {
        out.push(CheckResult::pass("routing_footprint"));
    }
    apply_unconnected_layers(&mut pads, rt, &rules.layers);

    // Track width against the net class is `eda-lint`'s (below); outline
    // containment has no KiCad equivalent and stays exactly as it was.
    let mut outline_ok = true;
    let region = Region::of(design, model, &pl.outline);
    for (i, t) in rt.tracks.iter().enumerate() {
        for p in &t.pts {
            if !region.inside_or_on(*p) {
                outline_ok = false;
                out.push(CheckResult::fail("routing_within_outline", format!("{}#{i}", t.net), format!("track point ({},{}) outside outline", p.x, p.y)));
            }
        }
    }
    for v in &rt.vias {
        if !region.inside(v.at) {
            outline_ok = false;
            out.push(CheckResult::fail("routing_within_outline", &v.net, format!("via ({},{}) outside outline", v.at.x, v.at.y)));
        }
    }
    if outline_ok {
        out.push(CheckResult::pass("routing_within_outline"));
    }

    let lint = eda_lint::routing::check(design, model);
    lint_check(&lint, "routing_track_width", "routing_track_width", &mut out);

    // Connectivity: nodes = pads, track vertices, vias.
    check_connectivity(rt, &pads, model, rules.track_width, &mut out);

    // Clearance: this module's own flat copper-to-copper check against
    // `rules.clearance` -- the same model `crates/freeroute` routes by, so
    // the router and this gate can only disagree by a bug, which is what
    // `eda::route_checked` exists to catch. KiCad's own `clearance` and
    // `hole_clearance` (the latter stricter: a hole needs more room than a
    // plain copper gap) are kicad-cli's, in the DRC dialog.
    check_clearance(rt, &pads, rules.clearance, &mut out);

    // Workmanship: things a human reviewer sends back even when DRC is
    // clean (pass-through pads, via-in-pad, threading between SMD pads,
    // copper under a refdes label).
    check_workmanship(design, model, rt, &pads, &outer_top, &outer_bot, &mut out);

    out
}

/// Label box of a refdes as the routing judge renders it (centred above
/// the courtyard, sans-serif at `fs`): the box a track must stay out of
/// for the label to remain readable. Mirrors `eda_judge::render_board_svg`.
pub fn refdes_box(model: &ConstraintModel, pl: &eda_model::ir::PlacementSection, fp: &eda_model::ir::FootprintInstance) -> Option<(Rect, Side)> {
    let part = model.part(&fp.id)?;
    let (x0, y0, x1, y1) = eda_model::footprint::placed_refdes_box(model, &pl.outline, part, fp)?;
    Some((Rect(x0, y0, x1, y1), fp.side))
}

/// Exact-geometry workmanship gates over routed copper. Every one has a
/// hard numeric threshold of zero: a single instance is what a reviewer
/// sends back.
///
/// - `routing_pass_through_pad`: a track segment whose centreline crosses
///   a pad of its own net without the polyline starting or ending inside
///   that pad (the pad is a stepping stone, not a terminal). Other-net
///   pads are already caught by `routing_clearance`.
/// - `routing_via_in_pad`: a via whose copper overlaps any pad on a layer
///   the pad exists on. Via-in-pad needs filled/capped vias; a plain
///   two-layer board wicks solder down the barrel.
/// - `routing_between_smd_pads`: a track that properly crosses the line
///   joining two fine-pitch SMD pads of one footprint (closer than
///   `eda_model::footprint::FINE_PITCH_NM` centre to centre, the router's
///   own pad-gap keep-outs) whose copper gap is under
///   `BETWEEN_PADS_MAX_GAP` — i.e. threads between two IC pins. Coarser
///   pads (a passive's, a SOIC's) are the clearance rules' business, as in
///   KiCad. Through-hole pin rows are exempt: routing between header pins
///   is standard practice.
/// - `routing_over_refdes`: a track on a part's own side crossing the
///   refdes label box the judge renders above the courtyard. A warning,
///   not a failure: silkscreen over a track is no fault in KiCad (its
///   `silk_over_copper` is silk over exposed copper, kicad-cli's), and the
///   router no longer keeps tracks out of labels, as KiCad's Specctra
///   export writes no keep-out for text.
fn check_workmanship(
    design: &Design,
    model: &ConstraintModel,
    rt: &eda_model::ir::RoutingSection,
    pads: &[PadItem],
    outer_top: &str,
    outer_bot: &str,
    out: &mut Vec<CheckResult>,
) {
    const BETWEEN_PADS_MAX_GAP: Nm = Nm::new(2_000_000);
    if design.placement.is_none() {
        return;
    }
    // Pass-through pads.
    let mut n_pass = 0usize;
    for (i, t) in rt.tracks.iter().enumerate() {
        if t.pts.len() < 2 {
            continue;
        }
        let (first, last) = (t.pts[0], t.pts[t.pts.len() - 1]);
        for p in pads {
            if p.net != t.net || !p.layers.contains(&t.layer) {
                continue;
            }
            if p.geom.contains(first) || p.geom.contains(last) {
                continue;
            }
            let crosses = t.pts.windows(2).any(|w| seg_pad_dist(w[0], w[1], p) == 0.0);
            if crosses {
                if std::env::var_os("EDA_ROUTE_DEBUG").is_some() {
                    eprintln!("gate: pass-through {}#{i} pts {:?} through pad {} at {:?} size {:?}", t.net, t.pts, p.refpin, p.geom.center, p.geom.size);
                }
                n_pass += 1;
                out.push(CheckResult::fail("routing_pass_through_pad", format!("{}#{i}/{}", t.net, p.refpin), "track runs through a pad of its own net without terminating on it (max 0)"));
            }
        }
    }
    if n_pass == 0 {
        out.push(CheckResult::pass("routing_pass_through_pad"));
    }

    // Via in pad: the via's copper touching or overlapping the pad's exact outline (not its bounding rectangle, which
    // reads a round or rounded pad as bigger than it is).
    let mut n_vip = 0usize;
    for (vi, v) in rt.vias.iter().enumerate() {
        let via = Shape::Circle { c: v.at, r: v.diameter / 2 };
        let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for p in pads {
            // One finding for a pad, whatever number of layer groups of its padstack the via is over.
            if via.gap_to(&p.copper) <= 0.0 && seen.insert(p.refpin.as_str()) {
                n_vip += 1;
                out.push(CheckResult::fail("routing_via_in_pad", format!("via:{}#{vi}/{}", v.net, p.refpin), "via copper overlaps the pad (max 0)"));
            }
        }
    }
    if n_vip == 0 {
        out.push(CheckResult::pass("routing_via_in_pad"));
    }

    // Between SMD pads of one footprint.
    let mut n_between = 0usize;
    let mut by_fp: BTreeMap<&str, Vec<&PadItem>> = BTreeMap::new();
    for p in pads {
        if p.geom.through_hole {
            continue;
        }
        let r = p.refpin.rsplit_once('.').map(|(r, _)| r).unwrap_or(&p.refpin);
        by_fp.entry(r).or_default().push(p);
    }
    for (_, fpads) in &by_fp {
        for i in 0..fpads.len() {
            for j in i + 1..fpads.len() {
                let (a, b) = (fpads[i], fpads[j]);
                if Nm::new(a.rect.gap(&b.rect) as i64) > BETWEEN_PADS_MAX_GAP || !eda_model::footprint::fine_pitch(a.geom.center, b.geom.center) {
                    continue;
                }
                // Adjacent pairs only: pins 1 and 3 of a row have pin 2
                // between them, and that is a pad, not a gap.
                let via_other = fpads.iter().enumerate().any(|(k, o)| k != i && k != j && seg_rect_dist(a.geom.center, b.geom.center, &o.rect) == 0.0);
                if via_other {
                    continue;
                }
                let layer = &a.layers[0];
                for (ti, t) in rt.tracks.iter().enumerate() {
                    if &t.layer != layer {
                        continue;
                    }
                    // A track on either pad's own net is that pad's
                    // connection, and it may leave along the pad edge that
                    // faces its neighbour (L3 seed 1: I2C_SCL exiting U3.3
                    // westward grazed the U3.2-U3.3 gap line at the pad
                    // boundary). Threading is a *foreign* net's business.
                    if t.net == a.net || t.net == b.net {
                        continue;
                    }
                    let hit = t.pts.windows(2).any(|w| {
                        let o1 = orient(a.geom.center, b.geom.center, w[0]).signum();
                        let o2 = orient(a.geom.center, b.geom.center, w[1]).signum();
                        let o3 = orient(w[0], w[1], a.geom.center).signum();
                        let o4 = orient(w[0], w[1], b.geom.center).signum();
                        // Proper crossing of the centre-centre line, at a
                        // point outside both pads' copper.
                        if !(o1 != o2 && o1 != 0 && o2 != 0 && o3 != o4) {
                            return false;
                        }
                        let x = seg_seg_cross(a.geom.center, b.geom.center, w[0], w[1]);
                        !(a.geom.contains(x) || b.geom.contains(x))
                    });
                    if hit {
                        n_between += 1;
                        out.push(CheckResult::fail("routing_between_smd_pads", format!("{}#{ti}/{}-{}", t.net, a.refpin, b.refpin), "track threads the gap between two SMD pads of one footprint (max 0)"));
                    }
                }
            }
        }
    }
    if n_between == 0 {
        out.push(CheckResult::pass("routing_between_smd_pads"));
    }

    // Copper-to-board-edge clearance is KiCad's (`crate::kicad`:
    // `routing_edge_clearance`).

    // Refdes label boxes: this gate's own box (`refdes_box`), the label the
    // judge renders above the courtyard -- a workmanship check on what a
    // reviewer sees. KiCad's silk checks (`silk_over_copper`, `silk_overlap`)
    // are kicad-cli's, in the DRC dialog.
    let pl = design.placement.as_ref().expect("checked at function entry");
    let mut n_refdes = 0usize;
    for fp in &pl.footprints {
        let Some((bx, side)) = refdes_box(model, pl, fp) else { continue };
        let layer = if side == Side::Top { outer_top } else { outer_bot };
        for (ti, t) in rt.tracks.iter().enumerate() {
            if t.layer != layer {
                continue;
            }
            let half = (t.width / 2).as_f64();
            if t.pts.windows(2).any(|w| seg_rect_dist(w[0], w[1], &bx) - half < 0.0) {
                n_refdes += 1;
                out.push(CheckResult { status: eda_model::CheckStatus::Warn, ..CheckResult::fail("routing_over_refdes", format!("{}#{ti}/{}", t.net, fp.id), "track runs under the refdes label") });
            }
        }
        for (vi, v) in rt.vias.iter().enumerate() {
            if bx.gap(&Rect::centered(v.at, (Nm::ZERO, Nm::ZERO))) - (v.diameter / 2).as_f64() < 0.0 {
                n_refdes += 1;
                out.push(CheckResult { status: eda_model::CheckStatus::Warn, ..CheckResult::fail("routing_over_refdes", format!("via:{}#{vi}/{}", v.net, fp.id), "via sits under the refdes label") });
            }
        }
    }
    if n_refdes == 0 {
        out.push(CheckResult::pass("routing_over_refdes"));
    }
}

/// Intersection point of two properly crossing segments (rounded to µm).
fn seg_seg_cross(a: Point, b: Point, c: Point, d: Point) -> Point {
    let (ax, ay, bx, by, cx, cy, dx, dy) = (a.x.as_f64(), a.y.as_f64(), b.x.as_f64(), b.y.as_f64(), c.x.as_f64(), c.y.as_f64(), d.x.as_f64(), d.y.as_f64());
    let den = (bx - ax) * (dy - cy) - (by - ay) * (dx - cx);
    if den == 0.0 {
        return a;
    }
    let t = ((cx - ax) * (dy - cy) - (cy - ay) * (dx - cx)) / den;
    Point { x: Nm::kiround(ax + t * (bx - ax)), y: Nm::kiround(ay + t * (by - ay)) }
}

/// Routing *quality* gate (loop-3): exact-geometry judge over track/via
/// output, independent of `check_routing`'s legality checks. Two axes:
///
/// - `routing_detour_ratio`: for a two-pin net, `total track length /
///   Manhattan airline distance between its pads`. A router with sane
///   costs never needs much more than the Manhattan airline on an open
///   board; a large ratio means the router looped, zig-zagged, or
///   took a long way around an obstacle it should have gone straight
///   past. Threshold 2.5x is generous headroom over the corpus's worst
///   observed ratio (~1.35x on `mcu_board_30plus`, a 30+ part board) while
///   still catching a genuinely bad detour.
/// - `routing_unnecessary_via`: a net's via count should never exceed its
///   pin count (a spanning tree has `pins - 1` edges, and even a single
///   edge legitimately needs one via *pair* — down to dodge an obstacle
///   on the pad's own layer, back up to land on it — so `pins` vias is
///   already generous headroom; observed on the corpus's most congested
///   board, `mcu_board_30plus`, where several two-pin nets route a
///   straight, zero-bend line except for exactly one via-pair around a
///   blocking track. More vias than that means the router is thrashing
///   layers rather than making one deliberate dodge.
pub fn check_routing_quality(design: &Design, model: &ConstraintModel) -> Vec<CheckResult> {
    const MAX_DETOUR_RATIO: f64 = 2.5;
    let mut out = Vec::new();
    let (Some(pl), Some(rt)) = (design.placement.as_ref(), design.routing.as_ref()) else {
        return out;
    };

    // Pad centre per "REF.PIN", for the airline distance.
    let mut pad_at: HashMap<String, Point> = HashMap::new();
    for fp in &pl.footprints {
        let Some(part) = model.part(&fp.id) else { continue };
        let Some(geoms) = placed_pads(model, part, fp) else { continue };
        for g in geoms {
            pad_at.insert(format!("{}.{}", fp.id, g.number), g.center);
        }
    }

    let mut detour_ok = true;
    let mut via_ok = true;
    let mut bend_ok = true;
    for net in &model.nets {
        let tracks: Vec<&Track> = rt.tracks.iter().filter(|t| t.net == net.name).collect();
        if tracks.is_empty() {
            continue;
        }
        let via_count = rt.vias.iter().filter(|v| v.net == net.name).count();
        let pin_count = net.pins.len();
        if pin_count >= 2 && via_count > pin_count {
            via_ok = false;
            out.push(CheckResult::fail(
                "routing_unnecessary_via",
                &net.name,
                format!("{via_count} via(s) on a {pin_count}-pin net; expected at most {pin_count} (one via-pair per spanning-tree edge)"),
            ));
        }

        // Bend count: interior vertices of every track polyline on the
        // net (the router already collinear-merges each polyline, so any
        // interior vertex left is a real direction change). Budget is
        // `2 + 2*pins` — generous enough for a spanning tree with a
        // couple of unavoidable doglegs per edge, but tight enough to
        // catch a router that's actually zig-zagging.
        let bend_count: usize = tracks.iter().map(|t| t.pts.len().saturating_sub(2)).sum();
        let bend_budget = 2 + 2 * pin_count;
        if bend_count > bend_budget {
            bend_ok = false;
            out.push(CheckResult::fail(
                "routing_bend_count",
                &net.name,
                format!("{bend_count} bend(s) on a {pin_count}-pin net; expected at most {bend_budget} (2 + 2*pins)"),
            ));
        }

        if pin_count != 2 {
            continue;
        }
        let (Some(&a), Some(&b)) = (pad_at.get(&net.pins[0]), pad_at.get(&net.pins[1])) else { continue };
        let airline = (a.x - b.x).abs() + (a.y - b.y).abs();
        if airline == Nm::ZERO {
            continue;
        }
        let length: Nm = tracks.iter().map(|t| polyline_len(&t.pts)).sum();
        let ratio = length.ratio(airline);
        if ratio > MAX_DETOUR_RATIO {
            detour_ok = false;
            out.push(CheckResult::fail(
                "routing_detour_ratio",
                &net.name,
                format!("track length {length} nm is {ratio:.2}x the {airline} nm airline distance (max {MAX_DETOUR_RATIO}x)"),
            ));
        }
    }
    if via_ok {
        out.push(CheckResult::pass("routing_unnecessary_via"));
    }
    if bend_ok {
        out.push(CheckResult::pass("routing_bend_count"));
    }
    if detour_ok {
        out.push(CheckResult::pass("routing_detour_ratio"));
    }
    out
}

fn polyline_len(pts: &[Point]) -> Nm {
    pts.windows(2).map(|w| (w[1].x - w[0].x).abs() + (w[1].y - w[0].y).abs()).sum()
}

fn on_boundary(p: Point, poly: &[Point]) -> bool {
    let n = poly.len();
    (0..n).any(|i| {
        let a = poly[i];
        let b = poly[(i + 1) % n];
        orient(a, b, p) == 0 && p.x >= a.x.min(b.x) && p.x <= a.x.max(b.x) && p.y >= a.y.min(b.y) && p.y <= a.y.max(b.y)
    })
}

fn check_connectivity(rt: &eda_model::ir::RoutingSection, pads: &[PadItem], model: &ConstraintModel, track_w: Nm, out: &mut Vec<CheckResult>) {
    let mut ok = true;
    for net in &model.nets {
        let net_pads: Vec<&PadItem> = pads.iter().filter(|p| p.net == net.name).collect();
        if net_pads.len() < 2 {
            continue;
        }
        let tracks: Vec<&Track> = rt.tracks.iter().filter(|t| t.net == net.name).collect();
        let vias: Vec<&Via> = rt.vias.iter().filter(|v| v.net == net.name).collect();

        // Node ids: pads 0..P, then one per (track, vertex), then vias,
        // then one per pour.
        let mut n = net_pads.len();
        let mut tv_base = Vec::with_capacity(tracks.len());
        for t in &tracks {
            tv_base.push(n);
            n += t.pts.len();
        }
        let via_base = n;
        n += vias.len();
        // ... then one node per copper pour on this net: the plane itself
        // is a conductor, and pads and vias join the net through it.
        let zone_count = rt.zones.iter().filter(|z| z.net == net.name).count();
        n += zone_count;
        let mut uf = Uf::new(n);

        // The pieces of one padstack pad (a shape for each group of layers) are one pad.
        for i in 0..net_pads.len() {
            for j in i + 1..net_pads.len() {
                if net_pads[i].refpin == net_pads[j].refpin {
                    uf.union(i, j);
                }
            }
        }

        // Track vertices chain.
        for (ti, t) in tracks.iter().enumerate() {
            for k in 1..t.pts.len() {
                uf.union(tv_base[ti] + k - 1, tv_base[ti] + k);
            }
        }
        // Vertex-vertex on the same layer at the same point; vertex-via at
        // the via point (any layer the via spans).
        let mut by_point: HashMap<(Nm, Nm), Vec<(usize, String)>> = HashMap::new();
        for (ti, t) in tracks.iter().enumerate() {
            for (k, p) in t.pts.iter().enumerate() {
                by_point.entry((p.x, p.y)).or_default().push((tv_base[ti] + k, t.layer.clone()));
            }
        }
        for (vi, v) in vias.iter().enumerate() {
            if let Some(list) = by_point.get(&(v.at.x, v.at.y)) {
                for (node, _) in list {
                    uf.union(via_base + vi, *node);
                }
            }
        }
        for list in by_point.values() {
            for i in 0..list.len() {
                for j in i + 1..list.len() {
                    if list[i].1 == list[j].1 {
                        uf.union(list[i].0, list[j].0);
                    }
                }
            }
        }
        // Pad-track: any segment on a pad layer whose copper touches the pad.
        for (pi, pad) in net_pads.iter().enumerate() {
            for (ti, t) in tracks.iter().enumerate() {
                if !pad.layers.contains(&t.layer) {
                    continue;
                }
                let half = (t.width.max(track_w) / 2).as_f64();
                for k in 0..t.pts.len() {
                    let a = t.pts[k];
                    let b = if k + 1 < t.pts.len() { t.pts[k + 1] } else { a };
                    // KiCad connects a track to a pad when the track's
                    // end point lies inside the pad copper; a mere graze
                    // of the track's width does not count.
                    let touches = pad.geom.contains(a) || pad.geom.contains(b);
                    let _ = (half, seg_pad_dist(a, b, pad));
                    if touches {
                        uf.union(pi, tv_base[ti] + k);
                        break;
                    }
                }
            }
            for (vi, v) in vias.iter().enumerate() {
                if pad.rect.gap(&Rect::centered(v.at, (v.diameter, v.diameter))) <= 0.0 {
                    uf.union(pi, via_base + vi);
                }
            }
        }
        // Track-track joins (KiCad anchor rule): an END POINT of one
        // track lies within the other track's copper on the same layer.
        // Mere crossings do not connect.
        for ti in 0..tracks.len() {
            for tj in 0..tracks.len() {
                if ti == tj || tracks[ti].layer != tracks[tj].layer {
                    continue;
                }
                let half = (tracks[tj].width / 2).as_f64();
                let ends = [(0usize, tracks[ti].pts.first()), (tracks[ti].pts.len().saturating_sub(1), tracks[ti].pts.last())];
                for (k, end) in ends {
                    let Some(&end) = end else { continue };
                    for m in 0..tracks[tj].pts.len().saturating_sub(1) {
                        if seg_point_dist(tracks[tj].pts[m], tracks[tj].pts[m + 1], end) <= half {
                            uf.union(tv_base[ti] + k, tv_base[tj] + m);
                            break;
                        }
                    }
                }
            }
        }

        // Copper pours. A plane is a conductor like any other: a pad on
        // the poured layer, or a via landing in it, joins the net through
        // the copper rather than through a track.
        //
        // This is the *optimistic* half of the pour model -- it assumes
        // the plane is one piece. The conservative half lives in the
        // router (`routing_pour_unreachable`), which flood-fills the real
        // free area and fails when the plane is cut into islands. Neither
        // subsumes the other: drop the router's check and this gate would
        // pass a board whose plane is confetti.
        let zones: Vec<&eda_model::ir::Zone> = rt.zones.iter().filter(|z| z.net == net.name).collect();
        let zone_base = via_base + vias.len();
        for (zi, z) in zones.iter().enumerate() {
            for (pi, pad) in net_pads.iter().enumerate() {
                if pad.layers.iter().any(|l| z.is_on_layer(l)) && in_zone(Point { x: (pad.rect.0 + pad.rect.2) / 2, y: (pad.rect.1 + pad.rect.3) / 2 }, z) {
                    uf.union(pi, zone_base + zi);
                }
            }
            for (vi, v) in vias.iter().enumerate() {
                let spans = z.is_on_layer(&v.from_layer) || z.is_on_layer(&v.to_layer);
                if spans && in_zone(v.at, z) {
                    uf.union(via_base + vi, zone_base + zi);
                }
            }
        }

        let root = uf.find(0);
        if std::env::var_os("EDA_GATE_DEBUG").is_some() {
            for (pi, p) in net_pads.iter().enumerate() {
                eprintln!("gate {}: pad {} rect {:?} layers {:?} comp {}", net.name, p.refpin, p.rect, p.layers, uf.find(pi));
            }
            for (ti, t) in tracks.iter().enumerate() {
                eprintln!("gate {}: track {ti} {} {:?} comp {}", net.name, t.layer, t.pts, uf.find(tv_base[ti]));
            }
            for (vi, v) in vias.iter().enumerate() {
                eprintln!("gate {}: via {vi} {:?} comp {}", net.name, v.at, uf.find(via_base + vi));
            }
        }
        let mut disconnected: Vec<&str> = net_pads.iter().enumerate().filter(|(i, _)| uf.find(*i) != root).map(|(_, p)| p.refpin.as_str()).collect();
        disconnected.dedup();
        if !disconnected.is_empty() {
            ok = false;
            out.push(CheckResult::fail(
                "routing_connectivity",
                &net.name,
                format!("pads not connected to {}: {}", net_pads[0].refpin, disconnected.join(", ")),
            ));
        }
    }
    if ok {
        out.push(CheckResult::pass("routing_connectivity"));
    }
}

/// KiCad's `BOARD_DESIGN_SETTINGS::GetDRCEpsilon()` (`DRCEpsilon`, 0.0005 mm): `DRC_TEST_PROVIDER_COPPER_CLEARANCE::sub_e` takes it
/// off every clearance before a gap is compared with it, so a gap within half a micron of the rule is a pass in kicad-cli. The
/// gate holds the same line: it never fails what kicad-cli's `clearance` check passes on the same geometry.
const DRC_EPSILON_NM: f64 = 500.0;

/// The layers an item has copper on.
#[derive(Clone, Copy)]
enum CopperLayers<'a> {
    /// A via: it spans every layer (no blind or buried vias in v1).
    All,
    One(&'a str),
    Some(&'a [String]),
}

impl CopperLayers<'_> {
    fn overlaps(&self, other: &CopperLayers) -> bool {
        match (self, other) {
            (CopperLayers::All, _) | (_, CopperLayers::All) => true,
            (CopperLayers::One(a), CopperLayers::One(b)) => a == b,
            (CopperLayers::One(a), CopperLayers::Some(l)) | (CopperLayers::Some(l), CopperLayers::One(a)) => l.iter().any(|x| x == a),
            (CopperLayers::Some(a), CopperLayers::Some(b)) => a.iter().any(|l| b.contains(l)),
        }
    }
}

/// One piece of copper for `check_clearance`: its exact outline, net and layers, and the two names a finding gives it.
struct Copper<'a> {
    /// What the finding's `location` calls it: `net#track-index`, `via:net#via-index`, or `REF.PIN`.
    label: String,
    /// The IR id of the item (a track's, a via's, `REF.PIN` for a pad), in the finding's `detail`.
    item: String,
    net: &'a str,
    layers: CopperLayers<'a>,
    shape: Shape,
    /// `shape`'s bounding box, for rejecting far-apart pairs before the exact test.
    bbox: (Nm, Nm, Nm, Nm),
}

impl<'a> Copper<'a> {
    fn new(label: String, item: String, net: &'a str, layers: CopperLayers<'a>, shape: Shape) -> Self {
        let bbox = shape.bbox(Nm::ZERO);
        Copper { label, item, net, layers, shape, bbox }
    }

    /// Different nets, copper on a common layer, and close enough that the gap could be under `reach` -- the pairs
    /// worth the exact test.
    fn may_conflict(&self, other: &Copper, reach: Nm) -> bool {
        self.net != other.net
            && self.layers.overlaps(&other.layers)
            && self.bbox.0 - reach <= other.bbox.2
            && other.bbox.0 - reach <= self.bbox.2
            && self.bbox.1 - reach <= other.bbox.3
            && other.bbox.1 - reach <= self.bbox.3
    }
}

/// Plain copper-to-copper clearance between different nets (tracks, vias,
/// pads), against one flat `clearance` floor (`rules.clearance`): the
/// router's own model, checked independently. See `check_routing`'s call
/// site.
///
/// Every item is measured by its exact outline with the geometry core's
/// [`Shape::gap_to`] -- the shapes and the distances the router collides: a track is a
/// stadium, a via a circle, a pad whatever `eda_drc::board::placed_pad_copper`
/// gives (circle, oval, rectangle or rounded rectangle at its real rotation).
/// A pad used to be measured by its bounding rectangle, which reads a round,
/// oval, rounded or rotated pad closer than it is: a track that clears the
/// copper by the full clearance failed at the pad's corner.
///
/// A gap is a violation when it is under `clearance` less
/// [`DRC_EPSILON_NM`], as kicad-cli's `clearance` check counts it.
fn check_clearance(rt: &eda_model::ir::RoutingSection, pads: &[PadItem], clearance: Nm, out: &mut Vec<CheckResult>) {
    let mut ok = true;
    let need = clearance.as_f64() - DRC_EPSILON_NM;
    let mut fail = |a: &Copper, b: &Copper, gap: f64| {
        ok = false;
        out.push(
            CheckResult::fail("routing_clearance", format!("{}/{}", a.label, b.label), format!("copper gap {gap:.0} nm < {clearance} nm"))
                .with_detail(serde_json::json!({ "items": [a.item, b.item], "gap_nm": gap, "clearance_nm": clearance })),
        );
    };

    let mut segs: Vec<Copper> = Vec::new();
    for (i, t) in rt.tracks.iter().enumerate() {
        for w in t.pts.windows(2) {
            segs.push(Copper::new(format!("{}#{i}", t.net), t.id.clone(), &t.net, CopperLayers::One(&t.layer), Shape::Stadium { a: w[0], b: w[1], r: t.width / 2 }));
        }
    }
    let vias: Vec<Copper> = rt
        .vias
        .iter()
        .enumerate()
        .map(|(vi, v)| Copper::new(format!("via:{}#{vi}", v.net), v.id.clone(), &v.net, CopperLayers::All, Shape::Circle { c: v.at, r: v.diameter / 2 }))
        .collect();
    let pad_copper: Vec<Copper> = pads.iter().map(|p| Copper::new(p.refpin.clone(), p.refpin.clone(), &p.net, CopperLayers::Some(&p.layers), p.copper.clone())).collect();

    // Whether the pair is a violation, and by how much the gap falls short.
    let gap_of = |a: &Copper, b: &Copper| -> Option<f64> {
        if !a.may_conflict(b, clearance) {
            return None;
        }
        let gap = a.shape.gap_to(&b.shape);
        (gap < need).then_some(gap)
    };

    // seg-seg
    for i in 0..segs.len() {
        for j in i + 1..segs.len() {
            if let Some(gap) = gap_of(&segs[i], &segs[j]) {
                fail(&segs[i], &segs[j], gap);
            }
        }
    }
    // `DRC_TEST_PROVIDER_COPPER_CLEARANCE::testTrackClearances`' free pads (`IsFreePad`): the first net whose track or via touches one
    // (`other->GetEffectiveShape( layer )->Collide( trackShape )`) is its net (`freePadsUsageMap[ other ] = track->GetNetCode()`), and copper of that
    // net touching it is no violation; another net's, or copper near it without touching, is tested as against any pad
    let mut free_pad_nets: std::collections::HashMap<&str, String> = std::collections::HashMap::new();
    let mut takes_free_pad = |track: &Copper, k: usize| -> bool {
        let p = &pad_copper[k];
        if !pads[k].free || !track.layers.overlaps(&p.layers) || track.shape.gap_to(&p.shape) > 0.0 {
            return false;
        }
        free_pad_nets.entry(pads[k].refpin.as_str()).or_insert_with(|| track.net.to_string()) == track.net
    };
    // seg-pad
    for s in &segs {
        for (k, p) in pad_copper.iter().enumerate() {
            if takes_free_pad(s, k) {
                continue;
            }
            if let Some(gap) = gap_of(s, p) {
                fail(s, p, gap);
            }
        }
    }
    // via-seg, via-pad, via-via (vias span all layers in v1)
    for (vi, v) in vias.iter().enumerate() {
        for s in &segs {
            if let Some(gap) = gap_of(v, s) {
                fail(v, s, gap);
            }
        }
        for (k, p) in pad_copper.iter().enumerate() {
            if takes_free_pad(v, k) {
                continue;
            }
            if let Some(gap) = gap_of(v, p) {
                fail(v, p, gap);
            }
        }
        for w in &vias[vi + 1..] {
            if let Some(gap) = gap_of(v, w) {
                fail(v, w, gap);
            }
        }
    }
    // pad-pad (different nets)
    for i in 0..pad_copper.len() {
        for j in i + 1..pad_copper.len() {
            if let Some(gap) = gap_of(&pad_copper[i], &pad_copper[j]) {
                fail(&pad_copper[i], &pad_copper[j], gap);
            }
        }
    }
    if ok {
        out.push(CheckResult::pass("routing_clearance"));
    }
}

#[cfg(test)]
mod tests {
    use eda_model::units::mm;
    use super::*;
    use eda_model::CheckStatus;

    #[test]
    fn seg_seg_distance_basics() {
        let p = |x, y| Point { x, y };
        assert_eq!(seg_seg_dist(p(Nm::ZERO, Nm::ZERO), p(Nm::new(10), Nm::ZERO), p(Nm::new(5), Nm::new(-5)), p(Nm::new(5), Nm::new(5))), 0.0);
        assert_eq!(seg_seg_dist(p(Nm::ZERO, Nm::ZERO), p(Nm::new(10), Nm::ZERO), p(Nm::ZERO, Nm::new(3)), p(Nm::new(10), Nm::new(3))), 3.0);
        assert_eq!(seg_seg_dist(p(Nm::ZERO, Nm::ZERO), p(Nm::new(10), Nm::ZERO), p(Nm::new(13), Nm::new(4)), p(Nm::new(20), Nm::new(4))), 5.0);
    }

    // ---------------------------------------------- workmanship gates
    use eda_model::ir::{FootprintInstance, PlacementSection, Provenance, RoutingSection};
    use eda_model::{Net, Part, Pin, PinKind};

    fn wpart(reference: &str, package: &str) -> Part {
        Part {
            reference: reference.into(),
            mpn: None,
            lcsc: None,
            value: None,
            package: Some(package.into()),
            footprint: None,
            pins: (1..=2).map(|i| Pin { number: i.to_string(), name: None, kind: PinKind::Passive }).collect(),
            body_nm: None, symbol: None, datasheet: None,
            edge: None,
        }
    }

    /// Two 0603s side by side on a 20 mm board (positions here in µm): R1 at (5000,5000) has
    /// pads at x=4175/5825, C1 at (10000,5000) at x=9175/10825. Net A is
    /// R1.2 + C1.1 + C1.2, net B is R1.1 alone.
    fn wfixture(rt: RoutingSection) -> (Design, ConstraintModel) {
        let model = ConstraintModel {
            parts: vec![wpart("R1", "0603"), wpart("C1", "0603")],
            nets: vec![
                Net { name: "A".into(), pins: vec!["R1.2".into(), "C1.1".into(), "C1.2".into()] },
                Net { name: "B".into(), pins: vec!["R1.1".into()] },
            ],
            ..Default::default()
        };
        let outline = vec![Point { x: Nm::ZERO, y: Nm::ZERO }, Point { x: mm(20.0), y: Nm::ZERO }, Point { x: mm(20.0), y: mm(20.0) }, Point { x: Nm::ZERO, y: mm(20.0) }];
        let fpi = |id: &str, x| FootprintInstance { id: id.into(), at: Point { x, y: mm(5.0) }, rot: 0, side: Side::Top, label: Default::default() };
        let design = Design {
            footprint_library: None, sheet_contents: None, bus_aliases: vec![], symbol_library: None,
            schema: eda_model::ir::SCHEMA_VERSION,
            provenance: Provenance { engine_version: "t".into(), intent_hash: "x".into(), seed: 0, stage_hashes: vec![] },
            schematic: None, nets: None,
            placement: Some(PlacementSection { outline, footprints: vec![fpi("R1", mm(5.0)), fpi("C1", mm(10.0))], modules: Vec::new() }),
            routing: Some(rt),
            drawings: None,
        };
        (design, model)
    }

    fn track(net: &str, pts: &[(Nm, Nm)]) -> Track {
        Track { id: String::new(), net: net.into(), pins: vec![], layer: "F.Cu".into(), width: mm(0.2), pts: pts.iter().map(|&(x, y)| Point { x, y }).collect(), arc_mid_offset: None }
    }

    fn fails(design: &Design, model: &ConstraintModel, check: &str) -> Vec<CheckResult> {
        check_routing(design, model).into_iter().filter(|c| c.check == check && c.status == CheckStatus::Fail).collect()
    }

    /// Net A routed cleanly: R1.2 -> C1.1 straight, C1.1 -> C1.2 around
    /// the top of the C1 body.
    fn clean_routing() -> RoutingSection {
        RoutingSection {
            tracks: vec![track("A", &[(mm(5.825), mm(5.0)), (mm(9.175), mm(5.0))]), track("A", &[(mm(9.175), mm(5.0)), (mm(9.175), mm(3.5)), (mm(10.825), mm(3.5)), (mm(10.825), mm(5.0))])],
            vias: vec![],
            zones: vec![],
            track_width_presets: vec![],
            via_presets: vec![],
            diff_pair_presets: vec![],
            teardrop_settings: Default::default(),
        }
    }

    #[test]
    fn a_board_with_no_stackup_fails_instead_of_being_given_one() {
        // Guessing F.Cu/B.Cu put every SMD pad on an invented layer, after
        // which the clearance gate compares copper that shares a name with
        // nothing on the board -- and reports it clean.
        let (design, mut model) = wfixture(clean_routing());
        model.board.layers.clear();
        let out = check_routing(&design, &model);
        assert!(
            out.iter().any(|c| c.check == "routing_stackup" && c.status == CheckStatus::Fail),
            "expected routing_stackup to fail, got {:?}",
            out.iter().map(|c| (&c.check, &c.status)).collect::<Vec<_>>()
        );
    }

    /// UI-LEFT-3 R3-7: `testTrackClearances`' free pads. R1.1 alone on its net (`unconnected-(R1-Pad1)`) with the pin type "free" (a pad edit's,
    /// `PAD::SetPinType`) is `IsFreePad`: the first net whose track touches it is its net, so net A's track ending in it is clean; net C's touching
    /// it too then fails. With a passive pin the pad is no free pad, and A's track ending in it fails.
    #[test]
    fn a_free_pad_takes_the_first_net_that_touches_it() {
        let free_r1_1 = |rt: RoutingSection, pin_type: &str| {
            let (mut d, mut m) = wfixture(rt);
            m.nets.retain(|n| n.name != "B");
            m.nets.push(Net { name: "C".into(), pins: vec![] });
            let mut edit = eda_model::fp_edit::FootprintEdit { id: "R1".into(), ..Default::default() };
            edit.set_pad(eda_model::fp_edit::PadEdit { pin_type: Some(pin_type.into()), ..eda_model::fp_edit::PadEdit::none("1", 1) });
            d.drawings = Some(eda_model::ir::DrawingsSection { footprint_edits: vec![edit], ..Default::default() });
            (d, m)
        };
        // A comes from above into R1.1's centre (4175, 5000)
        let a_in = track("A", &[(mm(4.175), mm(1.0)), (mm(4.175), mm(5.0))]);
        let c_in = track("C", &[(mm(1.0), mm(5.0)), (mm(4.175), mm(5.0))]);
        let rt = |tracks: Vec<Track>| RoutingSection { tracks, ..clean_routing() };
        let (d, m) = free_r1_1(rt(vec![a_in.clone()]), "free");
        assert_eq!(eda_drc::board::free_pads(&d, &m).into_iter().collect::<Vec<_>>(), ["R1.1"]);
        assert!(fails(&d, &m, "routing_clearance").is_empty(), "A's track ends in the free pad: {:?}", fails(&d, &m, "routing_clearance"));
        let (d, m) = free_r1_1(rt(vec![a_in.clone(), c_in]), "free");
        let f = fails(&d, &m, "routing_clearance");
        assert!(f.iter().any(|c| c.location.as_deref().is_some_and(|l| l.starts_with("C#") && l.ends_with("/R1.1"))), "C's track touches a free pad A has taken: {f:?}");
        assert!(!f.iter().any(|c| c.location.as_deref().is_some_and(|l| l.starts_with("A#") && l.ends_with("/R1.1"))), "{f:?}");
        // the same pad with a passive pin is no free pad: A's track is a short to it
        let (d, m) = free_r1_1(rt(vec![a_in]), "passive");
        assert!(eda_drc::board::free_pads(&d, &m).is_empty());
        assert!(!fails(&d, &m, "routing_clearance").is_empty());
    }

    /// The pad of a pin on no net is on its `unconnected-(..)` net (`unconnected-(R1-Pad1)`, KiCad's netlist name, which the router gives a route
    /// started on it): a track of that net ending in it is its own copper; one of no net touching it is a short.
    #[test]
    fn a_lone_pins_pad_is_on_its_unconnected_net() {
        let lone = |tracks: Vec<Track>| {
            let (d, mut m) = wfixture(RoutingSection { tracks, ..clean_routing() });
            m.nets.retain(|n| n.name != "B");
            (d, m)
        };
        let (d, m) = lone(vec![track("unconnected-(R1-Pad1)", &[(mm(4.175), mm(1.0)), (mm(4.175), mm(5.0))])]);
        assert!(fails(&d, &m, "routing_clearance").is_empty(), "{:?}", fails(&d, &m, "routing_clearance"));
        let (d, m) = lone(vec![track("A", &[(mm(4.175), mm(1.0)), (mm(4.175), mm(5.0))])]);
        assert!(!fails(&d, &m, "routing_clearance").is_empty());
    }

    #[test]
    fn workmanship_gates_pass_on_clean_routing() {
        let (d, m) = wfixture(clean_routing());
        for check in ["routing_pass_through_pad", "routing_via_in_pad", "routing_between_smd_pads", "routing_over_refdes"] {
            assert!(fails(&d, &m, check).is_empty(), "{check} should pass: {:?}", fails(&d, &m, check));
        }
    }

    #[test]
    fn pass_through_pad_fails_when_track_crosses_own_net_pad() {
        // R1.2 -> C1.2 straight through C1.1 (same net) without stopping.
        let rt = RoutingSection { tracks: vec![track("A", &[(mm(5.825), mm(5.0)), (mm(10.825), mm(5.0))])], vias: vec![], zones: vec![], track_width_presets: vec![], via_presets: vec![], diff_pair_presets: vec![], teardrop_settings: Default::default() };
        let (d, m) = wfixture(rt);
        let f = fails(&d, &m, "routing_pass_through_pad");
        assert_eq!(f.len(), 1, "{f:?}");
        assert!(f[0].location.as_deref().unwrap().contains("C1.1"));
    }

    #[test]
    fn via_in_pad_fails_when_via_overlaps_pad() {
        let mut rt = clean_routing();
        rt.vias.push(Via { id: String::new(), net: "A".into(), at: Point { x: mm(9.175), y: mm(5.0) }, drill: mm(0.3), diameter: mm(0.6), from_layer: "F.Cu".into(), to_layer: "B.Cu".into() });
        let (d, m) = wfixture(rt);
        assert_eq!(fails(&d, &m, "routing_via_in_pad").len(), 1);
        // Just outside the pad copper (pad top edge at 5000-475): clean.
        rt = clean_routing();
        rt.vias.push(Via { id: String::new(), net: "A".into(), at: Point { x: mm(9.175), y: mm(3.8) }, drill: mm(0.3), diameter: mm(0.6), from_layer: "F.Cu".into(), to_layer: "B.Cu".into() });
        let (d, m) = wfixture(rt);
        assert!(fails(&d, &m, "routing_via_in_pad").is_empty());
    }

    #[test]
    fn between_smd_pads_passes_under_a_passive() {
        // Net Z (on neither pad) vertical at x=5000: through the gap
        // between R1.1 and R1.2 (pad edges at 4575 and 5425, so clearance
        // is fine). A 0603's pads are 1.65 mm apart centre to centre, not
        // fine pitch: a track under its body is the clearance rules'
        // business, as in KiCad.
        let mut rt = clean_routing();
        rt.tracks.push(track("Z", &[(mm(5.0), mm(2.0)), (mm(5.0), mm(8.0))]));
        let (d, m) = wfixture(rt);
        assert!(fails(&d, &m, "routing_clearance").is_empty());
        assert!(fails(&d, &m, "routing_between_smd_pads").is_empty());
    }

    #[test]
    fn between_smd_pads_fails_when_foreign_track_threads_fine_pitch_pins() {
        // Two 0.3 x 1 mm pins of J1: at 0.5 mm pitch (fine) a foreign track
        // across the line joining them fails; at 0.8 mm it does not. The
        // same track on net B, J1.1's own net, is that pad's connection
        // and never counts.
        let pins = |pitch: f64| vec![test_pad("1", (mm(-pitch / 2.0), Nm::ZERO), (mm(0.3), mm(1.0)), PadShape::Rect), test_pad("2", (mm(pitch / 2.0), Nm::ZERO), (mm(0.3), mm(1.0)), PadShape::Rect)];
        let across = |net: &str| routing_of(vec![Track { width: mm(0.1), ..track(net, &[(mm(10.0), mm(8.0)), (mm(10.0), mm(12.0))]) }], vec![]);
        let (d, m) = pad_fixture(pins(0.5), 0, Side::Top, across("A"));
        assert_eq!(fails(&d, &m, "routing_between_smd_pads").len(), 1);
        let (d, m) = pad_fixture(pins(0.5), 0, Side::Top, across("B"));
        assert!(fails(&d, &m, "routing_between_smd_pads").is_empty());
        let (d, m) = pad_fixture(pins(0.8), 0, Side::Top, across("A"));
        assert!(fails(&d, &m, "routing_between_smd_pads").is_empty());
    }

    #[test]
    fn over_refdes_warns_when_track_runs_under_the_label() {
        let (d0, m) = wfixture(clean_routing());
        let pl = d0.placement.as_ref().unwrap();
        let (bx, _) = refdes_box(&m, pl, &pl.footprints[1]).unwrap();
        let y = (bx.1 + bx.3) / 2;
        let mut rt = clean_routing();
        rt.tracks.push(track("B", &[(mm(7.0), y), (mm(13.0), y)]));
        let (d, m) = wfixture(rt);
        assert!(fails(&d, &m, "routing_over_refdes").is_empty(), "silkscreen over a track is no failure");
        let warns: Vec<_> = check_routing(&d, &m).into_iter().filter(|c| c.check == "routing_over_refdes" && c.status == CheckStatus::Warn).collect();
        assert_eq!(warns.len(), 1);
    }

    // ---------------------------------------------- clearance is measured to the pad's exact outline
    use eda_model::footprint::{Footprint, Pad, PadKind, PadShape};
    use eda_model::ir::Millideg;

    fn test_pad(number: &str, at: (Nm, Nm), size: (Nm, Nm), shape: PadShape) -> Pad {
        Pad { opposite_side: false, ext: Default::default(), number: number.into(), at, size, shape, kind: PadKind::Smd, drill: None, drill_slot: None, rot: 0, roundrect_ratio: None }
    }

    /// One part, J1, on a 20 mm board with its origin at (10000, 10000): pad 1 on net "B", pad 2 (if any) on net "C".
    /// Nothing else is on the board, so a track on net "A" is a foreign net to every pad.
    fn pad_fixture(pads: Vec<Pad>, fp_rot: Millideg, side: Side, rt: RoutingSection) -> (Design, ConstraintModel) {
        let footprint = Footprint { name: "PADTEST".into(), pads: pads.clone(), courtyard: Some((mm(4.0), mm(4.0))), model: None, courtyard_outlines: vec![], models3d: vec![], art: Default::default(), library: None };
        let part = Part {
            reference: "J1".into(),
            mpn: None,
            lcsc: None,
            value: None,
            package: Some("PADTEST".into()),
            footprint: Some("PADTEST".into()),
            pins: pads.iter().map(|p| Pin { number: p.number.clone(), name: None, kind: PinKind::Passive }).collect(),
            body_nm: None,
            symbol: None,
            datasheet: None,
            edge: None,
        };
        let nets = pads.iter().enumerate().map(|(i, p)| Net { name: if i == 0 { "B".into() } else { "C".into() }, pins: vec![format!("J1.{}", p.number)] }).collect();
        let model = ConstraintModel { parts: vec![part], nets, footprints: vec![footprint], ..Default::default() };
        let outline = vec![Point { x: Nm::ZERO, y: Nm::ZERO }, Point { x: mm(20.0), y: Nm::ZERO }, Point { x: mm(20.0), y: mm(20.0) }, Point { x: Nm::ZERO, y: mm(20.0) }];
        let design = Design {
            footprint_library: None, sheet_contents: None, bus_aliases: vec![], symbol_library: None,
            schema: eda_model::ir::SCHEMA_VERSION,
            provenance: Provenance { engine_version: "t".into(), intent_hash: "x".into(), seed: 0, stage_hashes: vec![] },
            schematic: None, nets: None,
            placement: Some(PlacementSection { outline, footprints: vec![FootprintInstance { id: "J1".into(), at: Point { x: mm(10.0), y: mm(10.0) }, rot: fp_rot, side, label: Default::default() }], modules: Vec::new() }),
            routing: Some(rt),
            drawings: None,
        };
        (design, model)
    }

    fn routing_of(tracks: Vec<Track>, vias: Vec<Via>) -> RoutingSection {
        RoutingSection { tracks, vias, zones: vec![], track_width_presets: vec![], via_presets: vec![], diff_pair_presets: vec![], teardrop_settings: Default::default() }
    }

    /// A net-A track `t1` on `layer`, 200 wide.
    fn a_track(layer: &str, pts: &[(Nm, Nm)]) -> Track {
        Track { id: "t1".into(), layer: layer.into(), ..track("A", pts) }
    }

    fn a_via(at: (Nm, Nm)) -> Via {
        Via { id: "v1".into(), net: "A".into(), at: Point { x: at.0, y: at.1 }, drill: mm(0.3), diameter: mm(0.6), from_layer: "F.Cu".into(), to_layer: "B.Cu".into() }
    }

    fn clearance_fails(design: &Design, model: &ConstraintModel) -> usize {
        fails(design, model, "routing_clearance").len()
    }

    /// The 45-degree line `x + y = c` on the net-A track, long enough to run past a pad at (10000, 10000).
    fn diagonal(c: Nm) -> Track {
        a_track("F.Cu", &[(c - mm(12.0), mm(12.0)), (mm(12.0), c - mm(12.0))])
    }

    #[test]
    fn a_track_past_the_corner_of_a_round_pad_that_clears_the_real_copper_passes() {
        // A 1 mm round pad at (10000, 10000), net B. The 200 um track on the line x + y = 21202 runs 850 um from the pad's
        // centre: 250 um of air to the copper, 50 um more than the 200 um clearance. Its bounding square's corner
        // (10500, 10500) is only 143 um from the centreline, so the rectangle reads 43 um of air and used to fail it.
        let pads = vec![test_pad("1", (Nm::ZERO, Nm::ZERO), (mm(1.0), mm(1.0)), PadShape::Circle)];
        let (d, m) = pad_fixture(pads, 0, Side::Top, routing_of(vec![diagonal(mm(21.202))], vec![]));
        assert_eq!(clearance_fails(&d, &m), 0, "{:?}", fails(&d, &m, "routing_clearance"));
        // The same track beside a square pad of the same size really is that close.
        let pads = vec![test_pad("1", (Nm::ZERO, Nm::ZERO), (mm(1.0), mm(1.0)), PadShape::Rect)];
        let (d, m) = pad_fixture(pads, 0, Side::Top, routing_of(vec![diagonal(mm(21.202))], vec![]));
        assert_eq!(clearance_fails(&d, &m), 1, "a square pad's corner is real copper");
    }

    #[test]
    fn a_track_touching_through_or_just_inside_the_clearance_of_a_pad_fails() {
        let round = || vec![test_pad("1", (Nm::ZERO, Nm::ZERO), (mm(1.0), mm(1.0)), PadShape::Circle)];
        // Horizontal tracks below the pad's bottom edge (the pad's lowest copper is y = 10500): y = 10800 is 500 + 100 +
        // 200 from the centre, exactly the clearance; one micron closer is not.
        let at = |y: Nm| pad_fixture(round(), 0, Side::Top, routing_of(vec![a_track("F.Cu", &[(mm(8.0), y), (mm(12.0), y)])], vec![]));
        let (d, m) = at(mm(10.8));
        assert_eq!(clearance_fails(&d, &m), 0, "exactly the clearance away is clear");
        let (d, m) = at(mm(10.799));
        assert_eq!(clearance_fails(&d, &m), 1, "a micron under the clearance is not");
        let (d, m) = at(mm(10.6));
        assert_eq!(clearance_fails(&d, &m), 1, "touching the copper (the track's edge at y = 10500)");
        let (d, m) = at(mm(10.0));
        let f = fails(&d, &m, "routing_clearance");
        assert_eq!(f.len(), 1, "a track straight through the pad");
        assert_eq!(f[0].location.as_deref(), Some("A#0/J1.1"));
        assert_eq!(f[0].detail.as_ref().unwrap()["items"], serde_json::json!(["t1", "J1.1"]), "the finding names the IR ids");
        // A track on the pad's own net may do all of that.
        let (d, m) = pad_fixture(round(), 0, Side::Top, routing_of(vec![Track { net: "B".into(), ..a_track("F.Cu", &[(mm(8.0), mm(10.0)), (mm(12.0), mm(10.0))]) }], vec![]));
        assert_eq!(clearance_fails(&d, &m), 0);
    }

    #[test]
    fn the_gate_agrees_with_kicad_to_half_a_micron() {
        // KiCad's DRC takes `DRCEpsilon` (0.5 um) off the clearance: a gap of 199.72 um passes a 200 um rule there, 199.01 um
        // does not. The track on x + y = c is (c - 20000) / sqrt 2 from the pad's centre; its gap to the 500 um circle is
        // that less 600.
        let pads = || vec![test_pad("1", (Nm::ZERO, Nm::ZERO), (mm(1.0), mm(1.0)), PadShape::Circle)];
        let (d, m) = pad_fixture(pads(), 0, Side::Top, routing_of(vec![diagonal(mm(21.131))], vec![]));
        assert_eq!(clearance_fails(&d, &m), 0, "gap 199.72 um");
        let (d, m) = pad_fixture(pads(), 0, Side::Top, routing_of(vec![diagonal(mm(21.13))], vec![]));
        assert_eq!(clearance_fails(&d, &m), 1, "gap 199.01 um");
    }

    #[test]
    fn oval_and_rounded_pads_are_measured_by_their_outline_too() {
        // 1.6 x 0.8 mm oval (a stadium, foci at +-400): the line x + y = 21500 is 1060 um from the right focus, 360 um more
        // than the oval's radius + half the track: 260 um of air. Its bounding rectangle's corner (10800, 10400) is
        // 3 x 100 um nearer: it reads 141 um.
        let oval = vec![test_pad("1", (Nm::ZERO, Nm::ZERO), (mm(1.6), mm(0.8)), PadShape::Oval)];
        let (d, m) = pad_fixture(oval, 0, Side::Top, routing_of(vec![diagonal(mm(21.5))], vec![]));
        assert_eq!(clearance_fails(&d, &m), 0, "{:?}", fails(&d, &m, "routing_clearance"));
        // A 1 mm rounded-rectangle pad (25%: corners of radius 250): inset corner (10250, 10250), 21350 is 875 um from the
        // centre line... 21350 - 20500 = 850 / sqrt 2 = 601 um from the inset corner: 251 um of air; the square corner is 62 um away.
        let rounded = vec![test_pad("1", (Nm::ZERO, Nm::ZERO), (mm(1.0), mm(1.0)), PadShape::RoundRect)];
        let (d, m) = pad_fixture(rounded, 0, Side::Top, routing_of(vec![diagonal(mm(21.35))], vec![]));
        assert_eq!(clearance_fails(&d, &m), 0, "{:?}", fails(&d, &m, "routing_clearance"));
        // And an oval's real end is where its copper ends: 700 um right of the centre is 100 um from the track's edge.
        let oval = vec![test_pad("1", (Nm::ZERO, Nm::ZERO), (mm(1.6), mm(0.8)), PadShape::Oval)];
        let (d, m) = pad_fixture(oval, 0, Side::Top, routing_of(vec![a_track("F.Cu", &[(mm(11.0), mm(8.0)), (mm(11.0), mm(12.0))])], vec![]));
        assert_eq!(clearance_fails(&d, &m), 1, "the track's edge is 100 um from the oval's tip (x = 10800)");
    }

    #[test]
    fn a_rotated_pad_is_measured_where_it_really_is() {
        // A 1.6 x 0.4 mm bar turned 45 degrees, by its own rotation and, the same, by its footprint's. A track alongside the
        // bar's long edge, 560 um from its axis (260 um of air), crosses the bar's bounding square.
        let along = |k: Nm| a_track("F.Cu", &[(mm(7.0) + k, mm(7.0)), (mm(13.0) + k, mm(13.0))]); // x - y = k, parallel to the bar
        let k_for = |axis_nm: f64| Nm::kiround(axis_nm * std::f64::consts::SQRT_2);
        let by_pad_rot = |k: Nm| {
            let mut pad = test_pad("1", (Nm::ZERO, Nm::ZERO), (mm(1.6), mm(0.4)), PadShape::Rect);
            pad.rot = 45_000;
            pad_fixture(vec![pad], 0, Side::Top, routing_of(vec![along(k)], vec![]))
        };
        let by_footprint_rot = |k: Nm| pad_fixture(vec![test_pad("1", (Nm::ZERO, Nm::ZERO), (mm(1.6), mm(0.4)), PadShape::Rect)], 45_000, Side::Top, routing_of(vec![along(k)], vec![]));
        for make in [&by_pad_rot as &dyn Fn(Nm) -> (Design, ConstraintModel), &by_footprint_rot] {
            let (d, m) = make(k_for(560_000.0));
            assert_eq!(clearance_fails(&d, &m), 0, "260 um of air beside the bar: {:?}", fails(&d, &m, "routing_clearance"));
            let (d, m) = make(k_for(450_000.0));
            assert_eq!(clearance_fails(&d, &m), 1, "150 um of air is under the clearance");
            let (d, m) = make(k_for(250_000.0));
            assert_eq!(clearance_fails(&d, &m), 1, "the track's edge is inside the bar");
        }
    }

    #[test]
    fn a_trapezoid_pad_is_measured_by_its_slanted_sides() {
        use eda_model::footprint::PadShapeExt;
        // 2 x 1 mm, `rect_delta 0 0.8`: the bottom side (y = +500) is 2.8 mm long and the top one (y = -500) 1.2 mm, so the right side runs
        // from (1400, 500) to (600, -500). Its bounding box is the 2.8 x 1 mm rectangle, which the old rectangle (2 mm wide) did not even hold.
        let mut pad = test_pad("1", (Nm::ZERO, Nm::ZERO), (mm(2.0), mm(1.0)), PadShape::Trapezoid);
        pad.ext = PadShapeExt { trapezoid_delta: Some((Nm::ZERO, mm(0.8))), ..Default::default() };
        let pads = || vec![pad.clone()];
        // A vertical track whose left edge is 200 um from the bottom right corner (1400, 500): exactly the clearance, then a micron less.
        let vertical = |x: Nm| routing_of(vec![a_track("F.Cu", &[(mm(10.0) + x, mm(8.0)), (mm(10.0) + x, mm(12.0))])], vec![]);
        let (d, m) = pad_fixture(pads(), 0, Side::Top, vertical(mm(1.7)));
        assert_eq!(clearance_fails(&d, &m), 0, "{:?}", fails(&d, &m, "routing_clearance"));
        let (d, m) = pad_fixture(pads(), 0, Side::Top, vertical(mm(1.699)));
        assert_eq!(clearance_fails(&d, &m), 1, "a micron under the clearance from the wide side's corner");
        // The narrow side: a horizontal track above the top edge (y = -500): 200 um of air, then a micron less.
        let horizontal = |y: Nm| routing_of(vec![a_track("F.Cu", &[(mm(7.0), mm(10.0) + y), (mm(13.0), mm(10.0) + y)])], vec![]);
        let (d, m) = pad_fixture(pads(), 0, Side::Top, horizontal(mm(-0.8)));
        assert_eq!(clearance_fails(&d, &m), 0);
        let (d, m) = pad_fixture(pads(), 0, Side::Top, horizontal(mm(-0.799)));
        assert_eq!(clearance_fails(&d, &m), 1);
        // A track alongside the slanted side, `air` um from it: the side's outward normal is (1000, -800) / 1280.6.
        let alongside = |air: f64| {
            let (nx, ny) = (1000.0 / 1280.625, -800.0 / 1280.625);
            let (ux, uy) = (-800.0 / 1280.625, -1000.0 / 1280.625);
            let off = air + 100_000.0;
            let (cx, cy) = (1_000_000.0 + nx * off, 0.0 + ny * off);
            let pt = |t: f64| (Nm::kiround(10_000_000.0 + cx + ux * t), Nm::kiround(10_000_000.0 + cy + uy * t));
            routing_of(vec![a_track("F.Cu", &[pt(-2_500_000.0), pt(2_500_000.0)])], vec![])
        };
        let (d, m) = pad_fixture(pads(), 0, Side::Top, alongside(260_000.0));
        assert_eq!(clearance_fails(&d, &m), 0, "260 um of air beside the slanted side: {:?}", fails(&d, &m, "routing_clearance"));
        let (d, m) = pad_fixture(pads(), 0, Side::Top, alongside(150_000.0));
        assert_eq!(clearance_fails(&d, &m), 1, "150 um of air is under the clearance");
        // The same pad on the back of the board is the mirror image: the wide corner is at x = -1400 there.
        let (d, m) = pad_fixture(pads(), 0, Side::Bottom, routing_of(vec![Track { layer: "B.Cu".into(), ..a_track("B.Cu", &[(mm(10.0) - mm(1.699), mm(8.0)), (mm(10.0) - mm(1.699), mm(12.0))]) }], vec![]));
        assert_eq!(clearance_fails(&d, &m), 1, "mirrored on the bottom side");
        let (d, m) = pad_fixture(pads(), 0, Side::Bottom, routing_of(vec![Track { layer: "B.Cu".into(), ..a_track("B.Cu", &[(mm(10.0) - mm(1.7), mm(8.0)), (mm(10.0) - mm(1.7), mm(12.0))]) }], vec![]));
        assert_eq!(clearance_fails(&d, &m), 0);
    }

    #[test]
    fn a_chamfered_pad_is_measured_by_its_cut_corner() {
        use eda_model::footprint::PadShapeExt;
        use eda_model::ir::ChamferCorners;
        // 1 x 1 mm with the top left corner cut 400 um: the cut's face is the line x + y = -600 (local), from (-500, -100) to (-100, -500).
        let mut pad = test_pad("1", (Nm::ZERO, Nm::ZERO), (mm(1.0), mm(1.0)), PadShape::ChamferedRect);
        pad.roundrect_ratio = Some(0.0);
        pad.ext = PadShapeExt { chamfer_ratio: Some(0.4), chamfer_corners: ChamferCorners { top_left: true, ..Default::default() }, ..Default::default() };
        // The track on x + y = c is |c - 20000 + 600| / sqrt 2 from the face: 250 um of air is 350 um from its axis.
        let air = |a: f64| 20_000_000.0 - 600_000.0 - (a + 100_000.0) * std::f64::consts::SQRT_2;
        let (d, m) = pad_fixture(vec![pad.clone()], 0, Side::Top, routing_of(vec![diagonal(Nm::kiround(air(250_000.0)))], vec![]));
        assert_eq!(clearance_fails(&d, &m), 0, "250 um from the cut face (the square corner at (-500, -500) is 67 um nearer): {:?}", fails(&d, &m, "routing_clearance"));
        let (d, m) = pad_fixture(vec![pad.clone()], 0, Side::Top, routing_of(vec![diagonal(Nm::kiround(air(150_000.0)))], vec![]));
        assert_eq!(clearance_fails(&d, &m), 1, "150 um from the face");
        // The corner that is not cut is square: the same track beside the bottom right corner is as close as a rectangle's.
        let (d, m) = pad_fixture(vec![pad], 0, Side::Top, routing_of(vec![diagonal(mm(21.202))], vec![]));
        assert_eq!(clearance_fails(&d, &m), 1, "the square corner at (500, 500): 143 um from this track's axis");
    }

    #[test]
    fn a_custom_pad_is_measured_by_its_anchor_and_every_basic_shape() {
        use eda_model::footprint::{PadAnchor, PadCustom, PadPrimitive, PadShapeExt};
        use eda_model::ir::Shape;
        // A 0.6 mm round anchor with a 200 um line from it 2 mm to the right: the copper reaches x = 2100.
        let line = Shape::Segment { id: String::new(), layer: String::new(), stroke_width: mm(0.2), filled: false, start: Point { x: Nm::ZERO, y: Nm::ZERO }, end: Point { x: mm(2.0), y: Nm::ZERO } };
        let mut pad = test_pad("1", (Nm::ZERO, Nm::ZERO), (mm(0.6), mm(0.6)), PadShape::Custom);
        pad.ext = PadShapeExt { custom: Some(PadCustom { anchor: PadAnchor::Circle, zone: Default::default(), primitives: vec![PadPrimitive { shape: line, proxy: false }] }), ..Default::default() };
        let vertical = |x: Nm| routing_of(vec![a_track("F.Cu", &[(mm(10.0) + x, mm(8.0)), (mm(10.0) + x, mm(12.0))])], vec![]);
        // 100 + 200 + 2100: the track's edge is exactly the clearance from the line's end.
        let (d, m) = pad_fixture(vec![pad.clone()], 0, Side::Top, vertical(mm(2.4)));
        assert_eq!(clearance_fails(&d, &m), 0, "{:?}", fails(&d, &m, "routing_clearance"));
        let (d, m) = pad_fixture(vec![pad.clone()], 0, Side::Top, vertical(mm(2.399)));
        assert_eq!(clearance_fails(&d, &m), 1, "a micron under the clearance from the end of the basic shape, 2 mm from the anchor");
        // Beside the line, 200 um of air from its side (y = -100 - 200 - 100).
        let horizontal = |y: Nm| routing_of(vec![a_track("F.Cu", &[(mm(11.0), mm(10.0) + y), (mm(13.0), mm(10.0) + y)])], vec![]);
        let (d, m) = pad_fixture(vec![pad.clone()], 0, Side::Top, horizontal(mm(-0.4)));
        assert_eq!(clearance_fails(&d, &m), 0);
        let (d, m) = pad_fixture(vec![pad], 0, Side::Top, horizontal(mm(-0.399)));
        assert_eq!(clearance_fails(&d, &m), 1);
    }

    #[test]
    fn a_via_is_measured_to_the_pad_outline_not_its_bounding_rectangle() {
        // A via (600 um) at (10850, 10850): 1202 um from the round pad's centre, 402 um of air. The pad's bounding square
        // corner is 495 um from the via's centre: 195 um of air, which used to fail.
        let round = || vec![test_pad("1", (Nm::ZERO, Nm::ZERO), (mm(1.0), mm(1.0)), PadShape::Circle)];
        let (d, m) = pad_fixture(round(), 0, Side::Top, routing_of(vec![], vec![a_via((mm(10.85), mm(10.85)))]));
        assert_eq!(clearance_fails(&d, &m), 0, "{:?}", fails(&d, &m, "routing_clearance"));
        assert!(fails(&d, &m, "routing_via_in_pad").is_empty());
        // 190 um of air really is too close.
        let (d, m) = pad_fixture(round(), 0, Side::Top, routing_of(vec![], vec![a_via((mm(10.7), mm(10.7)))]));
        assert_eq!(clearance_fails(&d, &m), 1);
        // A via on the pad is a via in the pad; one in the corner of its bounding square, off the copper, is not.
        let (d, m) = pad_fixture(round(), 0, Side::Top, routing_of(vec![], vec![a_via((mm(10.0), mm(10.4)))]));
        assert_eq!(fails(&d, &m, "routing_via_in_pad").len(), 1);
        let (d, m) = pad_fixture(round(), 0, Side::Top, routing_of(vec![], vec![a_via((mm(10.7), mm(10.7)))]));
        assert!(fails(&d, &m, "routing_via_in_pad").is_empty(), "300 um of via radius is 289 um clear of the circle: the via's copper is off the pad's");
    }

    #[test]
    fn two_round_pads_of_different_nets_are_measured_by_their_outlines() {
        // Pads 1 and 2 are 1 mm circles 1556 um apart on the diagonal: 556 um of air. Their bounding squares are 141 um apart.
        let two = |dx: Nm, dy: Nm| vec![test_pad("1", (Nm::ZERO, Nm::ZERO), (mm(1.0), mm(1.0)), PadShape::Circle), test_pad("2", (dx, dy), (mm(1.0), mm(1.0)), PadShape::Circle)];
        let (d, m) = pad_fixture(two(mm(1.1), mm(1.1)), 0, Side::Top, routing_of(vec![], vec![]));
        assert_eq!(clearance_fails(&d, &m), 0, "{:?}", fails(&d, &m, "routing_clearance"));
        // 150 um of air between them is not enough.
        let (d, m) = pad_fixture(two(mm(1.15), Nm::ZERO), 0, Side::Top, routing_of(vec![], vec![]));
        let f = fails(&d, &m, "routing_clearance");
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].location.as_deref(), Some("J1.1/J1.2"));
    }

    #[test]
    fn copper_on_the_other_layer_is_not_in_the_way_and_a_pad_on_the_far_side_is() {
        let smd = || vec![test_pad("1", (Nm::ZERO, Nm::ZERO), (mm(1.0), mm(1.0)), PadShape::Circle)];
        let through = |layer: &str| pad_fixture(smd(), 0, Side::Top, routing_of(vec![a_track(layer, &[(mm(8.0), mm(10.0)), (mm(12.0), mm(10.0))])], vec![]));
        let (d, m) = through("F.Cu");
        assert_eq!(clearance_fails(&d, &m), 1, "a top-layer track through a top-layer pad");
        let (d, m) = through("B.Cu");
        assert_eq!(clearance_fails(&d, &m), 0, "a bottom-layer track under it");
        // An SMD pad flashed on the other side than its footprint (a card-edge finger) is on B.Cu.
        let mut finger = test_pad("1", (Nm::ZERO, Nm::ZERO), (mm(1.0), mm(1.0)), PadShape::Circle);
        finger.opposite_side = true;
        let (d, m) = pad_fixture(vec![finger], 0, Side::Top, routing_of(vec![a_track("B.Cu", &[(mm(8.0), mm(10.0)), (mm(12.0), mm(10.0))])], vec![]));
        assert_eq!(clearance_fails(&d, &m), 1, "the finger's copper is on B.Cu");
        let mut finger = test_pad("1", (Nm::ZERO, Nm::ZERO), (mm(1.0), mm(1.0)), PadShape::Circle);
        finger.opposite_side = true;
        let (d, m) = pad_fixture(vec![finger], 0, Side::Top, routing_of(vec![a_track("F.Cu", &[(mm(8.0), mm(10.0)), (mm(12.0), mm(10.0))])], vec![]));
        assert_eq!(clearance_fails(&d, &m), 0, "and not on F.Cu");
    }

    // ---------------------------------------------- the outline with cutouts

    /// The workmanship fixture's board with a round cutout drawn on Edge.Cuts round C1 (2.5 mm radius at (10, 5) mm), whose 0603 courtyard lies inside it.
    fn with_a_cutout_round_c1(rt: RoutingSection) -> (Design, ConstraintModel) {
        let (mut d, m) = wfixture(rt);
        d.drawings = Some(eda_model::ir::DrawingsSection {
            shapes: vec![eda_model::ir::Shape::Circle { id: "hole".into(), layer: "Edge.Cuts".into(), stroke_width: mm(0.05), filled: false, center: Point { x: mm(10.0), y: mm(5.0) }, end: Point { x: mm(12.5), y: mm(5.0) } }],
            ..Default::default()
        });
        (d, m)
    }

    #[test]
    fn a_courtyard_in_a_cutout_is_not_within_the_outline_and_one_beside_it_is() {
        let (d, m) = with_a_cutout_round_c1(clean_routing());
        let out: Vec<_> = check_placement(&d, &m).into_iter().filter(|c| c.check == "placement_within_outline").collect();
        assert_eq!(out.len(), 1, "{out:?}");
        assert_eq!((out[0].status, out[0].location.as_deref()), (CheckStatus::Fail, Some("C1")), "{out:?}");
        // Without the cutout both are inside.
        let (d, m) = wfixture(clean_routing());
        let out: Vec<_> = check_placement(&d, &m).into_iter().filter(|c| c.check == "placement_within_outline").collect();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].status, CheckStatus::Pass, "{out:?}");
    }

    #[test]
    fn a_via_or_a_track_end_in_a_cutout_is_outside_the_outline() {
        let mut rt = clean_routing();
        rt.vias.push(Via { id: String::new(), net: "A".into(), at: Point { x: mm(10.0), y: mm(6.5) }, drill: mm(0.3), diameter: mm(0.6), from_layer: "F.Cu".into(), to_layer: "B.Cu".into() });
        let (d, m) = with_a_cutout_round_c1(rt.clone());
        let f = fails(&d, &m, "routing_within_outline");
        assert!(f.iter().any(|c| c.hint.as_deref().is_some_and(|h| h.contains("via (10000000,6500000)"))), "{f:?}");
        let (d, m) = wfixture(rt);
        assert!(fails(&d, &m, "routing_within_outline").is_empty());
    }

    #[test]
    fn a_malformed_outline_is_a_placement_gate_and_a_plain_polygon_has_nothing_to_say() {
        let malformed = |d: &Design, m: &ConstraintModel| -> Vec<CheckResult> { check_placement(d, m).into_iter().filter(|c| c.check == "placement_outline_malformed").collect() };
        // A plain polygon outline: no such check at all.
        let (d, m) = wfixture(clean_routing());
        assert!(malformed(&d, &m).is_empty());
        // A cutout that chains cleanly: one pass.
        let (d, m) = with_a_cutout_round_c1(clean_routing());
        let r = malformed(&d, &m);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].status, CheckStatus::Pass, "{r:?}");
        // A stray line off the polygon's corner, and a circle across the edge, are not a clean outline.
        let (mut d, m) = with_a_cutout_round_c1(clean_routing());
        d.drawings.as_mut().expect("drawings").shapes.push(eda_model::ir::Shape::Circle { id: "crossing".into(), layer: "Edge.Cuts".into(), stroke_width: mm(0.05), filled: false, center: Point { x: mm(20.0), y: mm(10.0) }, end: Point { x: mm(21.5), y: mm(10.0) } });
        let r = malformed(&d, &m);
        assert!(r.iter().any(|c| c.status == CheckStatus::Fail && c.hint.as_deref().is_some_and(|h| h.starts_with("Board has malformed outline (self-intersecting)")) && c.location.as_deref().is_some_and(|l| l.contains("crossing"))), "{r:?}");
    }

    // ---------------------------------------------- a padstack's copper is measured layer by layer

    /// A plated through-hole pad "1" on net B at the footprint's origin (10000, 10000), 1.6 mm round with a 0.8 mm hole, and a small SMD pad "2" on net C well away, on a
    /// board of four copper layers.
    fn th_fixture(stack: eda_model::padstack::PadStack, side: Side, rt: RoutingSection) -> (Design, ConstraintModel) {
        let mut th = Pad { opposite_side: false, ext: Default::default(), number: "1".into(), at: (Nm::ZERO, Nm::ZERO), size: (mm(1.6), mm(1.6)), shape: PadShape::Circle, kind: PadKind::ThroughHole, drill: Some(mm(0.8)), drill_slot: None, rot: 0, roundrect_ratio: None };
        th.ext.stack = stack;
        let far = test_pad("2", (mm(6.0), Nm::ZERO), (mm(0.8), mm(0.8)), PadShape::Rect);
        let (design, mut model) = pad_fixture(vec![th, far], 0, side, rt);
        model.board.layers = vec!["F.Cu".into(), "In1.Cu".into(), "In2.Cu".into(), "B.Cu".into()];
        (design, model)
    }

    /// A net-C track on `layer` running down the board at x = 11700: 1.7 mm from the pad's centre.
    fn c_track(layer: &str) -> Track {
        Track { id: "tc".into(), layer: layer.into(), ..track("C", &[(mm(11.7), mm(8.0)), (mm(11.7), mm(12.0))]) }
    }

    #[test]
    fn a_padstacks_inner_copper_is_as_far_as_its_inner_shape_and_the_front_as_far_as_the_front() {
        use eda_model::padstack::{PadLayerShape, PadStack, PadStackMode};
        // The inner layers' shape is a 3 mm square: the track 1.7 mm from the centre is 0.1 mm from it (less the track's half width) -- under the 0.2 mm clearance.
        let stack = PadStack { mode: PadStackMode::FrontInnerBack, inner: Some(PadLayerShape::plain(PadShape::Rect, (mm(3.0), mm(3.0)))), ..Default::default() };
        let rt = |layer: &str| routing_of(vec![c_track(layer)], vec![]);
        let (d, m) = th_fixture(stack.clone(), Side::Top, rt("In1.Cu"));
        let f = fails(&d, &m, "routing_clearance");
        assert_eq!(f.len(), 1, "{f:?}");
        assert!(f[0].location.as_deref().is_some_and(|l| l.contains("J1.1")), "{f:?}");
        // The same track on the front, where the pad is the 1.6 mm circle, is 0.8 mm from it.
        let (d, m) = th_fixture(stack.clone(), Side::Top, rt("F.Cu"));
        assert!(fails(&d, &m, "routing_clearance").is_empty());
        // And on the back, whose shape is the pad's own as the stack leaves it.
        let (d, m) = th_fixture(stack, Side::Top, rt("B.Cu"));
        assert!(fails(&d, &m, "routing_clearance").is_empty());
        // A pad of one shape everywhere is the circle on every layer.
        let (d, m) = th_fixture(Default::default(), Side::Top, rt("In1.Cu"));
        assert!(fails(&d, &m, "routing_clearance").is_empty());
    }

    #[test]
    fn a_footprint_on_the_bottom_has_the_stacks_back_on_the_boards_front() {
        use eda_model::padstack::{PadLayerShape, PadStack, PadStackMode};
        // The pad's back is a 3 mm square; on the bottom side that is the board's F.Cu.
        let stack = PadStack { mode: PadStackMode::FrontInnerBack, back: Some(PadLayerShape::plain(PadShape::Rect, (mm(3.0), mm(3.0)))), ..Default::default() };
        // x is mirrored on the bottom: the track on the other side of the pad's origin is where the board's copper is.
        let at = |layer: &str| {
            let mut t = c_track(layer);
            for p in &mut t.pts {
                p.x = mm(20.0) - p.x;
            }
            routing_of(vec![t], vec![])
        };
        let (d, m) = th_fixture(stack.clone(), Side::Bottom, at("F.Cu"));
        assert_eq!(fails(&d, &m, "routing_clearance").len(), 1, "the back is on the board's front");
        let (d, m) = th_fixture(stack, Side::Bottom, at("B.Cu"));
        assert!(fails(&d, &m, "routing_clearance").is_empty(), "the pad's own shape is on the board's back");
    }

    #[test]
    fn a_padstacks_pieces_are_one_pad_to_the_connectivity_gate_and_one_finding_to_the_via_in_pad_gate() {
        use eda_model::padstack::{PadLayerShape, PadStack, PadStackMode};
        let stack = PadStack { mode: PadStackMode::FrontInnerBack, inner: Some(PadLayerShape::plain(PadShape::Rect, (mm(3.0), mm(3.0)))), back: Some(PadLayerShape::plain(PadShape::Oval, (mm(2.4), mm(1.0)))), ..Default::default() };
        // Pads 1 and 2 are on different nets, so no connectivity is asked; a via of net B in the pad's hole overlaps all three pieces: one finding.
        let via = Via { id: "vb".into(), net: "B".into(), at: Point { x: mm(10.0), y: mm(10.0) }, drill: mm(0.3), diameter: mm(0.6), from_layer: "F.Cu".into(), to_layer: "B.Cu".into() };
        let (d, m) = th_fixture(stack, Side::Top, routing_of(vec![], vec![via]));
        assert_eq!(fails(&d, &m, "routing_via_in_pad").len(), 1);
        assert!(fails(&d, &m, "routing_connectivity").is_empty());
    }

    #[test]
    fn a_layer_nothing_is_connected_to_has_no_copper_when_the_pad_removes_unused_layers() {
        use eda_model::padstack::{PadStack, UnconnectedLayers};
        let keep_ends = PadStack { unconnected: UnconnectedLayers::RemoveExceptStartAndEnd, ..Default::default() };
        // A net-C track right across the pad's place on the inner layer In1: a conflict while the pad has copper there, none once it is taken away.
        let across = |layer: &str| {
            let t = Track { id: "tc".into(), layer: layer.into(), ..track("C", &[(mm(9.0), mm(10.0)), (mm(11.0), mm(10.0))]) };
            routing_of(vec![t], vec![])
        };
        let (d, m) = th_fixture(PadStack::default(), Side::Top, across("In1.Cu"));
        assert_eq!(fails(&d, &m, "routing_clearance").len(), 1, "a pad that keeps every layer has copper under the track");
        let (d, m) = th_fixture(keep_ends.clone(), Side::Top, across("In1.Cu"));
        assert!(fails(&d, &m, "routing_clearance").is_empty(), "the unconnected inner layer has no copper");
        // The outer layers are kept ("Front, back and connected layers").
        let (d, m) = th_fixture(keep_ends.clone(), Side::Top, across("F.Cu"));
        assert_eq!(fails(&d, &m, "routing_clearance").len(), 1);
        // "Connected layers only" takes the outer ones away too.
        let only = PadStack { unconnected: UnconnectedLayers::RemoveAll, ..Default::default() };
        let (d, m) = th_fixture(only, Side::Top, across("F.Cu"));
        assert!(fails(&d, &m, "routing_clearance").is_empty());
        // A track of the pad's own net that ends in it on In1 connects the pad there: it has copper on that layer again, and the foreign track is a conflict.
        let own = Track { id: "tb".into(), layer: "In1.Cu".into(), ..track("B", &[(mm(10.0), mm(10.0)), (mm(10.0), mm(6.0))]) };
        let foreign = Track { id: "tc".into(), layer: "In1.Cu".into(), ..track("C", &[(mm(10.7), mm(9.0)), (mm(10.7), mm(11.0))]) };
        let (d, m) = th_fixture(keep_ends, Side::Top, routing_of(vec![own, foreign], vec![]));
        assert_eq!(fails(&d, &m, "routing_clearance").len(), 1, "{:?}", fails(&d, &m, "routing_clearance"));
    }

    #[test]
    fn rect_gap_and_seg_rect() {
        let p = |x, y| Point { x, y };
        let r = Rect(Nm::ZERO, Nm::ZERO, Nm::new(10), Nm::new(10));
        assert_eq!(r.gap(&Rect(Nm::new(13), Nm::ZERO, Nm::new(20), Nm::new(10))), 3.0);
        assert_eq!(seg_rect_dist(p(Nm::new(-5), Nm::new(5)), p(Nm::new(-2), Nm::new(5)), &r), 2.0);
        assert_eq!(seg_rect_dist(p(Nm::new(-5), Nm::new(5)), p(Nm::new(5), Nm::new(5)), &r), 0.0);
    }
}
