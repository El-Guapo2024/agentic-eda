//! Boards from `design.json`, and routes back into it.
//!
//! A placed design -- its footprints' pads, its nets, its stackup and
//! rules -- becomes the board FreeRouting builds from the Specctra DSN
//! KiCad would write for it: micrometres at resolution 10, so a board unit
//! is 0.1 µm. [`to_dsn`] writes that DSN, so FreeRouting itself can be
//! asked what board it makes of a design; the parity tests hold
//! [`board_from_design`] to its answer, field for field.
//!
//! Each placed footprint becomes an image of its own with its pads already
//! in board coordinates, placed at the origin: rotation and side are the
//! model's own transform, the one every other stage uses, and FreeRouting
//! is left nothing to turn or mirror.
//!
//! The board is the one the routing gates judge, so what the router makes
//! of it passes them: every pad is the rectangle the gates measure it by,
//! the outline keeps copper the gates' edge clearance away, so does each
//! cutout of the board (a hole of the Edge.Cuts outline, a keep-out on every
//! signal layer as KiCad's own export writes it: `board_cutouts`), the strips
//! between adjacent fine-pitch SMD pads of a part are keep-outs, as the
//! gates want them, and traces keep their class's width into narrow pins. Silkscreen
//! (a reference designator's label) is no obstacle: KiCad's Specctra
//! export (`specctra_export.cpp`) writes keep-outs only for copper-less
//! holes, rule areas and the board's cutouts, never for text. Every clearance carries a small margin for the
//! rounding to whole µm on the way back.

use eda_model::units::Nm;
use std::collections::BTreeMap;
use std::fmt::Write as _;

use eda_model::footprint::{placed_pad_of, PlacedPad};
use eda_model::outline::MAX_ERROR_NM;
use eda_model::ir::{Design, FootprintInstance, Point as IrPoint, RoutingSection, Track, Via as IrVia};
use eda_model::{BoardRules, ConstraintModel};

use crate::autoroute::batch::{autoroute_item, autoroute_passes, autoroute_passes_with, pass_items, remove_pass_tails, PassSummary, RouteResult};
use crate::autoroute::optimize::{optimize_board, OptSummary};
use crate::board::PadShape;
use crate::board::AreaShape;
use crate::geometry::{Circle, Direction, FloatPoint, IntBox, IntPoint, Line, PolygonShape, Polyline, PolylineArea, PolylineShape, TileShape};
use crate::model::{AreaKind, AutorouteSettings, Board, ExitRestriction, FixedState, Item, ItemKind, Layer, Net, NetClass, Padstack, Rules, ViaInfo};
use crate::routing::RoutingBoard;
use crate::rules::ClearanceMatrix;

/// Board units per micrometre: FreeRouting's unit here is the DSN's `(resolution um 10)`, a tenth of a micrometre.
pub const UNITS_PER_UM: i64 = 10;

/// Nanometres in a board unit.
pub const NM_PER_UNIT: i64 = 100;

/// A design length (nm) in board units, to the nearest.
fn units(nm: Nm) -> i64 {
    let nm = nm.get();
    let q = nm.abs() / NM_PER_UNIT + i64::from(nm.abs() % NM_PER_UNIT >= NM_PER_UNIT / 2);
    nm.signum() * q
}

/// `Limits.CRIT_INT`: FreeRouting scales down a board reaching a fifth of it.
const CRIT_INT: i64 = 33_554_432;

/// `BoardOutline.HALF_WIDTH`.
const OUTLINE_HALF_WIDTH: i64 = 100;

/// Added to every clearance, board units (2 um): the routing gates allow nothing under their rule, and a route's corners come back from
/// FreeRouting's floating point rounded to the design's grid. The design's grid is a nanometre now, where it was a micrometre when this
/// margin was chosen; it is kept, as the DSN it is written into is what the FreeRouting dumps in `tests/design` were made from.
const ROUNDING_MARGIN: i64 = 2 * UNITS_PER_UM;

/// The copper-to-edge clearance the routing gate holds a board to, nm.
const EDGE_CLEARANCE_NM: Nm = Nm::new(500_000);

/// Passes of rescue for what FreeRouting's own passes leave, each search
/// keeping [`RESCUE_MARGIN`] more room round the trace than it needs.
const RESCUE_PASSES: i32 = 10;

/// Board units: 5 µm. FreeRouting's search can take a gap with no room to
/// spare that its insertion then refuses, and in batch it takes the same
/// gap every pass; a micrometre to spare is not enough to stop it.
const RESCUE_MARGIN: i64 = 50;

/// How much dearer a trace is on an outer layer carrying a pour. Each one
/// there cuts the plane; kept small, so a net with nowhere else to go
/// still gets through.
const POUR_LAYER_COST_FACTOR: f64 = 2.0;

/// How much dearer a poured net's traces are off its pour's layer, while
/// it goes first: that copper is the plane's backbone.
const POUR_NET_OFF_LAYER_FACTOR: f64 = 4.0;

/// How far a strip between two pads stops short of each, nm. A keep-out
/// meeting a pad edge to edge leaves FreeRouting's rooms beside the pad
/// degenerate, and the pad's own net cannot get out; a foreign trace fits
/// no better through the sliver left, which lies within the pad's
/// clearance.
const STRIP_INSET_NM: Nm = Nm::new(5_000);

/// A pad's copper about its centre, in board units, as a DSN padstack
/// writes it and FreeRouting keeps it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PadForm {
    /// `(rect ...)`, kept as an `IntBox`: every pin, as the rectangle the
    /// routing gates measure clearance to, round or rounded corners and
    /// all.
    Box { half_w: i64, half_h: i64 },
    /// `(circle ...)`, kept as a `Circle`: the via.
    Circle { radius: i64 },
}

impl PadForm {
    /// The shape FreeRouting keeps, about the origin.
    fn shape(&self) -> PadShape {
        match *self {
            PadForm::Box { half_w, half_h } => PadShape::Box(IntBox::new(-half_w, -half_h, half_w, half_h)),
            PadForm::Circle { radius } => PadShape::Circle(Circle::new(IntPoint::new(0, 0), radius)),
        }
    }

    /// Part of its padstack's name.
    fn name(&self) -> String {
        match *self {
            PadForm::Box { half_w, half_h } => format!("Rect_{}x{}", 2 * half_w, 2 * half_h),
            PadForm::Circle { radius } => format!("Round_{}", 2 * radius),
        }
    }

    /// Its DSN `shape` on `layer`.
    fn dsn(&self, layer: &str) -> String {
        match *self {
            PadForm::Box { half_w, half_h } => format!("(rect {layer} {} {} {} {})", um(-half_w), um(-half_h), um(half_w), um(half_h)),
            PadForm::Circle { radius } => format!("(circle {layer} {})", um(2 * radius)),
        }
    }
}

/// `Shape.max_width`, per form.
fn max_width(shape: &PadShape) -> f64 {
    match shape {
        PadShape::Circle(c) => (2 * c.radius) as f64,
        PadShape::Box(b) => TileShape::Box(*b).max_width(),
        PadShape::Octagon(o) => TileShape::Octagon(*o).max_width(),
        PadShape::Polygon(s) => TileShape::Simplex(s.clone()).max_width(),
    }
}

/// Board units as DSN micrometres.
fn um(units: i64) -> String {
    let sign = if units < 0 { "-" } else { "" };
    let (whole, tenths) = (units.abs() / UNITS_PER_UM, units.abs() % UNITS_PER_UM);
    if tenths == 0 {
        format!("{sign}{whole}")
    } else {
        format!("{sign}{whole}.{tenths}")
    }
}

/// A DSN name, quoted.
fn quoted(s: &str) -> String {
    format!("\"{s}\"")
}

/// A pin of a placed footprint.
struct PlanPin {
    /// Its pad number.
    number: String,
    /// Its name in its image: the pad number, made unique.
    name: String,
    /// Centre, board units.
    center: IntPoint,
    /// Index into [`Plan::padstacks`].
    padstack: usize,
    /// Index into [`Plan::nets`].
    net: Option<usize>,
    /// Its copper as the model has it, the gates' measure.
    geom: PlacedPad,
}

struct PlanComponent {
    reference: String,
    pins: Vec<PlanPin>,
}

struct PlanPadstack {
    name: String,
    form: PadForm,
    from_layer: usize,
    to_layer: usize,
}

struct PlanNet {
    name: String,
    /// Index into [`Plan::classes`].
    class: usize,
    /// Poured on a layer: FreeRouting's plane.
    plane: bool,
}

/// A copper pour: its net flooded over the whole board on one layer.
struct PlanPlane {
    /// Index into [`Plan::nets`].
    net: usize,
    layer: usize,
}

struct PlanClass {
    name: String,
    /// Board units.
    half_width: i64,
    /// Board units, the rounding margin in (same scale as `Plan::clearance`).
    /// This class's own clearance -- to itself and to every other class's
    /// copper alike. Equal to `Plan::clearance` for a class with no
    /// override, which is the overwhelming majority: only an "escape"
    /// class asking for less room than the board default gives this a
    /// different value.
    clearance: i64,
}

/// A copper zone of the design on one of its copper layers, as KiCad's
/// Specctra export writes it (`specctra_export.cpp`, "zones (not keepout
/// areas) become wiring polygons"): a `(wire (polygon ..) (net ..) (type
/// protect))` of its net, the outline its polygon and the outline less the
/// fill its `(window ..)`s. FreeRouting reads that as a conduction area of
/// the net, user fixed (`Wiring.read_wire_scope`, `calc_fixed`): the net's
/// pads touching it are connected by it. Here it is also an obstacle to the
/// other nets by default ([`eda_model::RoutingTuning::zones_are_obstacles`],
/// FreeRouting's "ignore conduction areas" switched off, which FreeRouting's
/// own default leaves on): a signal crossing a power pour cuts it into
/// islands (dog-board finding 12). Off, other nets cross it and the fill
/// flows round them.
struct PlanZone {
    /// Index into [`Plan::nets`].
    net: usize,
    layer: usize,
    /// nm, closed.
    outline: Vec<IrPoint>,
    /// nm, each closed: the zone's own holes, then the windows of its fill.
    holes: Vec<Vec<IrPoint>>,
    /// On a layer typed `power`: the layer's plane -- its net routed as a
    /// plane net, an inner layer taken out of routing.
    plane: bool,
}

/// What a rule area keeps out, as KiCad's export types its keep-out
/// (`specctra_export.cpp`, "zones flagged keepout areas become keepout").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RuleAreaKind {
    /// `keepout`: tracks and vias, and a rule area keeping out neither.
    Keepout,
    /// `via_keepout`.
    Via,
    /// `wire_keepout`: FreeRouting reads it as a plain keep-out.
    Wire,
}

impl RuleAreaKind {
    fn dsn(self) -> &'static str {
        match self {
            RuleAreaKind::Keepout => "keepout",
            RuleAreaKind::Via => "via_keepout",
            RuleAreaKind::Wire => "wire_keepout",
        }
    }
}

/// A rule area of the design on one of its copper layers: a keep-out of
/// its outline less its holes, with no clearance class of its own.
struct PlanRuleArea {
    kind: RuleAreaKind,
    layer: usize,
    /// nm, closed.
    outline: Vec<IrPoint>,
    /// nm, each closed.
    holes: Vec<Vec<IrPoint>>,
}

/// The windows of the zones' fills, by `(zone id, layer)`: each zone's
/// outline less its fill on that layer, nm rings -- what KiCad's export
/// writes as the zone wire's `(window ..)`s. A zone with no entry has no
/// fill known, and is its outline.
pub type ZoneWindows = BTreeMap<(String, String), Vec<Vec<IrPoint>>>;

/// A staged run of the router: route a chosen set of nets on the board as
/// it stands, its existing copper kept, and hand back only what changed.
///
/// The existing tracks and vias go to the router as the DSN's wiring does
/// (`specctra_export.cpp`, `SPECCTRA_DB::FromBOARD`: each track a `wire`,
/// each via a `via`, a locked one `(type fix)`, the rest `(type route)`),
/// read as FreeRouting's `Wiring.read_wire_scope` reads them: a fixed one
/// user fixed (`FixedState.USER_FIXED`), which the autorouter neither rips
/// up nor moves, a free one unfixed. Which are free is the caller's choice:
/// a rip-up window round the missing connections, or the stage's own nets.
///
/// Only the stage's nets are routed, as FreeRouting's "autoroute selection"
/// routes only the selected items (`SelectedItemState.autoroute`): every
/// other net's pads and copper stay obstacles. A net outside the stage that
/// is not finished when the run starts is set aside for the run, its class
/// ignored by the autorouter (`NetClass.is_ignored_by_autorouter`), so the
/// run does not take it up; one that is finished is routed again only if the
/// run rips some of its free copper up.
///
/// KiCad has no staged autoroute of its own; its "Route Selected" and
/// FreeRouting's GUI selection are the nearest.
#[derive(Debug, Clone, Default)]
pub struct Stage {
    /// The nets to route; `None` for every net.
    pub nets: Option<std::collections::BTreeSet<String>>,
    /// The ids of the existing tracks and vias the router may rip up and
    /// route again; every other one is fixed.
    pub free_tracks: std::collections::BTreeSet<String>,
    pub free_vias: std::collections::BTreeSet<String>,
    /// Nets routed at a width of their own (nm), in place of their class's:
    /// a sense tap on a power net. Each is a class of its own for the run,
    /// with its class's clearance; the via stays the board's.
    pub width_override: BTreeMap<String, Nm>,
}

/// What a staged run changed: the copper it laid, and the ids of the
/// existing tracks and vias it ripped up. Every other track and via is as
/// it was, id and all.
#[derive(Debug, Clone, Default)]
pub struct StageResult {
    pub added_tracks: Vec<Track>,
    pub added_vias: Vec<IrVia>,
    pub removed_tracks: Vec<String>,
    pub removed_vias: Vec<String>,
}

/// A piece of the board's existing copper: a track, or a piece of one cut
/// where another of its net's tracks ends on it or one of its vias stands
/// on it, as FreeRouting's `insert_trace` normalizes a wire it reads; or a
/// via.
struct PlanWire {
    /// The design's track or via id; the pieces of a track share it.
    id: String,
    /// Index into [`Plan::nets`]; `None` for copper on no net the router
    /// knows, an obstacle to every net.
    net: Option<usize>,
    kind: PlanWireKind,
    /// User fixed: the autorouter neither rips it up nor moves it.
    fixed: bool,
}

enum PlanWireKind {
    /// Its layer, half width and corners, board units.
    Trace { layer: usize, half_width: i64, corners: Vec<IntPoint> },
    /// Its centre, board units, and its stack, an index into
    /// [`Plan::wiring_vias`].
    Via { center: IntPoint, padstack: usize },
}

/// The board's tracks and vias as a staged run's wiring, and the stacks of
/// its vias. A track (an arc as the tessellation `pts` holds) is cut at
/// every point where another track of its net on its layer ends, or a via of
/// its net stands, on it -- within its half width, the cut at that point --
/// so that every junction is a corner FreeRouting's contacts find
/// (`Trace.get_normal_contacts` takes only trace ends and drill centres).
fn plan_wiring(design: &Design, rules: &BoardRules, nets: &[PlanNet], stage: &Stage) -> (Vec<PlanWire>, Vec<PlanPadstack>) {
    let Some(routing) = design.routing.as_ref() else { return (Vec::new(), Vec::new()) };
    let net_of = |name: &str| if name.is_empty() { None } else { nets.iter().position(|n| n.name == name) };
    let layer_of = |name: &str| rules.layers.iter().position(|l| l == name);
    let ip = |p: &IrPoint| IntPoint::new(units(p.x), units(p.y));
    // The junction points, by (net, layer).
    let mut ends: BTreeMap<(Option<usize>, usize), Vec<IntPoint>> = BTreeMap::new();
    for t in &routing.tracks {
        let (Some(layer), (Some(a), Some(b))) = (layer_of(&t.layer), (t.pts.first(), t.pts.last())) else { continue };
        let e = ends.entry((net_of(&t.net), layer)).or_default();
        e.push(ip(a));
        e.push(ip(b));
    }
    let mut wiring_vias: Vec<PlanPadstack> = Vec::new();
    let mut vias = Vec::new();
    for v in &routing.vias {
        let (Some(from), Some(to)) = (layer_of(&v.from_layer), layer_of(&v.to_layer)) else { continue };
        let (from, to) = (from.min(to), from.max(to));
        let radius = units(v.diameter) / 2;
        let name = format!("Via[{from}-{to}]_{}:{}_um", um(units(v.diameter)), um(units(v.drill)));
        let padstack = match wiring_vias.iter().position(|p| p.name == name) {
            Some(i) => i,
            None => {
                wiring_vias.push(PlanPadstack { name, form: PadForm::Circle { radius }, from_layer: from, to_layer: to });
                wiring_vias.len() - 1
            }
        };
        let net = net_of(&v.net);
        for l in from..=to {
            ends.entry((net, l)).or_default().push(ip(&v.at));
        }
        vias.push(PlanWire { id: v.id.clone(), net, kind: PlanWireKind::Via { center: ip(&v.at), padstack }, fixed: !stage.free_vias.contains(&v.id) });
    }
    let mut wiring = Vec::new();
    for t in &routing.tracks {
        let Some(layer) = layer_of(&t.layer) else { continue };
        let net = net_of(&t.net);
        let half_width = units(t.width) / 2;
        let pts: Vec<IntPoint> = t.pts.iter().map(ip).collect();
        let junctions = ends.get(&(net, layer)).map_or(&[][..], |v| v.as_slice());
        let mut piece = vec![pts[0]];
        let mut pieces = Vec::new();
        for w in pts.windows(2) {
            let (a, b) = (w[0], w[1]);
            let mut cuts: Vec<(f64, IntPoint)> = junctions.iter().filter(|&&p| p != a && p != b).filter_map(|&p| interior_param(a, b, p, half_width).map(|u| (u, p))).collect();
            cuts.sort_by(|x, y| x.0.total_cmp(&y.0));
            cuts.dedup_by(|x, y| x.1 == y.1);
            for (_, p) in cuts {
                piece.push(p);
                pieces.push(std::mem::replace(&mut piece, vec![p]));
            }
            piece.push(b);
        }
        pieces.push(piece);
        let fixed = !stage.free_tracks.contains(&t.id);
        for mut corners in pieces {
            corners.dedup();
            // A piece too short to be a trace (its corners merged) is left out, as FreeRouting's `insert_trace` drops it.
            if Polyline::from_points(&corners).corner_count() >= 2 {
                wiring.push(PlanWire { id: t.id.clone(), net, kind: PlanWireKind::Trace { layer, half_width, corners }, fixed });
            }
        }
    }
    // The DSN's order: the wires, then the vias.
    wiring.extend(vias);
    (wiring, wiring_vias)
}

/// Where `p` lies along the segment `a`-`b` (0 at `a`, 1 at `b`), if it is
/// within `tolerance` of the segment strictly between its ends.
fn interior_param(a: IntPoint, b: IntPoint, p: IntPoint, tolerance: i64) -> Option<f64> {
    let (dx, dy) = ((b.x - a.x) as f64, (b.y - a.y) as f64);
    let len2 = dx * dx + dy * dy;
    if len2 == 0.0 {
        return None;
    }
    let u = ((p.x - a.x) as f64 * dx + (p.y - a.y) as f64 * dy) / len2;
    if u <= 0.0 || u >= 1.0 {
        return None;
    }
    let (qx, qy) = (a.x as f64 + u * dx, a.y as f64 + u * dy);
    let d = ((p.x as f64 - qx).powi(2) + (p.y as f64 - qy).powi(2)).sqrt();
    (d <= tolerance.max(1) as f64).then_some(u)
}

/// A ring closed, as the DSN writes a polygon.
fn closed(ring: &[IrPoint]) -> Vec<IrPoint> {
    let mut r = ring.to_vec();
    if r.len() >= 2 && r.first() != r.last() {
        r.push(r[0]);
    }
    r
}

/// A keep-out for traces and vias on one layer: the strip between two SMD
/// pads of one footprint. µm, `(x0, y0, x1, y1)`.
struct PlanKeepout {
    layer: usize,
    rect: (Nm, Nm, Nm, Nm),
}

/// The board's cutouts: the holes of the outline `placement.outline`
/// summarises, as `BOARD::GetBoardPolygonOutlines` (`pcbnew/board.cpp`)
/// makes it of Edge.Cuts -- the board's own Edge.Cuts and the placed
/// footprints' ([`eda_drc::outline::board_outline_with`]) -- each a closed
/// ring, nm. The boundary itself stays `placement.outline`: the holes of
/// any other, disjoint outline lie outside it.
///
/// KiCad's export gives FreeRouting the same: `SPECCTRA_DB::fillBOUNDARY`
/// (`specctra_export.cpp`) writes the outline as the boundary and "emit[s]
/// a signal layers keepout for every interior polygon left", `(keepout ""
/// (polygon signal 0 ..))`, which FreeRouting's reader puts on every
/// signal layer as an obstacle area. A board whose Edge.Cuts are its
/// polygon alone has none.
fn board_cutouts(design: &Design, model: &ConstraintModel) -> Vec<Vec<IrPoint>> {
    let mut holes = eda_drc::outline::board_outline_with(design, Some(model), true).main_holes();
    holes.retain(|h| h.len() >= 3);
    for h in &mut holes {
        // Closed, as `fillBOUNDARY` closes it ("Close polygon").
        if h.first() != h.last() {
            h.push(h[0]);
        }
    }
    holes
}

/// The strips between the facing edges of adjacent fine-pitch SMD pads of
/// one footprint, µm: a track threading between two fine-pitch pins is
/// what the `routing_between_smd_pads` gate sends back. Only pairs closer
/// than [`eda_model::footprint::FINE_PITCH_NM`] centre to centre have one
/// (IC pins at 0.5 mm pitch, not a passive's two pads): elsewhere the
/// clearance rules alone decide whether a track fits between pads, as in
/// KiCad, whose Specctra export writes no such keep-out. Pairs with a
/// third pad between them, or further apart than `max_gap`, have none;
/// through-hole rows are left open. Each stops [`STRIP_INSET_NM`] short of
/// the pads.
fn pad_gap_strips(pads: &[PlacedPad], max_gap: Nm) -> Vec<(Nm, Nm, Nm, Nm)> {
    let smd: Vec<&PlacedPad> = pads.iter().filter(|p| !p.through_hole).collect();
    let rects: Vec<(Nm, Nm, Nm, Nm)> = smd.iter().map(|p| (p.center.x - p.size.0 / 2, p.center.y - p.size.1 / 2, p.center.x + p.size.0 / 2, p.center.y + p.size.1 / 2)).collect();
    let mut strips = Vec::new();
    for i in 0..rects.len() {
        for j in i + 1..rects.len() {
            if !eda_model::footprint::fine_pitch(smd[i].center, smd[j].center) {
                continue;
            }
            let (ra, rb) = (rects[i], rects[j]);
            let (ox0, ox1) = (ra.0.max(rb.0), ra.2.min(rb.2));
            let (oy0, oy1) = (ra.1.max(rb.1), ra.3.min(rb.3));
            // Between the facing edges, as wide as the pads share.
            let d = STRIP_INSET_NM;
            let (strip, inset) = if oy1 > oy0 && (ra.2 <= rb.0 || rb.2 <= ra.0) {
                let (gx0, gx1) = if ra.2 <= rb.0 { (ra.2, rb.0) } else { (rb.2, ra.0) };
                if gx1 - gx0 > max_gap {
                    continue;
                }
                ((gx0, oy0, gx1, oy1), (gx0 + d, oy0, gx1 - d, oy1))
            } else if ox1 > ox0 && (ra.3 <= rb.1 || rb.3 <= ra.1) {
                let (gy0, gy1) = if ra.3 <= rb.1 { (ra.3, rb.1) } else { (rb.3, ra.1) };
                if gy1 - gy0 > max_gap {
                    continue;
                }
                ((ox0, gy0, ox1, gy1), (ox0, gy0 + d, ox1, gy1 - d))
            } else {
                continue;
            };
            let crosses_other = rects.iter().enumerate().any(|(k, o)| k != i && k != j && o.0 < strip.2 && o.2 > strip.0 && o.1 < strip.3 && o.3 > strip.1);
            // A gap no wider than the insets leaves nothing to keep out.
            if !crosses_other && inset.0 < inset.2 && inset.1 < inset.3 {
                strips.push(inset);
            }
        }
    }
    strips
}

/// The pads of `fp` in board space, sorted by number as [`eda_model::footprint::placed_pads`]
/// sorts them, each with the copper layer of an SMD pad: its own, from its
/// layer set, not its footprint's side. A front footprint's pad drawn
/// `(layers "B.Cu" ...)` (an exposed pad's back-side copper, a card edge's
/// back fingers) is on the back layer, as KiCad's `specctra_export.cpp`
/// builds each padstack from `PAD::GetLayerSet()`. The layer of a
/// through-hole pad is unused.
fn pads_with_layer(model: &ConstraintModel, part: &eda_model::Part, fp: &FootprintInstance, layer_count: usize) -> Option<Vec<(PlacedPad, usize)>> {
    let footprint = model.footprint_of(part)?;
    let mut pads: Vec<(PlacedPad, usize)> =
        footprint.pads.iter().map(|p| (placed_pad_of(fp, p), if p.on_back(fp.side) { layer_count - 1 } else { 0 })).collect();
    pads.sort_by(|a, b| a.0.number.cmp(&b.0.number));
    Some(pads)
}

/// The board of a design as the DSN writes it, in the order FreeRouting
/// reads it: shared by [`to_dsn`] and [`board_from_design`], so the two
/// cannot drift apart.
struct Plan {
    layers: Vec<String>,
    /// nm, closed.
    outline: Vec<IrPoint>,
    /// The board's cutouts, the holes of the outline (nm, each closed): a
    /// keep-out on every signal layer, as KiCad's export writes them.
    cutouts: Vec<Vec<IrPoint>>,
    /// In placement order.
    components: Vec<PlanComponent>,
    /// The pins' stacks by name, then the via's.
    padstacks: Vec<PlanPadstack>,
    /// The nets with a placed pin, in the model's order.
    nets: Vec<PlanNet>,
    /// The classes with a net: the default class, then the rules' own.
    classes: Vec<PlanClass>,
    /// In the order the DSN lists them: by footprint, its pad strips.
    keepouts: Vec<PlanKeepout>,
    /// The rule areas, per copper layer each is on, in the design's order:
    /// after the keep-outs, as KiCad writes them after the footprints'.
    rule_areas: Vec<PlanRuleArea>,
    /// The pours whose net has a placed pin, in the rules' order.
    planes: Vec<PlanPlane>,
    /// The design's copper zones whose net has a placed pin (or none), per
    /// copper layer each is on, in the design's order: the DSN's wiring.
    zones: Vec<PlanZone>,
    /// The design's zones are obstacles to other nets
    /// ([`eda_model::RoutingTuning::zones_are_obstacles`]).
    zones_are_obstacles: bool,
    /// A staged run's existing copper, read last as the DSN's wiring is:
    /// see [`Stage`]. Empty when the run routes the board afresh.
    wiring: Vec<PlanWire>,
    /// The stacks of the existing vias, by diameter and layer span, after
    /// the router's own via in the board's padstack list.
    wiring_vias: Vec<PlanPadstack>,
    /// A staged run's nets to route, by index into [`Plan::nets`]; `None`
    /// routes every net.
    stage_nets: Option<Vec<usize>>,
    /// Board units.
    track_half_width: i64,
    /// Between copper, from copper to the outline's, and from copper to a
    /// keep-out; board units, the rounding margin in.
    clearance: i64,
    edge_clearance: i64,
    keepout_clearance: i64,
    /// From copper to a cutout's rim, board units, the rounding margin in.
    cutout_clearance: i64,
}

impl Plan {
    fn of(design: &Design, model: &ConstraintModel, rules: &BoardRules) -> Result<Plan, String> {
        Plan::of_with(design, model, rules, None, None)
    }

    fn of_with(design: &Design, model: &ConstraintModel, rules: &BoardRules, windows: Option<&ZoneWindows>, stage: Option<&Stage>) -> Result<Plan, String> {
        let placement = design.placement.as_ref().ok_or("the design has no placement")?;
        let layer_count = rules.layers.len();
        if layer_count == 0 {
            return Err("the board has no copper layers".into());
        }
        for pour in &rules.pours {
            if !rules.layers.contains(&pour.layer) {
                return Err(format!("the {} pour names layer {}, which is not in the stackup {:?}", pour.net, pour.layer, rules.layers));
            }
        }
        if rules.track_width <= Nm::ZERO || rules.clearance < Nm::ZERO || rules.via_diameter <= Nm::ZERO {
            return Err(format!("unusable rules: track {} clearance {} via {} nm", rules.track_width, rules.clearance, rules.via_diameter));
        }
        let mut outline = placement.outline.clone();
        if outline.len() < 3 {
            return Err("the board outline has fewer than 3 corners".into());
        }
        if outline.first() != outline.last() {
            outline.push(outline[0]);
        }
        let cutouts = board_cutouts(design, model);
        let mut pin_nets: BTreeMap<&str, &str> = BTreeMap::new();
        for net in &model.nets {
            for pin in &net.pins {
                pin_nets.insert(pin.as_str(), net.name.as_str());
            }
        }
        let net_index: BTreeMap<&str, usize> = model.nets.iter().enumerate().map(|(i, n)| (n.name.as_str(), i)).collect();
        // The pads, with their stacks by key for now.
        let mut stacks: BTreeMap<String, (PadForm, usize, usize)> = BTreeMap::new();
        // Each pin with its stack's key; its stack's number and its net's
        // are settled once all are known.
        let mut placed: Vec<(String, Vec<(PlanPin, String)>)> = Vec::new();
        let mut max_coor = outline.iter().map(|p| p.x.abs().max(p.y.abs())).max().unwrap_or(Nm::ZERO);
        let (bx0, by0) = (outline.iter().map(|p| p.x).min().unwrap(), outline.iter().map(|p| p.y).min().unwrap());
        let (bx1, by1) = (outline.iter().map(|p| p.x).max().unwrap(), outline.iter().map(|p| p.y).max().unwrap());
        let mut keepouts = Vec::new();
        let mut keep_out = |layer: usize, (x0, y0, x1, y1): (Nm, Nm, Nm, Nm)| {
            // Clipped to the board: the gates look at nothing beyond it.
            let rect = (x0.max(bx0), y0.max(by0), x1.min(bx1), y1.min(by1));
            if rect.0 < rect.2 && rect.1 < rect.3 {
                keepouts.push(PlanKeepout { layer, rect });
            }
        };
        for fp in &placement.footprints {
            let part = model.part(&fp.id).ok_or_else(|| format!("placed footprint {} has no part in the model", fp.id))?;
            let pads = pads_with_layer(model, part, fp, layer_count).ok_or_else(|| format!("no footprint geometry for {}", fp.id))?;
            // The strips between adjacent SMD pads of one copper layer: a
            // front part's B.Cu pad has no gap to keep with its F.Cu pads.
            for side_layer in [0, layer_count - 1] {
                let on_layer: Vec<PlacedPad> = pads.iter().filter(|(p, l)| !p.through_hole && *l == side_layer).map(|(p, _)| p.clone()).collect();
                for strip in pad_gap_strips(&on_layer, rules.tuning.between_pads_max_gap_nm) {
                    keep_out(side_layer, strip);
                }
                if layer_count == 1 {
                    break;
                }
            }
            let mut seen: BTreeMap<String, usize> = BTreeMap::new();
            let mut pins = Vec::new();
            for (pad, smd_layer) in pads {
                // Pad numbers repeat (a split thermal pad) or are empty
                // (a mounting hole): KiCad's `@n` makes them unique.
                let count = seen.entry(pad.number.clone()).or_insert(0);
                let name = if *count == 0 && !pad.number.is_empty() { pad.number.clone() } else { format!("{}@{count}", pad.number) };
                *count += 1;
                let (from, to) = if pad.through_hole { (0, layer_count - 1) } else { (smd_layer, smd_layer) };
                let form = PadForm::Box { half_w: units(pad.size.0) / 2, half_h: units(pad.size.1) / 2 };
                let span = if from == to { rules.layers[from].clone() } else { format!("{}-{}", rules.layers[from], rules.layers[to]) };
                let key = format!("{}[{span}]", form.name());
                stacks.insert(key.clone(), (form, from, to));
                let net = pin_nets.get(format!("{}.{}", fp.id, pad.number).as_str()).and_then(|n| net_index.get(n).copied());
                max_coor = max_coor.max(pad.center.x.abs()).max(pad.center.y.abs());
                let center = IntPoint::new(units(pad.center.x), units(pad.center.y));
                pins.push((PlanPin { number: pad.number.clone(), name, center, padstack: 0, net, geom: pad.clone() }, key));
            }
            placed.push((fp.id.clone(), pins));
        }
        if 5 * units(max_coor) >= CRIT_INT {
            return Err(format!("the board reaches {max_coor} nm, past what FreeRouting holds unscaled"));
        }
        let mut padstacks: Vec<PlanPadstack> = stacks.iter().map(|(name, &(form, from_layer, to_layer))| PlanPadstack { name: name.clone(), form, from_layer, to_layer }).collect();
        let stack_no: BTreeMap<&str, usize> = stacks.keys().enumerate().map(|(i, k)| (k.as_str(), i)).collect();
        padstacks.push(PlanPadstack {
            name: format!("Via[0-{}]_{}:{}_um", layer_count - 1, um(units(rules.via_diameter)), um(units(rules.via_drill))),
            form: PadForm::Circle { radius: units(rules.via_diameter) / 2 },
            from_layer: 0,
            to_layer: layer_count - 1,
        });
        // The nets with a placed pin, and the classes with a net: the
        // default one first, as KiCad writes it.
        let mut used = vec![false; model.nets.len()];
        for (_, pins) in &placed {
            for (pin, _) in pins {
                if let Some(n) = pin.net {
                    used[n] = true;
                }
            }
        }
        let class_of = |name: &str| rules.net_classes.iter().position(|c| c.matches(name)).map_or(0, |i| i + 1);
        let mut class_used = vec![false; rules.net_classes.len() + 1];
        for (i, net) in model.nets.iter().enumerate() {
            if used[i] {
                class_used[class_of(&net.name)] = true;
            }
        }
        let mut class_no = vec![usize::MAX; class_used.len()];
        let mut classes = Vec::new();
        for (c, &u) in class_used.iter().enumerate() {
            if !u {
                continue;
            }
            class_no[c] = classes.len();
            let (name, width, clearance_nm) = match c {
                0 => ("kicad_default".to_string(), rules.track_width, rules.clearance),
                _ => {
                    let nc = &rules.net_classes[c - 1];
                    (format!("class_{c}"), nc.track_width.unwrap_or(rules.track_width), nc.clearance.unwrap_or(rules.clearance))
                }
            };
            if width <= Nm::ZERO {
                return Err(format!("net class {name} has track width {width} nm"));
            }
            if clearance_nm < Nm::ZERO {
                return Err(format!("net class {name} has clearance {clearance_nm} nm"));
            }
            classes.push(PlanClass { name, half_width: units(width) / 2, clearance: units(clearance_nm) + ROUNDING_MARGIN });
        }
        // Nets by number: FreeRouting makes a plane's net as it reads the
        // plane, before the netlist, so poured nets come first.
        let poured = |name: &str| rules.pours.iter().any(|p| p.net == name);
        let mut order: Vec<usize> = Vec::new();
        for pour in &rules.pours {
            if let Some(i) = model.nets.iter().position(|n| n.name == pour.net) {
                if used[i] && !order.contains(&i) {
                    order.push(i);
                }
            }
        }
        let rest: Vec<usize> = (0..model.nets.len()).filter(|&i| used[i] && !order.contains(&i)).collect();
        order.extend(rest);
        let mut net_no = vec![usize::MAX; model.nets.len()];
        let mut nets = Vec::new();
        for i in order {
            let net = &model.nets[i];
            net_no[i] = nets.len();
            nets.push(PlanNet { name: net.name.clone(), class: class_no[class_of(&net.name)], plane: poured(&net.name) });
        }
        // The design's zones, as KiCad's export walks `BOARD::Zones()`: the
        // board's own, not those inside a footprint; each on the copper
        // layers of its set, in stackup order.
        let board_zones: Vec<&eda_model::ir::Zone> =
            design.routing.as_ref().map_or(&[][..], |r| r.zones.as_slice()).iter().filter(|z| z.parent_footprint.is_none() && z.outline.len() >= 3).collect();
        let copper_layers = |z: &eda_model::ir::Zone| -> Vec<usize> { (0..layer_count).filter(|&l| z.is_on_layer(&rules.layers[l])).collect() };
        let mut rule_areas = Vec::new();
        for z in board_zones.iter().filter(|z| z.is_rule_area) {
            let kind = match (z.keepout_vias, z.keepout_tracks) {
                (true, true) => RuleAreaKind::Keepout,
                (true, false) => RuleAreaKind::Via,
                (false, true) => RuleAreaKind::Wire,
                (false, false) => RuleAreaKind::Keepout,
            };
            for layer in copper_layers(z) {
                rule_areas.push(PlanRuleArea { kind, layer, outline: closed(&z.outline), holes: z.holes.iter().filter(|h| h.len() >= 3).map(|h| closed(h)).collect() });
            }
        }
        // A zone with no net is on a net of its own, `@:no_net_N`, as KiCad
        // names it; one on a net with no placed pin has no net FreeRouting
        // knows, and is passed over as the reader passes it over.
        let mut zones = Vec::new();
        let mut netless = 0;
        if class_no[0] == usize::MAX && board_zones.iter().any(|z| !z.is_rule_area && z.net.is_empty() && !copper_layers(z).is_empty()) {
            // The no-net nets are in the default class, which may have had
            // no net before them.
            class_no[0] = classes.len();
            classes.push(PlanClass { name: "kicad_default".to_string(), half_width: units(rules.track_width) / 2, clearance: units(rules.clearance) + ROUNDING_MARGIN });
        }
        for z in board_zones.iter().filter(|z| !z.is_rule_area) {
            let layers = copper_layers(z);
            if layers.is_empty() {
                continue;
            }
            let net = if z.net.is_empty() {
                nets.push(PlanNet { name: format!("@:no_net_{netless}"), class: class_no[0], plane: false });
                netless += 1;
                nets.len() - 1
            } else if let Some(n) = nets.iter().position(|n| n.name == z.net) {
                n
            } else {
                continue;
            };
            for layer in layers {
                let mut holes: Vec<Vec<IrPoint>> = z.holes.iter().filter(|h| h.len() >= 3).map(|h| closed(h)).collect();
                let outline = closed(&z.outline);
                if let Some(w) = windows.and_then(|w| w.get(&(z.id.clone(), rules.layers[layer].clone()))) {
                    let own = holes.len();
                    holes.extend(w.iter().filter(|h| h.len() >= 3).map(|h| closed(h)));
                    // The port's split of an area into convex pieces (`PolylineArea.split_to_convex`) gives up where a cut leaves a
                    // piece with no area, and on a plane with a hundred-odd windows it does: the area would have no pieces, no copper at
                    // all. The zone is its outline then, as with no fill known.
                    if area_shape(&outline, &holes).split_to_convex().is_none_or(|p| p.is_empty()) {
                        crate::autoroute::batch::progress(|| format!("zone {} on {}: its fill's windows do not split; the outline stands for it", z.id, rules.layers[layer]));
                        holes.truncate(own);
                    }
                }
                // On a layer Board Setup types `power`, the zone is the
                // layer's plane: KiCad exports the layer `(type power)`, and
                // FreeRouting keeps the other nets off such a layer when a
                // `(plane ..)` is on it -- its net a plane net reaching it by
                // via, the layer out of routing, as the intent's inner pours.
                // On a signal or mixed layer it is conduction copper only,
                // which FreeRouting lets the other nets cross.
                let plane = rules.layer_setup.layer_type(&rules.layers[layer]) == eda_model::layers::LayerType::Power;
                if plane {
                    nets[net].plane = true;
                }
                zones.push(PlanZone { net, layer, outline, holes, plane });
            }
        }
        let mut planes = Vec::new();
        for pour in &rules.pours {
            // A pour on a net with nothing to reach is a claim about a
            // board that does not exist.
            let Some(net) = nets.iter().position(|n| n.name == pour.net) else {
                return Err(format!("the {} pour is on a net with no placed pad", pour.net));
            };
            let layer = rules.layers.iter().position(|l| *l == pour.layer).expect("checked above");
            planes.push(PlanPlane { net, layer });
        }
        // A staged run: its nets' width overrides, each a class of its own (the net's class with the width changed), and the board's
        // existing copper.
        let (mut wiring, mut wiring_vias, mut stage_nets) = (Vec::new(), Vec::new(), None);
        if let Some(stage) = stage {
            for (name, &width) in &stage.width_override {
                let Some(n) = nets.iter().position(|net| &net.name == name) else { return Err(format!("width_override names net {name}, which has no placed pad")) };
                if width <= Nm::ZERO {
                    return Err(format!("width_override for {name} is {width} nm"));
                }
                let clearance = classes[nets[n].class].clearance;
                classes.push(PlanClass { name: format!("width_{}", classes.len()), half_width: units(width) / 2, clearance });
                nets[n].class = classes.len() - 1;
            }
            if let Some(names) = &stage.nets {
                let mut idx = Vec::new();
                for name in names {
                    idx.push(nets.iter().position(|net| &net.name == name).ok_or_else(|| format!("the stage names net {name}, which has no placed pad"))?);
                }
                stage_nets = Some(idx);
            }
            (wiring, wiring_vias) = plan_wiring(design, rules, &nets, stage);
        }
        let components = placed
            .into_iter()
            .map(|(reference, pins)| PlanComponent {
                reference,
                pins: pins.into_iter().map(|(pin, key)| PlanPin { padstack: stack_no[key.as_str()], net: pin.net.map(|n| net_no[n]), ..pin }).collect(),
            })
            .collect();
        let margin = ROUNDING_MARGIN;
        let edge_clearance_nm = rules.tuning.edge_clearance_nm.max(EDGE_CLEARANCE_NM);
        Ok(Plan {
            layers: rules.layers.clone(),
            outline,
            cutouts,
            components,
            padstacks,
            nets,
            classes,
            keepouts,
            rule_areas,
            planes,
            zones,
            zones_are_obstacles: rules.tuning.zones_are_obstacles,
            wiring,
            wiring_vias,
            stage_nets,
            track_half_width: units(rules.track_width) / 2,
            clearance: units(rules.clearance) + margin,
            // The outline is copper `OUTLINE_HALF_WIDTH` wide either side
            // of the edge.
            edge_clearance: units(edge_clearance_nm) - OUTLINE_HALF_WIDTH + margin,
            keepout_clearance: margin,
            // A cutout is a keep-out of no width, and its rim the chords of a
            // curve flattened to `MAX_ERROR_NM` inside it: the edge clearance
            // and that error both.
            cutout_clearance: units(edge_clearance_nm + MAX_ERROR_NM) + margin,
        })
    }

    /// How many items the cutouts are: one keep-out per cutout per signal
    /// layer.
    fn cutout_items(&self) -> usize {
        self.cutouts.len() * self.layers.len()
    }

    /// The item number of the first plane, as [`board_from_design`]
    /// numbers the items: after the outline, the cutouts, the keep-outs and
    /// the rule areas.
    fn first_plane_id(&self) -> u32 {
        (1 + self.cutout_items() + self.keepouts.len() + self.rule_areas.len()) as u32 + 1
    }

    /// The layers taken out of routing: an inner layer carrying a pour,
    /// or a zone on a layer typed `power` ([`PlanZone::plane`]).
    fn plane_layers(&self) -> Vec<bool> {
        let n = self.layers.len();
        let mut out = vec![false; n];
        if n > 2 {
            for p in &self.planes {
                if p.layer > 0 && p.layer < n - 1 {
                    out[p.layer] = true;
                }
            }
            for z in self.zones.iter().filter(|z| z.plane && z.layer > 0 && z.layer < n - 1) {
                out[z.layer] = true;
            }
        }
        out
    }

    /// The board's bounding box, board units: the outline's, grown by
    /// 1000 as FreeRouting grows it.
    fn bounds(&self) -> IntBox {
        let (xs, ys) = (self.outline.iter().map(|p| units(p.x)), self.outline.iter().map(|p| units(p.y)));
        IntBox::new(xs.clone().min().unwrap(), ys.clone().min().unwrap(), xs.max().unwrap(), ys.max().unwrap()).offset(1000)
    }

    fn via_padstack(&self) -> &PlanPadstack {
        self.padstacks.last().expect("the via's stack is always there")
    }
}

/// The design as the Specctra DSN KiCad would write for it: µm at
/// resolution 10, one image per placed footprint, the default class and
/// the rules' own classes. For asking FreeRouting what board it makes of
/// the design; [`board_from_design`] builds the same board directly.
pub fn to_dsn(design: &Design, model: &ConstraintModel, rules: &BoardRules) -> Result<String, String> {
    to_dsn_with(design, model, rules, None)
}

/// [`to_dsn`] with the windows of the zones' fills, as [`route_design_with`]
/// routes with them: the DSN of the very board the port routes.
pub fn to_dsn_with(design: &Design, model: &ConstraintModel, rules: &BoardRules, windows: Option<&ZoneWindows>) -> Result<String, String> {
    let plan = Plan::of_with(design, model, rules, windows, None)?;
    let layer = |l: usize| quoted(&plan.layers[l]);
    let mut out = String::new();
    let _ = writeln!(out, "(pcb design.dsn");
    let _ = writeln!(out, "  (parser\n    (string_quote \")\n    (space_in_quoted_tokens on)\n    (host_cad \"eda-freeroute\")\n    (host_version \"0.1\")\n  )");
    let _ = writeln!(out, "  (resolution um 10)\n  (unit um)\n  (structure");
    for l in 0..plan.layers.len() {
        let _ = writeln!(out, "    (layer {}\n      (type signal)\n      (property\n        (index {l})\n      )\n    )", layer(l));
    }
    // The settings, all of them: given any, FreeRouting takes none of its
    // own. Before the keep-outs and planes, or it skips them.
    let _ = writeln!(out, "    (autoroute_settings\n      (fanout off)\n      (autoroute on)\n      (postroute on)\n      (vias on)\n      (via_costs 50)\n      (plane_via_costs 5)\n      (start_ripup_costs 100)\n      (start_pass_no 1)");
    for (l, r) in layer_rules(&plan, &plan.bounds()).iter().enumerate() {
        let _ = writeln!(
            out,
            "      (layer_rule {}\n        (active {})\n        (preferred_direction {})\n        (preferred_direction_trace_costs {:?})\n        (against_preferred_direction_trace_costs {:?})\n      )",
            layer(l),
            if r.active { "on" } else { "off" },
            if r.horizontal { "horizontal" } else { "vertical" },
            r.preferred,
            r.against
        );
    }
    let _ = writeln!(out, "    )");
    let _ = write!(out, "    (boundary\n      (path pcb 0");
    for p in &plan.outline {
        let _ = write!(out, "  {} {}", um(units(p.x)), um(units(p.y)));
    }
    let _ = writeln!(out, ")\n      (clearance_class edge)\n    )");
    let via = plan.via_padstack();
    let _ = writeln!(out, "    (via {})", quoted(&via.name));
    // The clearance, then a class of its own for the outline and one for
    // the keep-outs: `NAME_default` spaces it from everything else. A board
    // with cutouts has one for them too, after those two.
    let cutout_rule = if plan.cutouts.is_empty() { String::new() } else { format!("\n      (clearance {} (type cutout_default))", um(plan.cutout_clearance)) };
    let _ = writeln!(
        out,
        "    (rule\n      (width {})\n      (clearance {})\n      (clearance {} (type edge_default))\n      (clearance {} (type keepout_default)){cutout_rule}\n    )",
        um(2 * plan.track_half_width),
        um(plan.clearance),
        um(plan.edge_clearance),
        um(plan.keepout_clearance)
    );
    // The cutouts first, as `fillBOUNDARY` emits them before any other
    // keep-out: on the signal layers, the polygon closed. KiCad's names no
    // clearance class; this one keeps copper the edge clearance off the rim.
    for c in &plan.cutouts {
        let _ = write!(out, "    (keepout \"\" (polygon signal 0");
        for p in c {
            let _ = write!(out, " {} {}", um(units(p.x)), um(units(p.y)));
        }
        let _ = writeln!(out, ") (clearance_class cutout))");
    }
    for k in &plan.keepouts {
        let (x0, y0, x1, y1) = k.rect;
        let _ = writeln!(out, "    (keepout \"\" (rect {} {} {} {} {}) (clearance_class keepout))", layer(k.layer), um(units(x0)), um(units(y0)), um(units(x1)), um(units(y1)));
    }
    // The rule areas, as KiCad writes a zone flagged a keep-out area: the
    // outline its polygon, its holes the windows, no clearance class.
    let ring = |out: &mut String, l: usize, r: &[IrPoint]| {
        let _ = write!(out, "(polygon {} 0", layer(l));
        for p in r {
            let _ = write!(out, " {} {}", um(units(p.x)), um(units(p.y)));
        }
        let _ = write!(out, ")");
    };
    for a in &plan.rule_areas {
        let _ = write!(out, "    ({} \"\" ", a.kind.dsn());
        ring(&mut out, a.layer, &a.outline);
        for h in &a.holes {
            let _ = write!(out, " (window ");
            ring(&mut out, a.layer, h);
            let _ = write!(out, ")");
        }
        let _ = writeln!(out, ")");
    }
    for p in &plan.planes {
        let _ = write!(out, "    (plane {} (polygon {} 0", quoted(&plan.nets[p.net].name), layer(p.layer));
        for c in &plan.outline {
            let _ = write!(out, " {} {}", um(units(c.x)), um(units(c.y)));
        }
        let _ = writeln!(out, "))");
    }
    // A zone on a layer typed `power` is that layer's plane, as the port
    // routes it ([`PlanZone::plane`]): its net a plane net, its layer out of
    // routing (the layer rule above) but a signal layer still, as the port
    // has it ([`board_from_plan`]). KiCad writes
    // every zone as a protected wire (its export has no `plane`), which
    // FreeRouting reads as conduction copper of a plain net.
    for z in plan.zones.iter().filter(|z| z.plane) {
        let _ = write!(out, "    (plane {} ", quoted(&plan.nets[z.net].name));
        ring(&mut out, z.layer, &z.outline);
        for h in &z.holes {
            let _ = write!(out, " (window ");
            ring(&mut out, z.layer, h);
            let _ = write!(out, ")");
        }
        let _ = writeln!(out, ")");
    }
    let _ = writeln!(out, "  )");
    let _ = writeln!(out, "  (placement");
    for c in &plan.components {
        let _ = writeln!(out, "    (component {}\n      (place {} 0 0 front 0)\n    )", quoted(&format!("IMG_{}", c.reference)), quoted(&c.reference));
    }
    let _ = writeln!(out, "  )\n  (library");
    for c in &plan.components {
        let _ = writeln!(out, "    (image {}", quoted(&format!("IMG_{}", c.reference)));
        for pin in &c.pins {
            let _ = writeln!(out, "      (pin {} {} {} {})", quoted(&plan.padstacks[pin.padstack].name), quoted(&pin.name), um(pin.center.x), um(pin.center.y));
        }
        let _ = writeln!(out, "    )");
    }
    for ps in &plan.padstacks {
        let _ = writeln!(out, "    (padstack {}", quoted(&ps.name));
        for l in ps.from_layer..=ps.to_layer {
            let _ = writeln!(out, "      (shape {})", ps.form.dsn(&layer(l)));
        }
        let _ = writeln!(out, "      (attach off)\n    )");
    }
    let _ = writeln!(out, "  )\n  (network");
    for (n, net) in plan.nets.iter().enumerate() {
        let mut pins = Vec::new();
        for c in &plan.components {
            for pin in c.pins.iter().filter(|p| p.net == Some(n)) {
                // `"REF"-"PIN"`: the reader splits at the hyphen, quoted or not.
                pins.push(format!("{}-{}", quoted(&c.reference), quoted(&pin.name)));
            }
        }
        let _ = writeln!(out, "    (net {}\n      (pins {})\n    )", quoted(&net.name), pins.join(" "));
    }
    for (k, class) in plan.classes.iter().enumerate() {
        let nets: Vec<String> = plan.nets.iter().filter(|n| n.class == k).map(|n| quoted(&n.name)).collect();
        // No clearance of its own: every class keeps the board's, and so
        // the default clearance class and via.
        let _ = writeln!(
            out,
            "    (class {} {}\n      (circuit\n        (use_via {})\n      )\n      (rule\n        (width {})\n      )\n    )",
            quoted(&class.name),
            nets.join(" "),
            quoted(&via.name),
            um(2 * class.half_width)
        );
    }
    // The zones, as KiCad writes them: protected wires of their nets.
    let _ = writeln!(out, "  )\n  (wiring");
    for z in plan.zones.iter().filter(|z| !z.plane) {
        let _ = write!(out, "    (wire ");
        ring(&mut out, z.layer, &z.outline);
        let _ = write!(out, "(net {})(type protect)", quoted(&plan.nets[z.net].name));
        for h in &z.holes {
            let _ = write!(out, " (window ");
            ring(&mut out, z.layer, h);
            let _ = write!(out, ")");
        }
        let _ = writeln!(out, ")");
    }
    let _ = writeln!(out, "  )\n)");
    Ok(out)
}

/// FreeRouting's `ClearanceMatrix` as its DSN reader fills it: values
/// kept even, rounded up, and per class the largest value ever set in its
/// row, odd or not.
struct Matrix {
    layers: usize,
    /// `[j][i][layer]`, the Java's `row[j].column[i]`.
    value: Vec<Vec<Vec<i64>>>,
    row_max: Vec<Vec<i64>>,
}

impl Matrix {
    /// `get_default_instance`: the null class and the default one.
    fn new(layers: usize) -> Matrix {
        let mut m = Matrix { layers, value: vec![vec![vec![0; layers]; 2]; 2], row_max: vec![vec![0; layers]; 2] };
        m.set_default(0);
        m
    }

    fn classes(&self) -> usize {
        self.value.len()
    }

    /// `get_value(i, j, layer)`.
    fn get(&self, i: usize, j: usize, layer: usize) -> i64 {
        self.value[j][i][layer]
    }

    /// `set_value(i, j, layer, value)`.
    fn set(&mut self, i: usize, j: usize, layer: usize, value: i64) {
        let v = value.max(0);
        self.value[j][i][layer] = v + v % 2;
        self.row_max[j][layer] = self.row_max[j][layer].max(value);
    }

    /// `set_default_value`: every class but the null one, on every layer.
    fn set_default(&mut self, value: i64) {
        for l in 0..self.layers {
            for i in 1..self.classes() {
                for j in 1..self.classes() {
                    self.set(i, j, l, value);
                }
            }
        }
    }

    /// `append_class`: a class spaced from the others as the default one
    /// is. Its number.
    fn append_class(&mut self) -> usize {
        let old = self.classes();
        for row in &mut self.value {
            row.push(vec![0; self.layers]);
        }
        self.value.push(vec![vec![0; self.layers]; old + 1]);
        self.row_max.push(vec![0; self.layers]);
        for i in 0..old {
            for l in 0..self.layers {
                let d = self.get(1, i, l);
                self.set(old, i, l, d);
                self.set(i, old, l, d);
            }
        }
        for l in 0..self.layers {
            let d = self.get(1, 1, l);
            self.set(old, old, l, d);
        }
        old
    }

    /// `Structure.set_clearance_rule` for a pair `NAME_default` naming a
    /// class not there yet: the class, spaced `clearance` from the
    /// default one. Its number.
    fn add_default_pair(&mut self, clearance: i64) -> usize {
        let k = self.append_class();
        for l in 0..self.layers {
            self.set(k, 1, l, clearance);
        }
        for l in 0..self.layers {
            self.set(1, k, l, clearance);
        }
        k
    }

    /// A class that keeps `clearance` from *itself and from the default
    /// class alike* -- an "escape" net class, asking for less room than
    /// the board default wherever its copper turns up, not only from its
    /// own nets. Unlike [`Matrix::add_default_pair`] (which only spaces
    /// the new class from the default one, leaving its self-clearance at
    /// whatever the default's happened to be), this also sets the class's
    /// clearance to itself -- both directions matter here, since a trace
    /// squeezing past a fine-pitch neighbour needs the *smaller* number on
    /// both sides of that gap. Its relation to any class appended before
    /// it other than the default (edge, keepout) is left at whatever
    /// [`Matrix::append_class`] copied from the default row, which is the
    /// conservative board-wide value -- board-edge and keep-out clearance
    /// are not part of what an escape class relaxes.
    fn add_own_clearance_class(&mut self, clearance: i64) -> usize {
        let k = self.append_class();
        for l in 0..self.layers {
            self.set(k, k, l, clearance);
            self.set(k, 1, l, clearance);
            self.set(1, k, l, clearance);
        }
        k
    }
}

/// `Math.round` of a positive double.
fn java_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

/// What the autorouter is told about one layer: whether to route on it,
/// the direction it prefers there, and what a trace costs along that
/// direction and against it.
#[derive(Debug, Clone, Copy)]
struct LayerRule {
    active: bool,
    horizontal: bool,
    preferred: f64,
    against: f64,
}

/// FreeRouting's defaults, `AutorouteSettings(RoutingBoard)`: preferred
/// directions alternating from the one across the board's longer side, the
/// cost against it by the board's aspect, the outer layers dearer on a
/// board of more than two.
fn default_layer_rules(bounds: &IntBox, layer_count: usize) -> Vec<LayerRule> {
    let (w, h) = ((bounds.ur.x - bounds.ll.x) as f64, (bounds.ur.y - bounds.ll.y) as f64);
    let horizontal_add = 0.1 * java_round(10.0 * w / h);
    let vertical_add = 0.1 * java_round(10.0 * h / w);
    let mut horizontal = w < h;
    let mut rules = Vec::with_capacity(layer_count);
    for _ in 0..layer_count {
        horizontal = !horizontal;
        rules.push(LayerRule { active: true, horizontal, preferred: 1.0, against: 1.0 + if horizontal { horizontal_add } else { vertical_add } });
    }
    if layer_count > 2 {
        let outer = 0.2 * layer_count as f64;
        for l in [0, layer_count - 1] {
            rules[l].preferred += outer;
            rules[l].against += outer;
        }
    }
    rules
}

/// The layer rules a plan routes with. FreeRouting's defaults, with an
/// inner layer carrying a plane ([`Plan::plane_layers`]) taken out of routing and the preferred
/// directions of the others alternating anew, as FreeRouting adjusts a
/// board read with planes (`DsnFile.adjust_plane_autoroute_settings`);
/// and an outer layer carrying one made [`POUR_LAYER_COST_FACTOR`] times as
/// dear, since every trace there cuts the plane.
fn layer_rules(plan: &Plan, bounds: &IntBox) -> Vec<LayerRule> {
    let layer_count = plan.layers.len();
    let mut rules = default_layer_rules(bounds, layer_count);
    let outer = |l: usize| l == 0 || l == layer_count - 1;
    let plane_layers = plan.plane_layers();
    if plane_layers.iter().any(|&p| p) {
        let mut horizontal = rules[0].horizontal;
        for (l, r) in rules.iter_mut().enumerate() {
            if plane_layers[l] {
                r.active = false;
            } else if r.active {
                r.horizontal = horizontal;
                horizontal = !horizontal;
            }
        }
    }
    for p in &plan.planes {
        if outer(p.layer) {
            rules[p.layer].preferred *= POUR_LAYER_COST_FACTOR;
            rules[p.layer].against *= POUR_LAYER_COST_FACTOR;
        }
    }
    rules
}

/// The autoroute settings a plan routes with: FreeRouting's, with
/// [`layer_rules`].
fn autoroute_settings(rules: &[LayerRule]) -> AutorouteSettings {
    AutorouteSettings {
        vias_allowed: true,
        via_costs: 50,
        plane_via_costs: 5,
        start_ripup_costs: 100,
        with_fanout: false,
        automatic_neckdown: true,
        layer_active: rules.iter().map(|r| r.active).collect(),
        trace_costs: rules.iter().map(|r| if r.horizontal { (r.preferred, r.against) } else { (r.against, r.preferred) }).collect(),
        preferred_direction_costs: rules.iter().map(|r| r.preferred).collect(),
    }
}

/// The directions a trace may leave a pad of shape `shape` in, and how far
/// it runs inside: none for a round pad; along the longer side of a long
/// one, and every way for a squarish one -- squarer still counting for
/// parts of three pins or fewer. `Pin.get_trace_exit_restrictions` for an
/// unturned pad about its centre.
fn exit_restrictions(shape: &PadShape, pin_count: usize) -> Vec<ExitRestriction> {
    if !matches!(shape, PadShape::Box(_) | PadShape::Octagon(_)) {
        return Vec::new();
    }
    let b = shape.bounding_box();
    let (w, h) = (b.ur.x - b.ll.x, b.ur.y - b.ll.y);
    let factor = if pin_count <= 3 { 3.0 } else { 1.5 };
    let all_dirs = (w.max(h) as f64) < factor * w.min(h) as f64;
    let mut result = Vec::new();
    if all_dirs || w >= h {
        result.push(ExitRestriction { direction: Direction::RIGHT, min_length: b.ur.x as f64 });
        result.push(ExitRestriction { direction: Direction::LEFT, min_length: -b.ll.x as f64 });
    }
    if all_dirs || w <= h {
        result.push(ExitRestriction { direction: Direction::UP, min_length: b.ur.y as f64 });
        result.push(ExitRestriction { direction: Direction::DOWN, min_length: -b.ll.y as f64 });
    }
    result
}

/// The board FreeRouting reads from the DSN [`to_dsn`] writes for the
/// design, built directly.
pub fn board_from_design(design: &Design, model: &ConstraintModel, rules: &BoardRules) -> Result<Board, String> {
    board_from_design_with(design, model, rules, None)
}

/// An area of an outline less its holes, nm rings, as FreeRouting's
/// `Shape.transform_area_to_board` makes it: the polygon alone, or the
/// polygon with its holes.
fn area_shape(outline: &[IrPoint], holes: &[Vec<IrPoint>]) -> AreaShape {
    let polygon = |r: &[IrPoint]| PolygonShape::new(&r.iter().map(|p| IntPoint::new(units(p.x), units(p.y))).collect::<Vec<_>>());
    if holes.is_empty() {
        AreaShape::Polygon(polygon(outline))
    } else {
        AreaShape::WithHoles(PolylineArea { border: PolylineShape::Polygon(polygon(outline)), holes: holes.iter().map(|h| PolylineShape::Polygon(polygon(h))).collect() })
    }
}

/// [`board_from_design`] with the zones' fills known: their windows.
pub fn board_from_design_with(design: &Design, model: &ConstraintModel, rules: &BoardRules, windows: Option<&ZoneWindows>) -> Result<Board, String> {
    Ok(board_from_plan(&Plan::of_with(design, model, rules, windows, None)?))
}

fn board_from_plan(plan: &Plan) -> Board {
    let layer_count = plan.layers.len();
    let layers = plan.layers.iter().map(|name| Layer { name: name.clone(), is_signal: true }).collect();
    let corners: Vec<IntPoint> = plan.outline.iter().map(|p| IntPoint::new(units(p.x), units(p.y))).collect();
    let bounds = plan.bounds();

    // The structure's rule: the clearance, then the outline's class and
    // the keep-outs'.
    let mut matrix = Matrix::new(layer_count);
    matrix.set_default(plan.clearance);
    let edge_class = matrix.add_default_pair(plan.edge_clearance) as i32;
    let keepout_class = matrix.add_default_pair(plan.keepout_clearance) as i32;
    let cutout_class = if plan.cutouts.is_empty() { 0 } else { matrix.add_default_pair(plan.cutout_clearance) as i32 };
    // One matrix class per distinct clearance value among `plan.classes`
    // that differs from the board default -- see `add_own_clearance_class`.
    // Classes that do not override clearance are left sharing class 1 (the
    // default), exactly as before this existed.
    let mut own_clearance_class: BTreeMap<i64, i32> = BTreeMap::new();
    for class in &plan.classes {
        if class.clearance != plan.clearance {
            own_clearance_class.entry(class.clearance).or_insert_with(|| matrix.add_own_clearance_class(class.clearance) as i32);
        }
    }
    // The pins' stacks and the router's via, then the stacks of a staged run's existing vias.
    let padstacks: Vec<Padstack> = plan
        .padstacks
        .iter()
        .chain(plan.wiring_vias.iter())
        .enumerate()
        .map(|(i, ps)| {
            let shape = ps.form.shape();
            let on = |l: usize| (ps.from_layer..=ps.to_layer).contains(&l);
            Padstack {
                no: i + 1,
                from_layer: ps.from_layer as i32,
                to_layer: ps.to_layer as i32,
                max_width: (0..layer_count).map(|l| on(l).then(|| max_width(&shape))).collect(),
                shapes: (0..layer_count).map(|l| on(l).then(|| shape.clone())).collect(),
            }
        })
        .collect();
    let via_no = plan.padstacks.len();
    let default_class = NetClass {
        trace_clearance_class: 1,
        via_rule: Some(0),
        active_layers: vec![true; layer_count],
        trace_half_width: vec![plan.track_half_width; layer_count],
        shove_fixed: false,
        pull_tight: true,
        ignore_cycles_with_areas: false,
        ignored_by_autorouter: false,
    };
    // One via; every class a via rule of its own naming it.
    let via_infos = vec![ViaInfo { padstack: via_no, clearance_class: 1, attach_smd_allowed: false }];
    let mut via_rules = vec![vec![0]];
    let mut net_classes = vec![default_class.clone()];
    for class in &plan.classes {
        via_rules.push(vec![0]);
        let trace_clearance_class = own_clearance_class.get(&class.clearance).copied().unwrap_or(1);
        net_classes.push(NetClass { via_rule: Some(via_rules.len() - 1), trace_half_width: vec![class.half_width; layer_count], trace_clearance_class, ..default_class.clone() });
    }
    let mut clearance = ClearanceMatrix::new(matrix.classes(), layer_count);
    for i in 0..matrix.classes() {
        for j in 0..matrix.classes() {
            for l in 0..layer_count {
                let v = matrix.get(i, j, l);
                if v != 0 {
                    clearance.set(i, j, l, v);
                }
            }
        }
    }
    let nets = plan.nets.iter().enumerate().map(|(n, net)| (n as i32 + 1, Net { no: n as i32 + 1, class: net.class + 1, contains_plane: net.plane })).collect();
    let rules_out = Rules {
        clearance,
        max_clearance: matrix.row_max.clone(),
        padstacks,
        via_infos,
        via_rules,
        net_classes,
        nets,
        // `BasicBoard`'s, with no trace on it yet.
        min_trace_half_width: 10_000,
        default_via_diameter: max_width(&plan.via_padstack().form.shape()),
        pin_edge_to_turn_dist: plan.track_half_width.min(100_000) as f64,
        board_max_trace_half_width: 1000,
        max_trace_half_width: plan.track_half_width.max(100),
        pull_tight_accuracy: 500,
    };

    // The outline first, the cutouts, the keep-outs, the planes, then the
    // pins by component; the board lists them last in first.
    let outline = PolygonShape::new(&corners);
    let n = outline.corners.len();
    let lines = (0..n).map(|i| Line::new(outline.corners[i], outline.corners[(i + 1) % n])).collect();
    let mut items = vec![Item {
        id: 1,
        kind: ItemKind::Outline { half_width: OUTLINE_HALF_WIDTH, shapes: vec![lines], keepout_outside: false },
        first_layer: 0,
        last_layer: layer_count as i32 - 1,
        clearance_class: edge_class,
        fixed: FixedState::SystemFixed,
        component: 0,
        nets: Vec::new(),
    }];
    // A cutout on the `signal` layers is a keep-out on each of them, in
    // layer order.
    for c in &plan.cutouts {
        let ring: Vec<IntPoint> = c.iter().map(|p| IntPoint::new(units(p.x), units(p.y))).collect();
        for l in 0..layer_count as i32 {
            items.push(Item {
                id: items.len() as u32 + 1,
                kind: ItemKind::Area { kind: AreaKind::Keepout, layer: l, shape: AreaShape::Polygon(PolygonShape::new(&ring)) },
                first_layer: l,
                last_layer: l,
                clearance_class: cutout_class,
                fixed: FixedState::SystemFixed,
                component: 0,
                nets: Vec::new(),
            });
        }
    }
    for k in &plan.keepouts {
        let (x0, y0, x1, y1) = k.rect;
        items.push(Item {
            id: items.len() as u32 + 1,
            kind: ItemKind::Area { kind: AreaKind::Keepout, layer: k.layer as i32, shape: AreaShape::Tile(TileShape::Box(IntBox::new(units(x0), units(y0), units(x1), units(y1)))) },
            first_layer: k.layer as i32,
            last_layer: k.layer as i32,
            clearance_class: keepout_class,
            fixed: FixedState::SystemFixed,
            component: 0,
            nets: Vec::new(),
        });
    }
    // A rule area keeps out with the default class's clearance, naming
    // none of its own: `Structure.insert_keepout`.
    for a in &plan.rule_areas {
        let layer = a.layer as i32;
        let kind = if a.kind == RuleAreaKind::Via { AreaKind::ViaKeepout } else { AreaKind::Keepout };
        items.push(Item {
            id: items.len() as u32 + 1,
            kind: ItemKind::Area { kind, layer, shape: area_shape(&a.outline, &a.holes) },
            first_layer: layer,
            last_layer: layer,
            clearance_class: 1,
            fixed: FixedState::SystemFixed,
            component: 0,
            nets: Vec::new(),
        });
    }
    debug_assert_eq!(items.len() as u32 + 1, plan.first_plane_id());
    // A plane is copper of its net over the whole board, which the traces
    // of other nets may cross: the pour flows round them.
    for p in &plan.planes {
        let layer = p.layer as i32;
        items.push(Item {
            id: items.len() as u32 + 1,
            kind: ItemKind::Area { kind: AreaKind::Conduction { is_obstacle: false }, layer, shape: AreaShape::Polygon(PolygonShape::new(&corners)) },
            first_layer: layer,
            last_layer: layer,
            clearance_class: 1,
            fixed: FixedState::SystemFixed,
            component: 0,
            nets: vec![p.net as i32 + 1],
        });
    }
    for (c, component) in plan.components.iter().enumerate() {
        for pin in &component.pins {
            let ps = &plan.padstacks[pin.padstack];
            let shape = ps.form.shape();
            let b = shape.bounding_box();
            let (w, h) = (b.ur.x - b.ll.x, b.ur.y - b.ll.y);
            let span = ps.to_layer - ps.from_layer + 1;
            let exits = exit_restrictions(&shape, component.pins.len());
            items.push(Item {
                id: items.len() as u32 + 1,
                kind: ItemKind::Pin {
                    center: pin.center,
                    pads: vec![Some(shape.translate(pin.center.x, pin.center.y)); span],
                    neckdown: vec![(0.5 * w.min(h) as f64 - 1.0).max(1.0) as i64; span],
                    max_width: vec![w.max(h) as f64; span],
                    exits: vec![exits; span],
                },
                first_layer: ps.from_layer as i32,
                last_layer: ps.to_layer as i32,
                // Its net class's, as the default one's: no class has a
                // clearance of its own.
                clearance_class: 1,
                fixed: FixedState::Unfixed,
                component: c as i32 + 1,
                nets: pin.net.map(|n| vec![n as i32 + 1]).unwrap_or_default(),
            });
        }
    }
    // The zones, as the DSN's wiring is read last: conduction areas of their
    // nets, user fixed (`(type protect)`), in their net class's clearance
    // class; obstacles to the other nets unless the tuning lets them cross.
    // A plane (a zone on a `power` layer) never is: its layer is out of
    // routing, and the other nets' vias pass through it, KiCad's fill
    // clearing round each.
    for z in &plan.zones {
        let layer = z.layer as i32;
        let is_obstacle = plan.zones_are_obstacles && !z.plane;
        let class = &rules_out.net_classes[plan.nets[z.net].class + 1];
        items.push(Item {
            id: items.len() as u32 + 1,
            kind: ItemKind::Area { kind: AreaKind::Conduction { is_obstacle }, layer, shape: area_shape(&z.outline, &z.holes) },
            first_layer: layer,
            last_layer: layer,
            clearance_class: class.trace_clearance_class,
            fixed: FixedState::UserFixed,
            component: 0,
            nets: vec![z.net as i32 + 1],
        });
    }
    // A staged run's existing copper last: its tracks, then its vias.
    for w in &plan.wiring {
        let nets = w.net.map(|n| vec![n as i32 + 1]).unwrap_or_default();
        let class = w.net.map_or(1, |n| rules_out.net_classes[plan.nets[n].class + 1].trace_clearance_class);
        let fixed = if w.fixed { FixedState::UserFixed } else { FixedState::Unfixed };
        let (kind, first_layer, last_layer) = match &w.kind {
            PlanWireKind::Trace { layer, half_width, corners } => (ItemKind::Trace { layer: *layer as i32, half_width: *half_width, polyline: Polyline::from_points(corners) }, *layer as i32, *layer as i32),
            PlanWireKind::Via { center, padstack } => {
                let ps = &rules_out.padstacks[plan.padstacks.len() + padstack];
                let pads = (ps.from_layer..=ps.to_layer).map(|l| ps.shapes.get(l as usize).cloned().flatten().map(|s| s.translate(center.x, center.y))).collect();
                (ItemKind::Via { center: *center, padstack: ps.no, pads, attach_allowed: false }, ps.from_layer, ps.to_layer)
            }
        };
        items.push(Item { id: items.len() as u32 + 1, kind, first_layer, last_layer, clearance_class: class, fixed, component: 0, nets });
    }
    let id_max = items.len() as u32;
    items.reverse();
    // Traces keep their class's width into narrow pins: the routing gates
    // hold every track to it.
    let settings = AutorouteSettings { automatic_neckdown: false, ..autoroute_settings(&layer_rules(&plan, &bounds)) };
    // The DSN's micrometres at resolution 10.
    Board { bounds, layers, rules: rules_out, settings, items, host_cad: true, area_section: 50_000.0, id_max, user_unit: (0.1, 1.0) }
}

/// Whether `p` lies on the pad, border included.
fn pad_contains(shape: &PadShape, p: FloatPoint) -> bool {
    match shape {
        PadShape::Circle(c) => {
            let (dx, dy) = (p.x - c.center.x as f64, p.y - c.center.y as f64);
            dx * dx + dy * dy <= (c.radius * c.radius) as f64
        }
        PadShape::Octagon(o) => {
            let in_box = (o.left_x as f64..=o.right_x as f64).contains(&p.x) && (o.bottom_y as f64..=o.top_y as f64).contains(&p.y);
            in_box && (o.upper_left_diag_x as f64..=o.lower_right_diag_x as f64).contains(&(p.x - p.y)) && (o.lower_left_diag_x as f64..=o.upper_right_diag_x as f64).contains(&(p.x + p.y))
        }
        PadShape::Box(_) | PadShape::Polygon(_) => {
            let b = shape.bounding_box();
            (b.ll.x as f64..=b.ur.x as f64).contains(&p.x) && (b.ll.y as f64..=b.ur.y as f64).contains(&p.y)
        }
    }
}

/// Board units as the nearest nanometre.
fn to_nm(p: FloatPoint) -> IrPoint {
    let unit = NM_PER_UNIT as f64;
    IrPoint { x: Nm::kiround(p.x * unit), y: Nm::kiround(p.y * unit) }
}

/// The routes on `rb`, a board [`board_from_design`] built for the design,
/// as the design's routing section: traces as tracks and vias, in nm, with
/// corners off the nanometre grid rounded onto it. A track lists the pads its ends lie on. The design's zones stay.
pub fn routing_section(design: &Design, model: &ConstraintModel, rules: &BoardRules, rb: &RoutingBoard) -> Result<RoutingSection, String> {
    Ok(routing_section_of(&Plan::of(design, model, rules)?, design, rules, rb))
}

fn routing_section_of(plan: &Plan, design: &Design, rules: &BoardRules, rb: &RoutingBoard) -> RoutingSection {
    let (tracks, vias) = routes_of(plan, rules, rb, &|_| true);
    // The pours as zones, the board's outline filled; the design's own
    // zones stay.
    let mut zones = design.routing.as_ref().map(|r| r.zones.clone()).unwrap_or_default();
    for p in &plan.planes {
        let (net, layer) = (&plan.nets[p.net].name, &plan.layers[p.layer]);
        if !zones.iter().any(|z| &z.net == net && z.is_on_layer(layer)) {
            zones.push(eda_model::ir::Zone {
                id: String::new(),
                net: net.clone(),
                layer: layer.clone(),
                outline: design.placement.as_ref().map(|pl| pl.outline.clone()).unwrap_or_default(),
                ..Default::default()
            });
        }
    }
    // Track-width/via-size presets (Board Setup's own lists, GAPS.md's
    // Board Setup dialog item) are a studio/UI setting, not something
    // routing produces -- carried forward unchanged, same as the zones
    // above.
    let track_width_presets = design.routing.as_ref().map(|r| r.track_width_presets.clone()).unwrap_or_default();
    let via_presets = design.routing.as_ref().map(|r| r.via_presets.clone()).unwrap_or_default();
    let diff_pair_presets = design.routing.as_ref().map(|r| r.diff_pair_presets.clone()).unwrap_or_default();
    // Teardrop settings (Board Setup's own page) carried forward unchanged
    // too, same reasoning as the presets above.
    let teardrop_settings = design.routing.as_ref().map(|r| r.teardrop_settings).unwrap_or_default();
    let mut rt = RoutingSection { tracks, vias, zones, track_width_presets, via_presets, diff_pair_presets, teardrop_settings };
    // Assigned here, at the router's own output, so every track/via/zone
    // is addressable the moment a route finishes -- deterministically:
    // the same design routed twice gets the same ids both times.
    rt.assign_missing_ids();
    rt
}

/// The traces and vias on `rb` that `keep` takes (by item index), as the design's tracks and vias, with no ids yet.
fn routes_of(plan: &Plan, rules: &BoardRules, rb: &RoutingBoard, keep: &dyn Fn(usize) -> bool) -> (Vec<Track>, Vec<IrVia>) {
    // "REF.PIN" of every pin, by item number as `board_from_design` gives
    // them: after the outline, the cutouts, the keep-outs, the rule areas
    // and the planes.
    let first_pin = plan.first_plane_id() + plan.planes.len() as u32;
    let mut pin_names: BTreeMap<u32, String> = BTreeMap::new();
    for c in &plan.components {
        for pin in &c.pins {
            pin_names.insert(first_pin + pin_names.len() as u32, format!("{}.{}", c.reference, pin.number));
        }
    }
    let pins: Vec<&Item> = rb.board.items.iter().filter(|i| matches!(i.kind, ItemKind::Pin { .. })).collect();
    let net_name = |item: &Item| item.nets.first().and_then(|&n| plan.nets.get((n - 1) as usize)).map(|n| n.name.clone());
    let (mut tracks, mut vias) = (Vec::new(), Vec::new());
    for i in 0..rb.board.items.len() {
        if !rb.is_on_board(i) || !keep(i) {
            continue;
        }
        let item = rb.item(i);
        let Some(net) = net_name(item) else { continue };
        match &item.kind {
            ItemKind::Trace { layer, half_width, polyline } => {
                let mut pts: Vec<IrPoint> = Vec::new();
                for k in 0..polyline.corner_count() {
                    let p = to_nm(polyline.corner_float(k));
                    if pts.last() != Some(&p) {
                        pts.push(p);
                    }
                }
                if pts.len() < 2 {
                    continue;
                }
                let mut on_pins = Vec::new();
                for end in [polyline.corner_float(0), polyline.corner_float(polyline.corner_count() - 1)] {
                    for pin in &pins {
                        let ItemKind::Pin { pads, .. } = &pin.kind else { continue };
                        if !pin.nets.contains(&item.nets[0]) || *layer < pin.first_layer || *layer > pin.last_layer {
                            continue;
                        }
                        let on = pads[(*layer - pin.first_layer) as usize].as_ref().is_some_and(|pad| pad_contains(pad, end));
                        let name = &pin_names[&pin.id];
                        if on && !on_pins.contains(name) {
                            on_pins.push(name.clone());
                        }
                    }
                }
                tracks.push(Track { id: String::new(), net, pins: on_pins, layer: plan.layers[*layer as usize].clone(), width: Nm::new(2 * half_width * NM_PER_UNIT), pts, arc_mid_offset: None });
            }
            ItemKind::Via { center, .. } => vias.push(IrVia {
                id: String::new(),
                net,
                at: to_nm(FloatPoint::new(center.x as f64, center.y as f64)),
                drill: rules.via_drill,
                diameter: rules.via_diameter,
                from_layer: plan.layers[item.first_layer as usize].clone(),
                to_layer: plan.layers[item.last_layer as usize].clone(),
            }),
            _ => {}
        }
    }
    let pads: Vec<GatePad> = plan
        .components
        .iter()
        .flat_map(|c| c.pins.iter())
        .filter_map(|pin| {
            let ps = &plan.padstacks[pin.padstack];
            Some(GatePad { geom: &pin.geom, net: &plan.nets[pin.net?].name, layers: plan.layers[ps.from_layer..=ps.to_layer].iter().map(String::as_str).collect() })
        })
        .collect();
    let mut tracks = drop_pad_loops(split_at_own_pads(tracks, &pads), &vias, &pads);
    tracks.sort_by(|a: &Track, b: &Track| (&a.net, &a.layer, a.pts.first()).cmp(&(&b.net, &b.layer, b.pts.first())));
    vias.sort_by(|a: &IrVia, b: &IrVia| (&a.net, a.at).cmp(&(&b.net, b.at)));
    (tracks, vias)
}

/// A design routed by [`route_design`].
#[derive(Debug, Clone)]
pub struct RoutedDesign {
    pub routing: RoutingSection,
    /// What each pass did.
    pub passes: Vec<PassSummary>,
    /// What the optimizer did after them.
    pub optimized: OptSummary,
    /// The nets whose pins the passes left apart, in the order a next pass
    /// would take them.
    pub unrouted: Vec<String>,
    /// A staged run's changes ([`RouteOptions::stage`]); `routing` is then
    /// the design's routing with them made.
    pub stage: Option<StageResult>,
}

/// A placed design routed as FreeRouting's batch autorouter routes it: up
/// to `max_passes` passes over the board [`board_from_design`] builds,
/// stopping once one finds nothing left to route or the board repeats
/// itself; then, for anything left, rescue passes whose search keeps a
/// little room to spare; then FreeRouting's post-route optimizer, up to
/// `optimizer_passes` passes. A net poured on an outer layer goes first:
/// see [`route_pour_nets`]. The routes back as the design's routing section.
pub fn route_design(design: &Design, model: &ConstraintModel, rules: &BoardRules, max_passes: i32, optimizer_passes: i32) -> Result<RoutedDesign, String> {
    route_design_with(design, model, rules, &RouteOptions::new(max_passes, optimizer_passes))
}

/// How [`route_design_with`] routes.
#[derive(Debug, Clone)]
pub struct RouteOptions<'a> {
    /// The batch passes at most, and the optimizer's.
    pub max_passes: i32,
    pub optimizer_passes: i32,
    /// The windows of the zones' fills, where their fills are known.
    pub zone_windows: Option<&'a ZoneWindows>,
    /// Where the run reports how far it got and is asked to stop. A stop
    /// lets the item being routed finish, skips the rescue passes and the
    /// optimizer, and hands back the board as routed so far, as
    /// FreeRouting's stop button leaves it.
    pub progress: Option<std::sync::Arc<crate::autoroute::batch::RouteProgress>>,
    /// A staged run: the board's existing copper kept, only the stage's nets
    /// routed ([`Stage`]). `None` routes the board afresh, its tracks and vias
    /// replaced.
    pub stage: Option<&'a Stage>,
    /// Fan out the SMD pins before the batch passes: each one's escape and
    /// via, FreeRouting 2.5's fanout pre-pass
    /// ([`crate::autoroute::fanout::fanout_board`]), only of the run's nets.
    /// The passes then keep fanout vias, and the tails left at the end are
    /// removed, as FreeRouting's batch run with fanout on does.
    pub fanout: bool,
}

impl RouteOptions<'_> {
    pub fn new(max_passes: i32, optimizer_passes: i32) -> Self {
        RouteOptions { max_passes, optimizer_passes, zone_windows: None, progress: None, stage: None, fanout: false }
    }
}

/// [`route_design`] with the zones' fills, a watcher and a stop.
pub fn route_design_with(design: &Design, model: &ConstraintModel, rules: &BoardRules, opts: &RouteOptions) -> Result<RoutedDesign, String> {
    let (max_passes, optimizer_passes) = (opts.max_passes, opts.optimizer_passes);
    let plan = Plan::of_with(design, model, rules, opts.zone_windows, opts.stage)?;
    let board = board_from_plan(&plan);
    // The DSN of this very board, for routing it with FreeRouting itself.
    if let Some(path) = std::env::var_os("EDA_ROUTE_DUMP_DSN") {
        if let Err(e) = to_dsn_with(design, model, rules, opts.zone_windows).and_then(|dsn| std::fs::write(&path, dsn).map_err(|e| e.to_string())) {
            crate::autoroute::batch::progress(|| format!("writing the DSN: {e}"));
        }
    }
    crate::autoroute::batch::progress(|| {
        let names: Vec<String> = plan.nets.iter().enumerate().map(|(i, n)| format!("{}={}", i + 1, n.name)).collect();
        format!("nets: {}; outer pour nets {:?}", names.join(" "), outer_pour_nets(&plan))
    });
    let (mut rb, mut passes) = route_board(&plan, &board, max_passes, opts.fanout, opts.progress.clone());
    let left = pass_items(&rb).len();
    if left > 0 && !rb.stop_requested() {
        let next = passes.last().map_or(1, |p| p.pass_no + 1);
        let rescue = autoroute_passes_with(&mut rb, next, RESCUE_PASSES, RESCUE_MARGIN);
        // Stopped in the rescue, the board stays as it is.
        if pass_items(&rb).len() <= left || rb.stop_requested() {
            passes.extend(rescue);
        } else {
            // The rescue ripped up more than it laid: the plain result,
            // again, for it is deterministic.
            (rb, passes) = route_board(&plan, &board, max_passes, opts.fanout, opts.progress.clone());
        }
    }
    if opts.fanout && !rb.stop_requested() {
        // The fanout vias nothing came to, and the tails left: gone when the
        // batch run finishes (`AutorouteBatchLoop`, "clean up dangling tails
        // and unused orphan fanout vias").
        let params = crate::autoroute::batch::RouteParams { remove_unconnected_vias: true, ..crate::autoroute::batch::RouteParams::batch(&rb.board) };
        crate::autoroute::batch::remove_tails_params(&mut rb, &params);
    }
    // The optimizer counts vias first, and a poured net's are what joins
    // the plane: it would route the net off the pour's layer and leave the
    // plane floating. Routed, that copper stays as it is.
    for net in outer_pour_nets(&plan) {
        for i in 0..rb.board.items.len() {
            let item = &rb.board.items[i];
            if rb.is_on_board(i) && item.nets.contains(&net) && matches!(item.kind, ItemKind::Trace { .. } | ItemKind::Via { .. }) {
                rb.board.items[i].fixed = FixedState::UserFixed;
            }
        }
    }
    crate::autoroute::batch::progress(|| format!("optimizer: up to {optimizer_passes} pass(es)"));
    let optimized = optimize_board(&mut rb, optimizer_passes);
    if let Some(p) = &opts.progress {
        p.set_stage("writing");
    }
    let mut unrouted: Vec<String> = Vec::new();
    for i in pass_items(&rb) {
        for &net in &rb.board.items[i].nets {
            let name = &plan.nets[(net - 1) as usize].name;
            if rb.connected_set(i, net).len() < rb.connectable_item_count(net) && !unrouted.contains(name) {
                unrouted.push(name.clone());
            }
        }
    }
    if opts.stage.is_some() {
        let changes = stage_result(&plan, rules, &board, &rb);
        let mut routing = design.routing.clone().unwrap_or_else(|| RoutingSection {
            tracks: Vec::new(),
            vias: Vec::new(),
            zones: Vec::new(),
            track_width_presets: Default::default(),
            via_presets: Default::default(),
            diff_pair_presets: Default::default(),
            teardrop_settings: Default::default(),
        });
        routing.tracks.retain(|t| !changes.removed_tracks.contains(&t.id));
        routing.vias.retain(|v| !changes.removed_vias.contains(&v.id));
        routing.tracks.extend(changes.added_tracks.iter().cloned());
        routing.vias.extend(changes.added_vias.iter().cloned());
        routing.assign_missing_ids();
        return Ok(RoutedDesign { routing, passes, optimized, unrouted, stage: Some(changes) });
    }
    Ok(RoutedDesign { routing: routing_section_of(&plan, design, rules, &rb), passes, optimized, unrouted, stage: None })
}

/// What a staged run changed on `rb`, routed from `board`: an existing track
/// whose pieces are all on the board as they were is kept, id and all; a free
/// one the run ripped up or moved is removed, and what is left of it comes
/// back as new copper with the copper the run laid. A fixed one is never
/// removed: a piece of it a via of the run split off (`split_traces`) is
/// left out of the new copper, the track standing for it.
fn stage_result(plan: &Plan, rules: &BoardRules, board: &Board, rb: &RoutingBoard) -> StageResult {
    let first = board.id_max + 1 - plan.wiring.len() as u32;
    let initial: BTreeMap<u32, &Item> = board.items.iter().filter(|i| i.id >= first).map(|i| (i.id, i)).collect();
    let mut on_board: BTreeMap<u32, usize> = BTreeMap::new();
    for i in 0..rb.board.items.len() {
        if rb.is_on_board(i) {
            on_board.insert(rb.board.items[i].id, i);
        }
    }
    let intact = |id: u32| on_board.get(&id).is_some_and(|&i| initial.get(&id).is_some_and(|it| rb.board.items[i].kind == it.kind));
    let mut by_id: BTreeMap<&str, Vec<u32>> = BTreeMap::new();
    for (k, w) in plan.wiring.iter().enumerate() {
        by_id.entry(w.id.as_str()).or_default().push(first + k as u32);
    }
    let mut out = StageResult::default();
    let mut selected: std::collections::BTreeSet<usize> = std::collections::BTreeSet::new();
    let mut broken_fixed: Vec<&Item> = Vec::new();
    for (id, pieces) in &by_id {
        if pieces.iter().all(|&p| intact(p)) {
            continue;
        }
        let w = &plan.wiring[(pieces[0] - first) as usize];
        if w.fixed {
            broken_fixed.extend(pieces.iter().filter_map(|p| initial.get(p).copied()));
            continue;
        }
        match w.kind {
            PlanWireKind::Trace { .. } => out.removed_tracks.push(id.to_string()),
            PlanWireKind::Via { .. } => out.removed_vias.push(id.to_string()),
        }
        selected.extend(pieces.iter().filter(|&&p| intact(p)).map(|p| on_board[p]));
    }
    // Whether the trace `it` lies along a fixed track the run split.
    let on_fixed = |it: &Item| {
        let ItemKind::Trace { layer, polyline, .. } = &it.kind else { return false };
        (0..polyline.corner_count()).all(|k| {
            let c = polyline.corner_float(k);
            broken_fixed.iter().any(|f| {
                let ItemKind::Trace { layer: fl, half_width, polyline: fp } = &f.kind else { return false };
                fl == layer && f.nets == it.nets && (0..fp.corner_count().saturating_sub(1)).any(|j| segment_distance(c, fp.corner_float(j), fp.corner_float(j + 1)) <= *half_width as f64 + 2.0)
            })
        })
    };
    for (&id, &i) in &on_board {
        let it = &rb.board.items[i];
        if id > board.id_max && matches!(it.kind, ItemKind::Trace { .. } | ItemKind::Via { .. }) && !(it.is_user_fixed() && on_fixed(it)) {
            selected.insert(i);
        }
    }
    (out.added_tracks, out.added_vias) = routes_of(plan, rules, rb, &|i| selected.contains(&i));
    out
}

/// The distance from `p` to the segment `a`-`b`.
fn segment_distance(p: FloatPoint, a: FloatPoint, b: FloatPoint) -> f64 {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let len2 = dx * dx + dy * dy;
    let u = if len2 == 0.0 { 0.0 } else { (((p.x - a.x) * dx + (p.y - a.y) * dy) / len2).clamp(0.0, 1.0) };
    ((p.x - a.x - u * dx).powi(2) + (p.y - a.y - u * dy).powi(2)).sqrt()
}

/// The poured nets whose every pour lies on an outer layer, by number.
fn outer_pour_nets(plan: &Plan) -> Vec<i32> {
    let last = plan.layers.len() - 1;
    let mut nets: Vec<i32> = Vec::new();
    for p in &plan.planes {
        let net = p.net as i32 + 1;
        let all_outer = plan.planes.iter().filter(|q| q.net == p.net).all(|q| q.layer == 0 || q.layer == last);
        if all_outer && !nets.contains(&net) {
            nets.push(net);
        }
    }
    nets
}

/// The board routed: the outer pours' nets first, then FreeRouting's
/// passes over the rest.
fn route_board(plan: &Plan, board: &Board, max_passes: i32, fanout: bool, progress: Option<std::sync::Arc<crate::autoroute::batch::RouteProgress>>) -> (RoutingBoard, Vec<PassSummary>) {
    let first = outer_pour_nets(plan);
    let mut board = board.clone();
    if !first.is_empty() {
        // Those planes stay out of the routing; the zones stand for them.
        // The design's own zones of those nets stay: they are copper.
        let planes = plan.first_plane_id()..plan.first_plane_id() + plan.planes.len() as u32;
        board.items.retain(|i| !(planes.contains(&i.id) && i.nets.iter().any(|n| first.contains(n))));
        for net in board.rules.nets.values_mut() {
            if first.contains(&net.no) && !plan.zones.iter().any(|z| z.plane && z.net as i32 + 1 == net.no) {
                net.contains_plane = false;
            }
        }
    }
    let mut rb = RoutingBoard::new(board);
    // FreeRouting 2.x's via price for SMD-only nets, as KiCad users' FreeRouting
    // routes: on the DSN `to_dsn` writes, the first connection FreeRouting
    // 2.5.0 routes differently from v1.9 (and the port) is the first one
    // this changes, and with it the port's first pass on the boards of
    // tests/design comes to within a connection or two of 2.5.0's.
    rb.smd_via_discount = true;
    // FreeRouting 2.5's normalization guards (`fr25_normalization`) stay off: on the dog board (`--keep-existing`, no optimizer) they
    // leave 102 connections where v1.9's rules leave 95 (with `--fanout`, 100 against 105). The user decides (dog-board bug 17).
    crate::autoroute::batch::progress(|| format!("board: {} item(s)", rb.board.items.len()));
    rb.progress = progress;
    if let Some(stage) = &plan.stage_nets {
        set_aside_unfinished_nets(&mut rb, stage);
    }
    if fanout {
        // FreeRouting's fanout pre-pass, before any routing; the passes
        // after it keep the fanout vias (`BatchAutorouter`'s
        // removeUnconnectedVias is !fanout).
        rb.board.settings.with_fanout = true;
        let settings = crate::autoroute::fanout::FanoutSettings::defaults((UNITS_PER_UM * 1000) as f64);
        crate::autoroute::fanout::fanout_board(&mut rb, &settings);
    }
    let mut passes = route_pour_nets(&mut rb, plan, &first, max_passes);
    let next = passes.last().map_or(1, |p| p.pass_no + 1);
    passes.extend(autoroute_passes(&mut rb, next, max_passes));
    (rb, passes)
}

/// A staged run's nets outside the stage that are not finished as the run
/// starts: each is put in a copy of its class that the autorouter ignores
/// (`NetClass.is_ignored_by_autorouter`, FreeRouting's net class table), so
/// the run leaves them as they are. See [`Stage`].
fn set_aside_unfinished_nets(rb: &mut RoutingBoard, stage: &[usize]) {
    let stage: Vec<i32> = stage.iter().map(|&n| n as i32 + 1).collect();
    let mut unfinished: std::collections::BTreeSet<i32> = std::collections::BTreeSet::new();
    for i in pass_items(rb) {
        unfinished.extend(rb.board.items[i].nets.iter().copied().filter(|n| !stage.contains(n)));
    }
    let mut ignored_class: BTreeMap<usize, usize> = BTreeMap::new();
    for n in unfinished {
        let Some(class) = rb.board.rules.net(n).map(|net| net.class) else { continue };
        let copy = match ignored_class.get(&class) {
            Some(&c) => c,
            None => {
                let mut nc = rb.board.rules.net_classes[class].clone();
                nc.ignored_by_autorouter = true;
                rb.board.rules.net_classes.push(nc);
                ignored_class.insert(class, rb.board.rules.net_classes.len() - 1);
                rb.board.rules.net_classes.len() - 1
            }
        };
        if let Some(net) = rb.board.rules.nets.get_mut(&n) {
            net.class = copy;
        }
    }
    crate::autoroute::batch::progress(|| format!("stage: {} unfinished net(s) outside the stage set aside", ignored_class.len()));
}

/// Route each net poured on an outer layer before anything else, as copper
/// of its own and on the pour's layer wherever it can: a backbone joining
/// every pad, which the plane then only has to touch. FreeRouting lets the
/// signals cross a plane anywhere, and on an outer layer they cut it into
/// islands; a pad of the net then still reaches the rest by the net's own
/// copper. The signals may push the backbone aside, or rip it up and
/// route it again: fixed, it walled them out of too much of the layer. An
/// inner plane is FreeRouting's own: its layer carries nothing else.
fn route_pour_nets(rb: &mut RoutingBoard, plan: &Plan, nets: &[i32], max_passes: i32) -> Vec<PassSummary> {
    let mut summaries = Vec::new();
    let mut pass_no = 1;
    for &net in nets {
        let saved = rb.board.settings.clone();
        let pour_layers: Vec<usize> = plan.planes.iter().filter(|p| p.net as i32 + 1 == net).map(|p| p.layer).collect();
        let s = &mut rb.board.settings;
        for l in 0..plan.layers.len() {
            // The pour's layer as cheap as a plain layer, the others dear.
            let f = if pour_layers.contains(&l) { 1.0 / POUR_LAYER_COST_FACTOR } else { POUR_NET_OFF_LAYER_FACTOR };
            s.trace_costs[l].0 *= f;
            s.trace_costs[l].1 *= f;
            s.preferred_direction_costs[l] *= f;
        }
        let mut seen = std::collections::HashSet::new();
        for _ in 0..max_passes {
            if rb.stop_requested() {
                break;
            }
            let items: Vec<usize> = pass_items(rb).into_iter().filter(|&i| rb.item(i).nets.contains(&net)).collect();
            if items.is_empty() || !seen.insert(rb.routing_hash()) {
                break;
            }
            let mut summary = PassSummary { pass_no, items: items.len(), routed: 0, not_routed: 0, insert_errors: 0 };
            crate::autoroute::batch::progress(|| format!("pour net {net} pass {pass_no}: {} item(s)", items.len()));
            if let Some(p) = &rb.progress {
                p.start_pass("routing", pass_no, items.len());
            }
            for item in items {
                if rb.stop_requested() {
                    break;
                }
                match autoroute_item(rb, item, net, pass_no).result {
                    RouteResult::Routed | RouteResult::AlreadyConnected => summary.routed += 1,
                    RouteResult::NotRouted => summary.not_routed += 1,
                    RouteResult::InsertError => {
                        summary.not_routed += 1;
                        summary.insert_errors += 1;
                    }
                }
                if let Some(p) = &rb.progress {
                    p.item_done(&summary);
                }
            }
            remove_pass_tails(rb);
            summaries.push(summary);
            pass_no += 1;
        }
        rb.board.settings = saved;
    }
    summaries
}

/// A pad as the routing gates see it.
struct GatePad<'a> {
    geom: &'a PlacedPad,
    net: &'a str,
    layers: Vec<&'a str>,
}

impl GatePad<'_> {
    /// The rectangle a rounded rectangle is rounded about, and the radius:
    /// its copper is the points within that of it. As the gates round it.
    fn core(&self) -> ((f64, f64, f64, f64), f64) {
        let g = self.geom;
        let r = g.corner_radius();
        let (cx, cy, hw, hh) = (g.center.x.as_f64(), g.center.y.as_f64(), g.size.0.as_f64() / 2.0, g.size.1.as_f64() / 2.0);
        (((cx - hw + r).round(), (cy - hh + r).round(), (cx + hw - r).round(), (cy + hh - r).round()), r)
    }

    /// Where on the segment the pad's copper lies deepest, if the segment's
    /// centreline touches it: nearest its centre for a round pad; for a
    /// rectangle, midway along the run through its core, or nearest the
    /// core where the segment misses it.
    fn deepest_on(&self, a: IrPoint, b: IrPoint) -> Option<(f64, f64)> {
        let g = self.geom;
        let (ax, ay, dx, dy) = (a.x.as_f64(), a.y.as_f64(), (b.x - a.x).as_f64(), (b.y - a.y).as_f64());
        let at = |t: f64| (ax + t * dx, ay + t * dy);
        if g.is_round() {
            let (cx, cy) = (g.center.x.as_f64(), g.center.y.as_f64());
            let len2 = dx * dx + dy * dy;
            let t = if len2 == 0.0 { 0.0 } else { (((cx - ax) * dx + (cy - ay) * dy) / len2).clamp(0.0, 1.0) };
            let p = at(t);
            let reach = (g.size.0.min(g.size.1) / 2).as_f64();
            return (((p.0 - cx).powi(2) + (p.1 - cy).powi(2)).sqrt() <= reach).then_some(p);
        }
        let (core, r) = self.core();
        // The run through the core, clipped (Liang-Barsky).
        let (mut t0, mut t1) = (0.0f64, 1.0f64);
        let mut inside = true;
        for (p, q) in [(-dx, ax - core.0), (dx, core.2 - ax), (-dy, ay - core.1), (dy, core.3 - ay)] {
            if p == 0.0 {
                inside &= q >= 0.0;
            } else if p < 0.0 {
                t0 = t0.max(q / p);
            } else {
                t1 = t1.min(q / p);
            }
        }
        if inside && t0 <= t1 {
            return Some(at((t0 + t1) / 2.0));
        }
        // Missing the core: nearest it, the distance being convex along the
        // segment.
        let dist = |(x, y): (f64, f64)| {
            let (ox, oy) = ((core.0 - x).max(x - core.2).max(0.0), (core.1 - y).max(y - core.3).max(0.0));
            (ox * ox + oy * oy).sqrt()
        };
        let (mut lo, mut hi) = (0.0, 1.0);
        for _ in 0..100 {
            let (m1, m2) = (lo + (hi - lo) / 3.0, hi - (hi - lo) / 3.0);
            if dist(at(m1)) <= dist(at(m2)) {
                hi = m2;
            } else {
                lo = m1;
            }
        }
        let p = at((lo + hi) / 2.0);
        (dist(p) <= r).then_some(p)
    }
}

/// Every track that runs through a pad of its own net without ending in
/// it cut in two inside the pad: the same copper, meeting where the pad
/// joins it anyway, as the gates would have it -- a pad is where a track
/// ends, not a stepping stone. A track that only grazes a pad, with no
/// point of its copper strictly inside, is left whole.
fn split_at_own_pads(tracks: Vec<Track>, pads: &[GatePad]) -> Vec<Track> {
    let mut done = Vec::new();
    let mut todo = tracks;
    'next: while let Some(t) = todo.pop() {
        let (first, last) = (t.pts[0], t.pts[t.pts.len() - 1]);
        for pad in pads.iter().filter(|p| p.net == t.net && p.layers.contains(&t.layer.as_str())) {
            if pad.geom.contains(first) || pad.geom.contains(last) {
                continue;
            }
            for k in 0..t.pts.len() - 1 {
                let Some((x, y)) = pad.deepest_on(t.pts[k], t.pts[k + 1]) else { continue };
                let cut = IrPoint { x: Nm::kiround(x), y: Nm::kiround(y) };
                if !pad.geom.contains(cut) {
                    continue;
                }
                let mut head: Vec<IrPoint> = t.pts[..=k].to_vec();
                let mut tail: Vec<IrPoint> = vec![cut];
                if head.last() != Some(&cut) {
                    head.push(cut);
                }
                tail.extend(t.pts[k + 1..].iter().copied().filter(|&p| p != cut));
                for pts in [head, tail] {
                    if pts.len() >= 2 {
                        todo.push(Track { pts, ..t.clone() });
                    }
                }
                continue 'next;
            }
        }
        done.push(t);
    }
    done
}

/// The runs of track that leave a pad only to come back into it, with
/// nothing else on the way, dropped: FreeRouting's exit stub turning back
/// over its own pin, once [`split_at_own_pads`] has cut it at the pad.
/// Nothing they join is joined otherwise, for the pad joins it.
fn drop_pad_loops(mut tracks: Vec<Track>, vias: &[IrVia], pads: &[GatePad]) -> Vec<Track> {
    loop {
        // Where a run may not pass through: a pad or via of its net, or a
        // point more than two track ends meet at.
        let pad_at = |t: &Track, p: IrPoint| pads.iter().position(|pad| pad.net == t.net && pad.layers.contains(&t.layer.as_str()) && pad.geom.contains(p));
        let via_at = |t: &Track, p: IrPoint| vias.iter().any(|v| v.net == t.net && v.at == p);
        let ends_at = |t: &Track, p: IrPoint| tracks.iter().filter(|o| o.net == t.net && o.layer == t.layer && (o.pts[0] == p || o.pts[o.pts.len() - 1] == p)).count();
        let mut drop: Option<Vec<usize>> = None;
        let starts = tracks.iter().enumerate().flat_map(|(i, t)| [(i, t.pts[0], t.pts[t.pts.len() - 1]), (i, t.pts[t.pts.len() - 1], t.pts[0])]);
        'search: for (i, from, to) in starts {
            let t = &tracks[i];
            let Some(pad) = pad_at(t, from) else { continue };
            // Follow the run from the pad on through plain joints.
            let (mut run, mut at, mut cur) = (vec![i], to, i);
            loop {
                if pad_at(&tracks[cur], at).is_some() || via_at(&tracks[cur], at) || ends_at(&tracks[cur], at) != 2 {
                    break;
                }
                let next = tracks.iter().enumerate().find(|(j, o)| !run.contains(j) && o.net == t.net && o.layer == t.layer && (o.pts[0] == at || o.pts[o.pts.len() - 1] == at));
                let Some((j, o)) = next else { break };
                at = if o.pts[0] == at { o.pts[o.pts.len() - 1] } else { o.pts[0] };
                run.push(j);
                cur = j;
            }
            if pad_at(&tracks[cur], at) == Some(pad) {
                drop = Some(run);
                break 'search;
            }
        }
        let Some(run) = drop else { return tracks };
        let mut i = 0;
        tracks.retain(|_| {
            i += 1;
            !run.contains(&(i - 1))
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eda_model::ir::Side;
    use eda_model::units::mm;
    use eda_model::footprint::PadShape as ModelPadShape;

    fn pad(x: Nm, y: Nm, shape: ModelPadShape) -> PlacedPad {
        PlacedPad { number: "1".into(), center: IrPoint { x, y }, size: (mm(1.0), mm(1.0)), through_hole: false, shape, roundrect_ratio: None, pieces: Vec::new() }
    }

    fn track(pts: &[(Nm, Nm)]) -> Track {
        Track { id: String::new(), net: "A".into(), pins: Vec::new(), layer: "F.Cu".into(), width: mm(0.2), pts: pts.iter().map(|&(x, y)| IrPoint { x, y }).collect(), arc_mid_offset: None }
    }

    fn gate_pads(pads: &[PlacedPad]) -> Vec<GatePad<'_>> {
        pads.iter().map(|g| GatePad { geom: g, net: "A", layers: vec!["F.Cu"] }).collect()
    }

    #[test]
    fn a_track_through_a_pad_of_its_net_ends_in_it() {
        for shape in [ModelPadShape::Rect, ModelPadShape::RoundRect, ModelPadShape::Circle] {
            let pads = [pad(Nm::ZERO, Nm::ZERO, shape)];
            let split = split_at_own_pads(vec![track(&[(mm(-3.0), mm(0.1)), (mm(3.0), mm(0.1))])], &gate_pads(&pads));
            assert_eq!(split.len(), 2, "{shape:?}");
            for t in &split {
                assert!(pads[0].contains(t.pts[0]) || pads[0].contains(t.pts[t.pts.len() - 1]), "{shape:?}: {:?}", t.pts);
            }
        }
        // Grazing a rounded corner is not running through it.
        let pads = [pad(Nm::ZERO, Nm::ZERO, ModelPadShape::Circle)];
        assert_eq!(split_at_own_pads(vec![track(&[(mm(-3.0), mm(0.6)), (mm(3.0), mm(0.6))])], &gate_pads(&pads)).len(), 1);
    }

    #[test]
    fn a_run_back_into_its_own_pad_goes() {
        let pads = [pad(Nm::ZERO, Nm::ZERO, ModelPadShape::Rect), pad(mm(5.0), Nm::ZERO, ModelPadShape::Rect)];
        // Out of the first pad and back into it, and on to the second.
        let tracks = vec![track(&[(Nm::ZERO, Nm::ZERO), (Nm::ZERO, mm(2.0))]), track(&[(Nm::ZERO, mm(2.0)), (mm(0.3), mm(2.0)), (mm(0.3), mm(0.3))]), track(&[(mm(0.3), mm(0.3)), (mm(5.0), Nm::ZERO)])];
        let kept = drop_pad_loops(tracks, &[], &gate_pads(&pads));
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].pts[0], IrPoint { x: mm(0.3), y: mm(0.3) });
        // A via on the way keeps the run: it may lead elsewhere.
        let tracks = vec![track(&[(Nm::ZERO, Nm::ZERO), (Nm::ZERO, mm(2.0))]), track(&[(Nm::ZERO, mm(2.0)), (mm(0.3), mm(0.3))])];
        let via = IrVia { id: String::new(), net: "A".into(), at: IrPoint { x: Nm::ZERO, y: mm(2.0) }, drill: mm(0.3), diameter: mm(0.6), from_layer: "F.Cu".into(), to_layer: "B.Cu".into() };
        assert_eq!(drop_pad_loops(tracks, &[via], &gate_pads(&pads)).len(), 2);
    }

    /// A net class with its own `clearance` -- an "escape" class narrower
    /// than the board default -- must reach the router's clearance matrix
    /// as its own class, both to itself and to the default class, not
    /// silently collapse onto the board-wide value the way a class with
    /// only a custom `track_width` already did before `clearance` existed
    /// on `NetClass`.
    #[test]
    fn a_net_classs_own_clearance_reaches_the_router_matrix() {
        use eda_model::ir::{FootprintInstance, PlacementSection, Provenance};
        use eda_model::{Footprint, Net, NetClass, Pad, PadKind, Part, Pin, PinKind};

        let pad1 = Footprint {
            name: "PAD1".into(),
            pads: vec![Pad { opposite_side: false, ext: Default::default(), number: "1".into(), at: (Nm::ZERO, Nm::ZERO), size: (mm(1.0), mm(1.0)), shape: ModelPadShape::Rect, kind: PadKind::Smd, drill: None, drill_slot: None, rot: 0, roundrect_ratio: None }],
            courtyard: None,
            model: None,
            courtyard_outlines: vec![],
            models3d: vec![],
            art: Default::default(),
            library: None,
        };
        let part = |r: &str| Part {
            reference: r.into(),
            mpn: None,
            lcsc: None,
            value: None,
            package: Some("PAD1".into()),
            footprint: Some("PAD1".into()),
            symbol: None,
            datasheet: None,
            pins: vec![Pin { number: "1".into(), name: None, kind: PinKind::Signal }],
            body_nm: None,
            edge: None,
        };
        let model = ConstraintModel {
            parts: vec![part("P1"), part("P2"), part("P3")],
            nets: vec![
                Net { name: "A".into(), pins: vec!["P1.1".into()] },
                Net { name: "CC1".into(), pins: vec!["P2.1".into()] },
                Net { name: "CC2".into(), pins: vec!["P3.1".into()] },
            ],
            footprints: vec![pad1],
            board: BoardRules {
                clearance: mm(0.2),
                net_classes: vec![NetClass { name: "cc_escape".into(), nets: vec!["CC1".into(), "CC2".into()], track_width: Some(mm(0.15)), clearance: Some(mm(0.15)), via_diameter: None, via_drill: None, microvia_diameter: None, microvia_drill: None, diff_pair_width: None, diff_pair_gap: None, diff_pair_via_gap: None, priority: 0 }],
                ..BoardRules::default()
            },
            ..Default::default()
        };
        let placement = PlacementSection {
            outline: vec![IrPoint { x: Nm::ZERO, y: Nm::ZERO }, IrPoint { x: mm(10.0), y: Nm::ZERO }, IrPoint { x: mm(10.0), y: mm(10.0) }, IrPoint { x: Nm::ZERO, y: mm(10.0) }],
            footprints: vec![
                FootprintInstance { id: "P1".into(), at: IrPoint { x: mm(1.0), y: mm(1.0) }, rot: 0, side: Side::Top, label: Default::default() },
                FootprintInstance { id: "P2".into(), at: IrPoint { x: mm(3.0), y: mm(1.0) }, rot: 0, side: Side::Top, label: Default::default() },
                FootprintInstance { id: "P3".into(), at: IrPoint { x: mm(5.0), y: mm(1.0) }, rot: 0, side: Side::Top, label: Default::default() },
            ],
            modules: Vec::new(),
        };
        let design = Design {
            footprint_library: None, sheet_contents: None, bus_aliases: vec![], symbol_library: None,
            schema: eda_model::ir::SCHEMA_VERSION,
            provenance: Provenance { engine_version: "test".into(), intent_hash: "x".into(), seed: 0, stage_hashes: vec![] },
            schematic: None, nets: None,
            placement: Some(placement),
            routing: None,
            drawings: None,
        };
        let plan = Plan::of(&design, &model, &model.board).expect("plan builds");
        let board = board_from_design(&design, &model, &model.board).expect("board builds");

        // `net_classes[0]` is the router's own structural default, added
        // regardless of the rules; `net_classes[1..]` mirror `plan.classes`
        // in order (see `board_from_design`), so a `PlanNet.class` index
        // shifts by one to land on the matching `NetClass`.
        let class_for = |net: &str| {
            let plan_net = plan.nets.iter().find(|n| n.name == net).expect("net placed");
            board.rules.net_classes[plan_net.class + 1].trace_clearance_class
        };
        let default_trace_class = class_for("A");
        let escape_trace_class = class_for("CC1");
        assert_eq!(escape_trace_class, class_for("CC2"), "CC1 and CC2 share the escape class");
        assert_ne!(escape_trace_class, default_trace_class, "the escape class must not collapse onto the default's clearance row");

        let layer = 0;
        // Both raw values carry `Plan`'s own rounding margin (see
        // `ROUNDING_MARGIN`), the same way `plan.clearance` itself does.
        let escape_nm = |raw: i64| (raw - ROUNDING_MARGIN) * NM_PER_UNIT;
        assert_eq!(escape_nm(board.rules.clearance.get(escape_trace_class, escape_trace_class, layer)), 150_000, "the escape class's clearance to its own copper");
        assert_eq!(escape_nm(board.rules.clearance.get(escape_trace_class, default_trace_class, layer)), 150_000, "and to the default class's copper -- this is what lets it actually escape past a neighbour on the default class");
        assert_eq!(escape_nm(board.rules.clearance.get(default_trace_class, default_trace_class, layer)), 200_000, "the default class keeps the board's own clearance, untouched by the escape class existing");
    }

    /// A 10 x 10 mm board, net A from a pad at (2, 5) mm to one at (8, 5) mm, with `cutouts` drawn on Edge.Cuts.
    fn two_pads_with_cutouts(cutouts: Vec<eda_model::ir::Shape>) -> (Design, ConstraintModel) {
        use eda_model::ir::{DrawingsSection, FootprintInstance, PlacementSection, Provenance};
        use eda_model::{Footprint, Net, Pad, PadKind, Part, Pin, PinKind};
        let pad1 = Footprint {
            name: "PAD1".into(),
            pads: vec![Pad { opposite_side: false, ext: Default::default(), number: "1".into(), at: (Nm::ZERO, Nm::ZERO), size: (mm(1.0), mm(1.0)), shape: ModelPadShape::Rect, kind: PadKind::Smd, drill: None, drill_slot: None, rot: 0, roundrect_ratio: None }],
            courtyard: None,
            model: None,
            courtyard_outlines: vec![],
            models3d: vec![],
            art: Default::default(),
            library: None,
        };
        let part = |r: &str| Part {
            reference: r.into(),
            mpn: None,
            lcsc: None,
            value: None,
            package: Some("PAD1".into()),
            footprint: Some("PAD1".into()),
            symbol: None,
            datasheet: None,
            pins: vec![Pin { number: "1".into(), name: None, kind: PinKind::Signal }],
            body_nm: None,
            edge: None,
        };
        let model = ConstraintModel {
            parts: vec![part("P1"), part("P2")],
            nets: vec![Net { name: "A".into(), pins: vec!["P1.1".into(), "P2.1".into()] }],
            footprints: vec![pad1],
            board: BoardRules { clearance: mm(0.2), ..BoardRules::default() },
            ..Default::default()
        };
        let at = |x: f64, y: f64| IrPoint { x: mm(x), y: mm(y) };
        let placement = PlacementSection {
            outline: vec![at(0.0, 0.0), at(10.0, 0.0), at(10.0, 10.0), at(0.0, 10.0)],
            footprints: vec![
                FootprintInstance { id: "P1".into(), at: at(2.0, 5.0), rot: 0, side: Side::Top, label: Default::default() },
                FootprintInstance { id: "P2".into(), at: at(8.0, 5.0), rot: 0, side: Side::Top, label: Default::default() },
            ],
            modules: Vec::new(),
        };
        let design = Design {
            footprint_library: None,
            sheet_contents: None,
            bus_aliases: vec![],
            symbol_library: None,
            schema: eda_model::ir::SCHEMA_VERSION,
            provenance: Provenance { engine_version: "test".into(), intent_hash: "x".into(), seed: 0, stage_hashes: vec![] },
            schematic: None,
            nets: None,
            placement: Some(placement),
            routing: None,
            drawings: (!cutouts.is_empty()).then(|| DrawingsSection { shapes: cutouts, ..Default::default() }),
        };
        (design, model)
    }

    /// Bug 17's normalization loop, the smallest case: a free trace crossing a fixed trace of its net. FreeRouting 2.5 splits neither
    /// the fixed trace nor joins anything to it (`fr25_normalization`), so the free trace is cut at the crossing, joined again (its two
    /// halves meet nothing else there), cut again, down to the depth limit, and `normalize_traces` finds "something changed" round after
    /// round: without `MAX_NORMALIZE_ITERATIONS` it never returned. It now gives up on the net after 2000 rounds, the fixed trace as it
    /// was. v1.9 (`fr25_normalization` off) splits the fixed trace too, and settles in one round.
    #[test]
    fn normalizing_a_trace_across_a_fixed_one_ends() {
        let (design, model) = two_pads_with_cutouts(Vec::new());
        let board = board_from_design(&design, &model, &model.board).unwrap();
        let b = board.bounds;
        let (cx, cy) = ((b.ll.x + b.ur.x) / 2, b.ll.y + (b.ur.y - b.ll.y) / 5);
        let d = (b.ur.x - b.ll.x) / 10;
        let run = |fr25: bool| {
            let mut rb = RoutingBoard::new(board.clone());
            rb.fr25_normalization = fr25;
            let hw = rb.board.rules.min_trace_half_width.max(1);
            let fixed = rb.insert_trace_without_cleaning(Polyline::from_points(&[IntPoint::new(cx - d, cy), IntPoint::new(cx + d, cy)]), 0, hw, &[1], 1, FixedState::UserFixed).unwrap();
            let free = rb.insert_trace_without_cleaning(Polyline::from_points(&[IntPoint::new(cx, cy - d), IntPoint::new(cx, cy + d)]), 0, hw, &[1], 1, FixedState::Unfixed).unwrap();
            let t = std::time::Instant::now();
            let changed = rb.normalize_traces(1);
            let traces: Vec<usize> = rb.items_in_order().into_iter().filter(|&i| rb.is_trace(i) && rb.item(i).nets == [1]).collect();
            (rb.is_on_board(fixed), rb.is_on_board(free), changed, traces.len(), rb.normalize_suppressed.contains(&1), t.elapsed())
        };
        let (fixed_on, free_on, changed, traces, suppressed, took) = run(true);
        assert!(fixed_on && !free_on, "the fixed trace stays as it was; the free one was cut");
        assert_eq!((changed, traces, suppressed), (Ok(true), 3, true), "2.5: the net is given up on, the free trace cut at the crossing");
        assert!(took < std::time::Duration::from_secs(30), "{took:?}");
        let (fixed_on, _, changed, traces, suppressed, _) = run(false);
        assert_eq!((fixed_on, changed, traces, suppressed), (false, Ok(true), 4, false), "v1.9: both traces split at the crossing");
    }

    fn edge_rect(x0: f64, y0: f64, x1: f64, y1: f64) -> eda_model::ir::Shape {
        eda_model::ir::Shape::Rect { id: "cut".into(), layer: "Edge.Cuts".into(), stroke_width: mm(0.05), filled: false, start: IrPoint { x: mm(x0), y: mm(y0) }, end: IrPoint { x: mm(x1), y: mm(y1) } }
    }

    fn edge_circle(cx: f64, cy: f64, r: f64) -> eda_model::ir::Shape {
        eda_model::ir::Shape::Circle { id: "hole".into(), layer: "Edge.Cuts".into(), stroke_width: mm(0.05), filled: false, center: IrPoint { x: mm(cx), y: mm(cy) }, end: IrPoint { x: mm(cx + r), y: mm(cy) } }
    }

    type P = (f64, f64);

    fn seg_point_distance(a: P, b: P, p: P) -> f64 {
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let len2 = dx * dx + dy * dy;
        let t = if len2 == 0.0 { 0.0 } else { (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len2).clamp(0.0, 1.0) };
        ((a.0 + t * dx - p.0).powi(2) + (a.1 + t * dy - p.1).powi(2)).sqrt()
    }

    fn segments_cross(a: P, b: P, c: P, d: P) -> bool {
        let side = |p: P, q: P, r: P| (q.0 - p.0) * (r.1 - p.1) - (q.1 - p.1) * (r.0 - p.0);
        let (d1, d2, d3, d4) = (side(c, d, a), side(c, d, b), side(a, b, c), side(a, b, d));
        (d1 > 0.0) != (d2 > 0.0) && (d3 > 0.0) != (d4 > 0.0)
    }

    fn point_in_ring(ring: &[P], p: P) -> bool {
        let mut inside = false;
        for i in 0..ring.len() {
            let (a, b) = (ring[i], ring[(i + 1) % ring.len()]);
            if (a.1 > p.1) != (b.1 > p.1) && p.0 < a.0 + (p.1 - a.1) * (b.0 - a.0) / (b.1 - a.1) {
                inside = !inside;
            }
        }
        inside
    }

    /// The least distance, nm, from the copper edge of the routing's tracks and vias to the rim of `ring`, and whether any of them lies in it.
    fn copper_to_ring(routing: &RoutingSection, ring: &[P]) -> (f64, bool) {
        let mut least = f64::INFINITY;
        let mut inside = false;
        let pt = |p: &IrPoint| (p.x.get() as f64, p.y.get() as f64);
        let dist = |a: P, b: P| -> f64 {
            let mut d = f64::INFINITY;
            for i in 0..ring.len() {
                let (c, e) = (ring[i], ring[(i + 1) % ring.len()]);
                if segments_cross(a, b, c, e) {
                    return 0.0;
                }
                d = d.min(seg_point_distance(a, b, c)).min(seg_point_distance(c, e, a)).min(seg_point_distance(c, e, b));
            }
            d
        };
        for t in &routing.tracks {
            for w in t.pts.windows(2) {
                let (a, b) = (pt(&w[0]), pt(&w[1]));
                inside |= point_in_ring(ring, a) || point_in_ring(ring, b);
                least = least.min(dist(a, b) - t.width.get() as f64 / 2.0);
            }
        }
        for v in &routing.vias {
            let c = pt(&v.at);
            inside |= point_in_ring(ring, c);
            least = least.min(dist(c, c) - v.diameter.get() as f64 / 2.0);
        }
        (least, inside)
    }

    /// UI-LEFT R4, GAPS item 27: the board's cutouts are keep-outs on every signal layer, written to the DSN as KiCad's `fillBOUNDARY`
    /// writes them and built into the board the router routes, so the route goes round a cutout with the edge clearance kept -- where,
    /// without it, the straight route crosses the cutout's place.
    #[test]
    fn a_route_goes_round_a_cutout_with_the_edge_clearance() {
        let cut = [(4.0, 3.0), (6.0, 3.0), (6.0, 7.0), (4.0, 7.0)].map(|(x, y)| (x * 1e6, y * 1e6));
        let (design, model) = two_pads_with_cutouts(Vec::new());
        let plain = route_design(&design, &model, &model.board, 20, 2).expect("routes");
        assert!(plain.unrouted.is_empty());
        assert!(copper_to_ring(&plain.routing, &cut).0 <= 0.0, "with no cutout the route runs through its place: {:?}", plain.routing.tracks);
        assert!(!to_dsn(&design, &model, &model.board).unwrap().contains("cutout"), "a board without cutouts writes the DSN it wrote before");

        let (design, model) = two_pads_with_cutouts(vec![edge_rect(4.0, 3.0, 6.0, 7.0)]);
        let dsn = to_dsn(&design, &model, &model.board).unwrap();
        assert!(dsn.contains("(clearance 507 (type cutout_default))"), "{dsn}");
        assert!(dsn.contains("(keepout \"\" (polygon signal 0 ") && dsn.contains(") (clearance_class cutout))"), "{dsn}");
        let board = board_from_design(&design, &model, &model.board).unwrap();
        let cutouts: Vec<&Item> = board.items.iter().filter(|i| matches!(i.kind, ItemKind::Area { kind: AreaKind::Keepout, shape: AreaShape::Polygon(_), .. })).collect();
        assert_eq!(cutouts.len(), board.layer_count(), "one keep-out per signal layer");
        let class = cutouts[0].clearance_class;
        for l in 0..board.layer_count() {
            assert_eq!(board.rules.clearance.get(class, 1, l as i32), 5070, "the edge clearance, the curve error and the rounding margin");
        }
        let routed = route_design(&design, &model, &model.board, 20, 2).expect("routes");
        assert!(routed.unrouted.is_empty(), "the route goes round: {:?}", routed.unrouted);
        let (least, inside) = copper_to_ring(&routed.routing, &cut);
        assert!(!inside && least >= 500_000.0 - 1_000.0, "copper {least} nm from the cutout's rim: {:?}", routed.routing.tracks);
    }

    /// Bug 22: a front footprint's SMD pad drawn on `B.Cu` alone (an exposed pad's back-side copper) is copper on the back layer, as
    /// KiCad's `specctra_export.cpp` builds each padstack from `PAD::GetLayerSet()`. U1 stands between P1 and P2 with an F.Cu wall the
    /// full height of the board and a 2 x 6 mm B.Cu pad; the route must drop to B.Cu and go round the B.Cu pad, where with the pad's
    /// layer taken from the footprint's side (both pads on F.Cu) it ran straight across it.
    #[test]
    fn a_front_footprints_back_pad_blocks_the_back_layer() {
        use eda_model::{Footprint, Pad, PadKind, Part, Pin, PinKind};
        let (mut design, mut model) = two_pads_with_cutouts(Vec::new());
        let smd = |number: &str, size: (f64, f64), opposite_side: bool| Pad {
            opposite_side,
            ext: Default::default(),
            number: number.into(),
            at: (Nm::ZERO, Nm::ZERO),
            size: (mm(size.0), mm(size.1)),
            shape: ModelPadShape::Rect,
            kind: PadKind::Smd,
            drill: None,
            drill_slot: None,
            rot: 0,
            roundrect_ratio: None,
        };
        let wall = Footprint { name: "WALL".into(), pads: vec![smd("1", (0.5, 9.8), false), smd("2", (2.0, 6.0), true)], ..model.footprints[0].clone() };
        model.footprints.push(wall);
        let pins = ["1", "2"].map(|n| Pin { number: n.into(), name: None, kind: PinKind::Signal }).to_vec();
        model.parts.push(Part { reference: "U1".into(), package: Some("WALL".into()), footprint: Some("WALL".into()), pins, ..model.parts[0].clone() });
        let placement = design.placement.as_mut().unwrap();
        let mut u1 = placement.footprints[0].clone();
        u1.id = "U1".into();
        u1.at = IrPoint { x: mm(5.0), y: mm(5.0) };
        placement.footprints.push(u1);

        let dsn = to_dsn(&design, &model, &model.board).unwrap();
        assert!(dsn.contains("(shape (rect \"B.Cu\" -1000 -3000 1000 3000))"), "the B.Cu pad's padstack is on B.Cu: {dsn}");
        let routed = route_design(&design, &model, &model.board, 20, 2).expect("routes");
        assert!(routed.unrouted.is_empty(), "{:?}", routed.unrouted);
        assert!(routed.routing.tracks.iter().any(|t| t.layer == "B.Cu"), "the F.Cu wall sends the route to B.Cu: {:?}", routed.routing.tracks);
        let back = RoutingSection { tracks: routed.routing.tracks.iter().filter(|t| t.layer == "B.Cu").cloned().collect(), ..routed.routing.clone() };
        let back = RoutingSection { vias: Vec::new(), ..back };
        let pad = [(4.0, 2.0), (6.0, 2.0), (6.0, 8.0), (4.0, 8.0)].map(|(x, y)| (x * 1e6, y * 1e6));
        let (least, inside) = copper_to_ring(&back, &pad);
        assert!(!inside && least >= 200_000.0 - 1_000.0, "B.Cu copper {least} nm from U1's B.Cu pad: {:?}", back.tracks);
    }

    /// Pad-gap keep-outs only between fine-pitch pins (closer than `FINE_PITCH_NM` centre to centre): a 0.5 mm-pitch row has one in
    /// each gap, a 0.65 mm-pitch row and a 1206's two pads none -- there the clearance rules decide whether a track fits, as in KiCad.
    #[test]
    fn pad_gap_strips_only_between_fine_pitch_pins() {
        let pad = |x: f64, w: f64, h: f64| PlacedPad {
            number: String::new(),
            center: IrPoint { x: mm(x), y: Nm::ZERO },
            size: (mm(w), mm(h)),
            through_hole: false,
            shape: ModelPadShape::Rect,
            roundrect_ratio: None,
            pieces: Vec::new(),
        };
        let row = |pitch: f64| (0..4).map(|i| pad(i as f64 * pitch, 0.3, 1.2)).collect::<Vec<_>>();
        let max_gap = mm(2.0);
        let fine = pad_gap_strips(&row(0.5), max_gap);
        assert_eq!(fine.len(), 3, "one strip per gap of a 0.5 mm row: {fine:?}");
        assert!(pad_gap_strips(&row(0.65), max_gap).is_empty(), "0.65 mm pitch is not fine pitch");
        let r1206 = [pad(0.0, 1.0, 1.6), pad(2.8, 1.0, 1.6)];
        assert!(pad_gap_strips(&r1206, max_gap).is_empty(), "nothing under a passive's body");
    }

    /// With `fanout`, each SMD pin of a plane net gets FreeRouting 2.5's escape before the passes: a trace on the pin's layer to a via
    /// of the net no nearer the pin's centre than 2.5 mm (`min_escape_length_mm`), the via reaching the plane, so the pins connect
    /// through it and no trace runs pin to pin. [`zoned_board`] with its GND pads SMD and In1.Cu a signal layer, the GND zone conduction
    /// copper on it: on a `power` layer, out of routing, neither the port nor FreeRouting 2.5 drills an SMD pin's via down to the plane
    /// (`MazeSearchAlgo` takes no drill onto an inactive signal layer), with or without fanout.
    #[test]
    fn fanout_takes_each_smd_pin_of_a_plane_net_to_a_via() {
        let (design, mut model) = zoned_board(true);
        model.board.layer_setup = Default::default();
        for p in &mut model.parts {
            if p.reference.starts_with('G') {
                p.footprint = Some("PAD1".into());
                p.package = Some("PAD1".into());
            }
        }
        if let Some(path) = std::env::var_os("FANOUT_TEST_DSN") {
            std::fs::write(path, to_dsn(&design, &model, &model.board).unwrap()).unwrap();
        }
        // The fanout alone, before any pass: each GND pin escapes to a via. The search drills no nearer the pin than 2.5 mm (here
        // 2.72 mm, at (4.2287, 8.44) mm); pulling the escape tight then draws the via in, as FreeRouting's `optChangedArea` does. With
        // the shortest escape longer than the board, nothing escapes.
        let board = board_from_design(&design, &model, &model.board).unwrap();
        let defaults = crate::autoroute::fanout::FanoutSettings::defaults((UNITS_PER_UM * 1000) as f64);
        let mut rb = RoutingBoard::new(board.clone());
        rb.smd_via_discount = true;
        let passes = crate::autoroute::fanout::fanout_board(&mut rb, &defaults);
        assert_eq!(passes[0].routed, 2, "{passes:?}");
        let pins = [IntPoint::new(20_000, 100_000), IntPoint::new(180_000, 100_000)];
        let vias: Vec<IntPoint> = rb.items_in_order().into_iter().filter_map(|i| match rb.item(i).kind { ItemKind::Via { center, .. } => Some(center), _ => None }).collect();
        assert_eq!(vias.len(), 2, "{vias:?}");
        for pin in pins {
            let near = vias.iter().map(|v| FloatPoint::from_int(*v).distance(&FloatPoint::from_int(pin))).fold(f64::INFINITY, f64::min);
            assert!(near <= 45_000.0, "the pin at {pin:?} fans out to a via {near} units away: {vias:?}");
        }
        let mut rb = RoutingBoard::new(board);
        let far = crate::autoroute::fanout::FanoutSettings { min_escape_length: 300_000.0, ..defaults };
        let g1 = rb.items_in_order().into_iter().find(|&i| matches!(rb.item(i).kind, ItemKind::Pin { center, .. } if center == pins[0])).unwrap();
        assert_eq!(crate::autoroute::fanout::fanout_pin(&mut rb, g1, 100, &far), crate::autoroute::fanout::FanoutResult::NotRouted);
        // The whole run: everything connects, as without the fanout. The fanout vias stay where the passes and their pulling
        // tight leave them, as FreeRouting 2.5 places them on this board (its session's GND via at (3004.1, 9664.6) um).
        let route = |fanout: bool| {
            let mut opts = RouteOptions::new(20, 0);
            opts.fanout = fanout;
            route_design_with(&design, &model, &model.board, &opts).expect("routes")
        };
        let routed = route(true);
        assert!(routed.unrouted.is_empty(), "{:?}", routed.unrouted);
        assert!(routed.routing.vias.iter().any(|v| v.net == "GND" && v.at == IrPoint { x: Nm::new(3_004_100), y: Nm::new(9_664_600) }), "{:?}", routed.routing.vias);
        assert!(route(false).unrouted.is_empty());
    }

    /// A reference designator's label is silkscreen, no copper obstacle: KiCad's Specctra export writes no keep-out for text
    /// (`specctra_export.cpp` keeps out copper-less holes, rule areas and the board's cutouts only), so neither the DSN nor the board has
    /// one for a part's label.
    #[test]
    fn a_refdes_label_is_no_keepout() {
        let (design, model) = two_pads_with_cutouts(Vec::new());
        let placement = design.placement.as_ref().unwrap();
        for fp in &placement.footprints {
            let part = model.part(&fp.id).unwrap();
            assert!(eda_model::footprint::placed_refdes_box(&model, &placement.outline, part, fp).is_some(), "{} has a label", fp.id);
        }
        let plan = Plan::of(&design, &model, &model.board).unwrap();
        assert!(plan.keepouts.is_empty(), "no keep-out for a label: {:?}", plan.keepouts.iter().map(|k| k.rect).collect::<Vec<_>>());
        assert!(!to_dsn(&design, &model, &model.board).unwrap().contains("(keepout \"\" (rect"));
        let board = board_from_design(&design, &model, &model.board).unwrap();
        assert!(!board.items.iter().any(|i| matches!(i.kind, ItemKind::Area { kind: AreaKind::Keepout, .. })), "no keep-out area on the board");
    }

    /// A round cutout (an Edge.Cuts circle, flattened as `ConvertOutlineToPolygon` flattens it) holds the route off as a rectangle does.
    #[test]
    fn a_route_goes_round_a_round_cutout() {
        let (design, model) = two_pads_with_cutouts(vec![edge_circle(5.0, 5.0, 1.5)]);
        let routed = route_design(&design, &model, &model.board, 20, 2).expect("routes");
        assert!(routed.unrouted.is_empty(), "{:?}", routed.unrouted);
        let ring: Vec<P> = (0..360).map(|i| {
            let a = (i as f64).to_radians();
            (5e6 + 1.5e6 * a.cos(), 5e6 + 1.5e6 * a.sin())
        }).collect();
        let (least, inside) = copper_to_ring(&routed.routing, &ring);
        assert!(!inside && least >= 500_000.0 - 1_000.0, "copper {least} nm from the hole's rim: {:?}", routed.routing.tracks);
    }

    /// A 20 x 12 mm four-layer board, In1.Cu typed `power`: GND on two through-hole pads with a zone over the whole of In1.Cu, VCC on two SMD pads with a zone
    /// round both on F.Cu, and net A from (3, 6) to (17, 6) mm, straight through the VCC zone.
    fn zoned_board(zones_are_obstacles: bool) -> (Design, ConstraintModel) {
        use eda_model::ir::{FootprintInstance, PlacementSection, Provenance, Zone};
        use eda_model::{Footprint, Net, Pad, PadKind, Part, Pin, PinKind};
        let footprint = |name: &str, kind: PadKind, size: f64| Footprint {
            name: name.into(),
            pads: vec![Pad {
                opposite_side: false,
                ext: Default::default(),
                number: "1".into(),
                at: (Nm::ZERO, Nm::ZERO),
                size: (mm(size), mm(size)),
                shape: ModelPadShape::Rect,
                kind,
                drill: (kind == PadKind::ThroughHole).then(|| mm(0.8)),
                drill_slot: None,
                rot: 0,
                roundrect_ratio: None,
            }],
            courtyard: None,
            model: None,
            courtyard_outlines: vec![],
            models3d: vec![],
            art: Default::default(),
            library: None,
        };
        let part = |r: &str, fp: &str| Part {
            reference: r.into(),
            mpn: None,
            lcsc: None,
            value: None,
            package: Some(fp.into()),
            footprint: Some(fp.into()),
            symbol: None,
            datasheet: None,
            pins: vec![Pin { number: "1".into(), name: None, kind: PinKind::Signal }],
            body_nm: None,
            edge: None,
        };
        let mut tuning = eda_model::RoutingTuning::default();
        tuning.zones_are_obstacles = zones_are_obstacles;
        let mut layer_setup = eda_model::layers::LayerSetup::default();
        layer_setup.types.insert("In1.Cu".into(), eda_model::layers::LayerType::Power);
        let model = ConstraintModel {
            parts: vec![part("G1", "TH1"), part("G2", "TH1"), part("V1", "PAD1"), part("V2", "PAD1"), part("A1", "PAD1"), part("A2", "PAD1")],
            nets: vec![
                Net { name: "GND".into(), pins: vec!["G1.1".into(), "G2.1".into()] },
                Net { name: "VCC".into(), pins: vec!["V1.1".into(), "V2.1".into()] },
                Net { name: "A".into(), pins: vec!["A1.1".into(), "A2.1".into()] },
            ],
            footprints: vec![footprint("PAD1", PadKind::Smd, 1.0), footprint("TH1", PadKind::ThroughHole, 1.6)],
            board: BoardRules { clearance: mm(0.2), layers: ["F.Cu", "In1.Cu", "In2.Cu", "B.Cu"].map(String::from).to_vec(), tuning, layer_setup, ..BoardRules::default() },
            ..Default::default()
        };
        let at = |x: f64, y: f64| IrPoint { x: mm(x), y: mm(y) };
        let fp = |id: &str, x: f64, y: f64| FootprintInstance { id: id.into(), at: at(x, y), rot: 0, side: Side::Top, label: Default::default() };
        let placement = PlacementSection {
            outline: vec![at(0.0, 0.0), at(20.0, 0.0), at(20.0, 12.0), at(0.0, 12.0)],
            footprints: vec![fp("G1", 2.0, 10.0), fp("G2", 18.0, 10.0), fp("V1", 8.5, 6.0), fp("V2", 11.5, 6.0), fp("A1", 3.0, 6.0), fp("A2", 17.0, 6.0)],
            modules: Vec::new(),
        };
        let zone = |id: &str, net: &str, layer: &str, ring: &[(f64, f64)]| Zone { id: id.into(), net: net.into(), layer: layer.into(), outline: ring.iter().map(|&(x, y)| at(x, y)).collect(), ..Default::default() };
        let zones = vec![
            zone("zone_gnd", "GND", "In1.Cu", &[(0.5, 0.5), (19.5, 0.5), (19.5, 11.5), (0.5, 11.5)]),
            zone("zone_vcc", "VCC", "F.Cu", &VCC_ZONE),
        ];
        let routing = RoutingSection {
            tracks: vec![],
            vias: vec![],
            zones,
            track_width_presets: Default::default(),
            via_presets: Default::default(),
            diff_pair_presets: Default::default(),
            teardrop_settings: Default::default(),
        };
        let design = Design {
            footprint_library: None,
            sheet_contents: None,
            bus_aliases: vec![],
            symbol_library: None,
            schema: eda_model::ir::SCHEMA_VERSION,
            provenance: Provenance { engine_version: "test".into(), intent_hash: "x".into(), seed: 0, stage_hashes: vec![] },
            schematic: None,
            nets: None,
            placement: Some(placement),
            routing: Some(routing),
            drawings: None,
        };
        (design, model)
    }

    /// The VCC zone of [`zoned_board`], mm.
    const VCC_ZONE: [(f64, f64); 4] = [(7.0, 4.0), (13.0, 4.0), (13.0, 8.0), (7.0, 8.0)];

    /// Bug 8: the design's copper zones reach the router as KiCad's Specctra export writes them -- a `(wire (polygon ..) (type protect))`
    /// of the zone's net per copper layer (the DSN writes a zone on a `power` layer as that layer's `(plane ..)`, as the port routes it), which FreeRouting reads as user-fixed conduction copper of the net -- so a net whose pads the
    /// zones join is not routed at all, and is not reported unrouted; a zone on a layer typed `power` is the layer's plane, the layer out
    /// of routing, as FreeRouting keeps a power layer with a `(plane ..)` on it; on a signal layer the same zone is conduction copper only.
    #[test]
    fn the_zones_are_copper_the_router_sees() {
        let (design, model) = zoned_board(false);
        let dsn = to_dsn(&design, &model, &model.board).unwrap();
        assert!(dsn.contains("(wire (polygon \"F.Cu\" 0 7000 4000 13000 4000 13000 8000 7000 8000 7000 4000)(net \"VCC\")(type protect))"), "{dsn}");
        // On In1.Cu, typed `power`, the zone is the layer's plane, as the port routes it.
        assert!(dsn.contains("(plane \"GND\" (polygon \"In1.Cu\" 0 ") && !dsn.contains("(net \"GND\")(type protect))"), "{dsn}");

        let board = board_from_design(&design, &model, &model.board).unwrap();
        let areas: Vec<&Item> = board.items.iter().filter(|i| matches!(i.kind, ItemKind::Area { kind: AreaKind::Conduction { is_obstacle: false }, .. })).collect();
        assert_eq!(areas.len(), 2, "one conduction area per zone layer");
        let plan = Plan::of(&design, &model, &model.board).unwrap();
        let net_no = |name: &str| plan.nets.iter().position(|n| n.name == name).unwrap() as i32 + 1;
        for (net, layer) in [("VCC", 0), ("GND", 1)] {
            let a = areas.iter().find(|a| a.nets == vec![net_no(net)]).unwrap_or_else(|| panic!("no area of {net}"));
            assert_eq!((a.first_layer, a.fixed), (layer, FixedState::UserFixed), "{net}: on its layer, protected");
        }
        assert!(board.rules.net(net_no("GND")).unwrap().contains_plane, "the GND zone is on a power layer: a plane net");
        assert!(!board.rules.net(net_no("VCC")).unwrap().contains_plane);
        assert_eq!(board.settings.layer_active, vec![true, false, true, true], "In1.Cu, the plane's layer, is out of routing");
        let mut signal = model.clone();
        signal.board.layer_setup = Default::default();
        let on_signal = board_from_design(&design, &signal, &signal.board).unwrap();
        assert!(!on_signal.rules.net(net_no("GND")).unwrap().contains_plane && on_signal.settings.layer_active == vec![true; 4], "In1.Cu a signal layer: the zone only conducts");

        let routed = route_design(&design, &model, &model.board, 20, 2).expect("routes");
        assert!(routed.unrouted.is_empty(), "{:?}", routed.unrouted);
        let r = &routed.routing;
        for net in ["GND", "VCC"] {
            assert!(!r.tracks.iter().any(|t| t.net == net) && !r.vias.iter().any(|v| v.net == net), "{net} is joined by its zone, and not routed: {:?} {:?}", r.tracks, r.vias);
        }
        assert!(r.tracks.iter().any(|t| t.net == "A"), "A is routed");
        assert_eq!(r.zones.len(), 2, "the design's zones stay as they were");
        assert!(r.tracks.iter().all(|t| t.layer != "In1.Cu"), "nothing on the plane's layer");
        // With the zones crossable (FreeRouting's own default), A takes the short way, through the VCC zone between its pads -- KiCad's
        // refill then flows round the track. `by_default_no_other_net_crosses_a_zone` is the default.
        let ring: Vec<P> = VCC_ZONE.iter().map(|&(x, y)| (x * 1e6, y * 1e6)).collect();
        let on_front = RoutingSection { tracks: r.tracks.iter().filter(|t| t.layer == "F.Cu").cloned().collect(), ..r.clone() };
        assert!(copper_to_ring(&on_front, &ring).0 <= 0.0, "A crosses the zone: {:?}", r.tracks);
    }

    /// Bug 12: by default the design's zones are obstacles to the other nets (`RoutingTuning::zones_are_obstacles`, FreeRouting's
    /// "ignore conduction areas" switched off), and A goes round the VCC zone instead of through it.
    #[test]
    fn by_default_no_other_net_crosses_a_zone() {
        assert!(eda_model::RoutingTuning::default().zones_are_obstacles);
        let (design, model) = zoned_board(true);
        let board = board_from_design(&design, &model, &model.board).unwrap();
        let obstacles: Vec<i32> = board.items.iter().filter_map(|i| match i.kind {
            ItemKind::Area { kind: AreaKind::Conduction { is_obstacle: true }, layer, .. } => Some(layer),
            _ => None,
        }).collect();
        assert_eq!(obstacles, vec![0], "the VCC zone on F.Cu; not the GND plane on In1.Cu (a power layer), which vias pass through");
        let routed = route_design(&design, &model, &model.board, 20, 2).expect("routes");
        assert!(routed.unrouted.is_empty(), "{:?}", routed.unrouted);
        let r = &routed.routing;
        for net in ["GND", "VCC"] {
            assert!(!r.tracks.iter().any(|t| t.net == net) && !r.vias.iter().any(|v| v.net == net), "{net}: {:?} {:?}", r.tracks, r.vias);
        }
        // Every via is copper on F.Cu; A's tracks on F.Cu.
        let on_front = RoutingSection { tracks: r.tracks.iter().filter(|t| t.layer == "F.Cu").cloned().collect(), ..r.clone() };
        let ring: Vec<P> = VCC_ZONE.iter().map(|&(x, y)| (x * 1e6, y * 1e6)).collect();
        let (least, inside) = copper_to_ring(&on_front, &ring);
        assert!(!inside && least >= 200_000.0 - 1_000.0, "A's copper {least} nm from the VCC zone: {:?} {:?}", r.tracks, r.vias);
        assert!(r.tracks.iter().all(|t| t.layer != "In1.Cu"), "nothing crosses the GND zone either");
    }

    /// The windows of a zone's fill are holes of its conduction area, and a rule area is a keep-out on each of its copper layers, as
    /// KiCad's export writes both.
    #[test]
    fn a_zones_fill_windows_and_a_rule_area_reach_the_board() {
        let (mut design, model) = zoned_board(false);
        let at = |x: f64, y: f64| IrPoint { x: mm(x), y: mm(y) };
        let routing = design.routing.as_mut().unwrap();
        routing.zones.push(eda_model::ir::Zone {
            id: "ko".into(),
            layer: "F.Cu".into(),
            layers: vec!["F.Cu".into(), "B.Cu".into()],
            outline: vec![at(14.0, 1.0), at(15.0, 1.0), at(15.0, 2.0), at(14.0, 2.0)],
            is_rule_area: true,
            keepout_vias: true,
            keepout_tracks: false,
            ..Default::default()
        });
        let mut windows = ZoneWindows::new();
        windows.insert(("zone_vcc".into(), "F.Cu".into()), vec![vec![at(9.6, 4.2), at(10.4, 4.2), at(10.4, 5.0), at(9.6, 5.0)]]);
        let board = board_from_design_with(&design, &model, &model.board, Some(&windows)).unwrap();
        let vcc = board.items.iter().find(|i| matches!(i.kind, ItemKind::Area { kind: AreaKind::Conduction { .. }, layer: 0, .. })).unwrap();
        let ItemKind::Area { shape: AreaShape::WithHoles(a), .. } = &vcc.kind else { panic!("the window is a hole: {:?}", vcc.kind) };
        assert_eq!(a.holes.len(), 1);
        let keepouts: Vec<i32> = board.items.iter().filter_map(|i| match i.kind {
            ItemKind::Area { kind: AreaKind::ViaKeepout, layer, .. } => Some(layer),
            _ => None,
        }).collect();
        assert_eq!(keepouts, vec![3, 0], "a via keep-out on F.Cu and B.Cu, listed last in first");
        let dsn = to_dsn(&design, &model, &model.board).unwrap();
        assert!(dsn.contains("(via_keepout \"\" (polygon \"F.Cu\" 0 14000 1000 15000 1000 15000 2000 14000 2000 14000 1000))"), "{dsn}");
        // The pins keep their numbers: routing still names their pads.
        let routed = route_design(&design, &model, &model.board, 20, 2).expect("routes");
        assert!(routed.unrouted.is_empty(), "{:?}", routed.unrouted);
        assert!(routed.routing.tracks.iter().filter(|t| t.net == "A").all(|t| t.pins.iter().all(|p| p.starts_with("A"))), "{:?}", routed.routing.tracks);
    }

    /// Bug 7: a stop asked for before the run starts leaves the board unrouted and the run over at once; the progress says so.
    #[test]
    fn a_stop_keeps_the_board_as_routed_so_far() {
        let (design, model) = two_pads_with_cutouts(Vec::new());
        let progress = std::sync::Arc::new(crate::autoroute::batch::RouteProgress::default());
        progress.request_stop();
        let opts = RouteOptions { progress: Some(progress.clone()), ..RouteOptions::new(20, 10) };
        let routed = route_design_with(&design, &model, &model.board, &opts).expect("routes");
        assert!(routed.passes.is_empty() && routed.optimized.passes == 0, "{:?} {:?}", routed.passes, routed.optimized);
        assert_eq!(routed.unrouted, vec!["A".to_string()]);
        assert!(progress.snapshot().stopping);

        let progress = std::sync::Arc::new(crate::autoroute::batch::RouteProgress::default());
        let opts = RouteOptions { progress: Some(progress.clone()), ..RouteOptions::new(20, 2) };
        let routed = route_design_with(&design, &model, &model.board, &opts).expect("routes");
        assert!(routed.unrouted.is_empty());
        let snap = progress.snapshot();
        assert_eq!(snap.stage, "writing");
        assert!(snap.pass_no >= 1 && !snap.stopping, "{snap:?}");
    }

    /// [`zoned_board`] with net B too, from B1 (3, 2) to B2 (17, 2) mm: its pads copies of A's.
    fn zoned_board_with_b() -> (Design, ConstraintModel) {
        let (mut design, mut model) = zoned_board(true);
        for (r, of) in [("B1", "A1"), ("B2", "A2")] {
            let mut part = model.parts.iter().find(|p| p.reference == of).unwrap().clone();
            part.reference = r.into();
            model.parts.push(part);
        }
        model.nets.push(eda_model::Net { name: "B".into(), pins: vec!["B1.1".into(), "B2.1".into()] });
        let placement = design.placement.as_mut().unwrap();
        for (id, x) in [("B1", 3.0), ("B2", 17.0)] {
            let mut fp = placement.footprints.iter().find(|f| f.id == "A1").unwrap().clone();
            fp.id = id.into();
            fp.at = IrPoint { x: mm(x), y: mm(2.0) };
            placement.footprints.push(fp);
        }
        (design, model)
    }

    /// Bug 11: a staged run routes only its nets on the board as it stands. Every existing track and via is kept as it was, id and
    /// all; the run hands back only the copper it laid, which is all of the stage's net, at the stage's width override.
    #[test]
    fn a_staged_run_routes_its_nets_and_keeps_the_rest() {
        let (mut design, model) = zoned_board_with_b();
        let routed = route_design(&design, &model, &model.board, 20, 2).expect("routes");
        assert!(routed.unrouted.is_empty(), "{:?}", routed.unrouted);
        let mut routing = routed.routing;
        routing.tracks.retain(|t| t.net != "B");
        routing.vias.retain(|v| v.net != "B");
        let before = routing.clone();
        assert!(before.tracks.iter().any(|t| t.net == "A"));
        design.routing = Some(routing);

        let stage = Stage { nets: Some(["B".to_string()].into()), width_override: [("B".to_string(), mm(0.3))].into(), ..Stage::default() };
        let opts = RouteOptions { stage: Some(&stage), ..RouteOptions::new(20, 2) };
        let staged = route_design_with(&design, &model, &model.board, &opts).expect("routes");
        assert!(staged.unrouted.is_empty(), "{:?}", staged.unrouted);
        let changes = staged.stage.as_ref().expect("a staged run says what it changed");
        assert!(changes.removed_tracks.is_empty() && changes.removed_vias.is_empty(), "{changes:?}");
        assert!(!changes.added_tracks.is_empty() && changes.added_tracks.iter().all(|t| t.net == "B" && t.width == mm(0.3)), "{:?}", changes.added_tracks);
        assert!(changes.added_vias.iter().all(|v| v.net == "B"));
        for t in &before.tracks {
            assert!(staged.routing.tracks.contains(t), "kept as it was: {t:?}");
        }
        for v in &before.vias {
            assert!(staged.routing.vias.contains(v), "kept as it was: {v:?}");
        }
        assert_eq!(staged.routing.tracks.len(), before.tracks.len() + changes.added_tracks.len());
        assert!(staged.routing.tracks.iter().all(|t| !t.id.is_empty()));

        // A stage of A alone, which is finished, leaves B (unfinished) set aside: nothing is laid.
        let stage = Stage { nets: Some(["A".to_string()].into()), ..Stage::default() };
        let opts = RouteOptions { stage: Some(&stage), ..RouteOptions::new(20, 2) };
        let staged = route_design_with(&design, &model, &model.board, &opts).expect("routes");
        let changes = staged.stage.unwrap();
        assert!(changes.added_tracks.is_empty() && changes.added_vias.is_empty() && changes.removed_tracks.is_empty(), "{changes:?}");
        assert_eq!(staged.routing.tracks, design.routing.as_ref().unwrap().tracks);
    }

    /// A staged run may rip up only the free copper: a dangling stub of A that is free goes (FreeRouting's tail clean-up after a pass),
    /// the same stub fixed stays, and the run says which ids it removed.
    #[test]
    fn a_staged_run_removes_only_free_copper() {
        let (mut design, model) = zoned_board_with_b();
        let stub = Track { id: "trk_stub".into(), net: "A".into(), pins: Vec::new(), layer: "B.Cu".into(), width: mm(0.25), pts: vec![IrPoint { x: mm(5.0), y: mm(10.5) }, IrPoint { x: mm(7.0), y: mm(10.5) }], arc_mid_offset: None };
        design.routing.as_mut().unwrap().tracks.push(stub);
        for (free, gone) in [(false, false), (true, true)] {
            let stage = Stage { nets: Some(["B".to_string()].into()), free_tracks: if free { ["trk_stub".to_string()].into() } else { Default::default() }, ..Stage::default() };
            let opts = RouteOptions { stage: Some(&stage), ..RouteOptions::new(20, 2) };
            let staged = route_design_with(&design, &model, &model.board, &opts).expect("routes");
            let changes = staged.stage.unwrap();
            assert_eq!(changes.removed_tracks.contains(&"trk_stub".to_string()), gone, "free {free}: {changes:?}");
            assert_eq!(staged.routing.tracks.iter().any(|t| t.id == "trk_stub"), !gone);
            assert!(changes.added_tracks.iter().all(|t| t.net == "B"), "{:?}", changes.added_tracks);
        }
    }

    /// A staged run's wiring cuts a track where another track of its net ends on it, or one of its vias stands on it, so the junction is
    /// a corner FreeRouting's contacts find; a track of another net, or a via off it, cuts nothing. The pieces keep the track's id.
    #[test]
    fn a_staged_runs_wiring_is_cut_at_its_junctions() {
        let (mut design, model) = zoned_board_with_b();
        let at = |x: f64, y: f64| IrPoint { x: mm(x), y: mm(y) };
        let t = |id: &str, net: &str, pts: &[(f64, f64)]| Track { id: id.into(), net: net.into(), pins: Vec::new(), layer: "B.Cu".into(), width: mm(0.2), pts: pts.iter().map(|&(x, y)| at(x, y)).collect(), arc_mid_offset: None };
        let routing = design.routing.as_mut().unwrap();
        routing.tracks = vec![t("long", "A", &[(2.0, 3.0), (18.0, 3.0)]), t("tee", "A", &[(6.0, 3.05), (6.0, 1.0)]), t("other", "B", &[(10.0, 3.0), (10.0, 1.0)])];
        routing.vias = vec![IrVia { id: "v".into(), net: "A".into(), at: at(14.0, 3.0), drill: mm(0.3), diameter: mm(0.6), from_layer: "F.Cu".into(), to_layer: "B.Cu".into() }];
        let plan = Plan::of_with(&design, &model, &model.board, None, Some(&Stage::default())).unwrap();
        let pieces: Vec<&Vec<IntPoint>> = plan.wiring.iter().filter(|w| w.id == "long").map(|w| match &w.kind {
            PlanWireKind::Trace { corners, .. } => corners,
            PlanWireKind::Via { .. } => unreachable!(),
        }).collect();
        let u = |x: f64, y: f64| IntPoint::new(units(mm(x)), units(mm(y)));
        assert_eq!(pieces, vec![&vec![u(2.0, 3.0), u(6.0, 3.05)], &vec![u(6.0, 3.05), u(14.0, 3.0)], &vec![u(14.0, 3.0), u(18.0, 3.0)]]);
        assert!(plan.wiring.iter().all(|w| w.fixed), "nothing is free unless the stage says so");
        assert_eq!(plan.wiring.iter().filter(|w| matches!(w.kind, PlanWireKind::Via { .. })).count(), 1);
        assert_eq!(plan.wiring_vias.len(), 1);
    }
}
