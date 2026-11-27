//! `eda-place` — native component placer (v1): seeded simulated annealing
//! over real courtyards and real pad centres, against our own IR.
//!
//! Objective (all integer-nm, summed):
//! * half-perimeter wirelength of every net over its pad centres, plus
//!   `W_COMPACT` × the excess of a small net's HPWL over its packed bound,
//! * courtyard overlap area (same side) × `W_OVERLAP`,
//! * courtyard area outside the outline × `W_OUTSIDE`,
//! * proximity-rule, cluster-membership and (automatic) decoupling-cap
//!   distance excess × `W_RULE`,
//! * pin-escape blocking, RUDY congestion overflow,
//! * edge-connector distance to a usable board edge × `W_EDGE`,
//! * crossing pairs of free 2-pin stubs × `W_CROSS`,
//! * on an explicit outline, cluster off-centring and span shortfall
//!   × `W_USE`.
//!
//! Each of those mirrors a gate in `eda_gates::pcb::check_placement_locality`.
//!
//! Moves: displace, jump (edge connectors: to a random edge), swap two
//! parts, rotate by 90°. Edge connectors are kept flush on a usable edge
//! by construction (`flush_to_edge`), from the initial perimeter walk
//! through every move and legalisation push. Positions snap to
//! `PlaceOptions::snap`. After annealing a greedy polish tries each part
//! at each rotation flush against its neighbours, around its nets' pads
//! and (connectors) along the edges, keeping exact-cost improvements. The
//! result is legalised (overlaps pushed apart) and returned only if it is
//! overlap-free and inside the outline — otherwise the caller gets
//! `CheckResult` failures, never a silently broken placement. An auto
//! outline (none given) is finally shrunk to the placed cluster.

use eda_model::units::{mm, NM_PER_MM};
use eda_model::footprint::{placed_pads, rotated_extent};
use eda_model::ir::{LabelSide, Design, FootprintInstance, PlacementSection, Point, Side, Nm};
use eda_model::{CheckResult, ConstraintModel, PlacementRule};
use std::cell::Cell;
use std::collections::{BTreeSet, HashMap};

#[derive(Debug, Clone)]
pub struct PlaceOptions {
    pub seed: u64,
    /// Position snap, nm.
    pub snap: Nm,
    /// Annealing moves per part. Larger = better, slower.
    pub moves_per_part: usize,
    /// Explicit outline; else `model.board.outline`; else an auto square.
    pub outline: Option<Vec<Point>>,
    /// Extra keep-apart margin around every courtyard during placement,
    /// nm — routing channel space. Gates still judge the true courtyards.
    pub spacing: Nm,
    /// Lower bound on the fitted board as a fraction of the outline the
    /// intent declared. The placer shrinks the board to
    /// `model.solver.fit_board_utilization` before packing parts into it;
    /// a caller that has just watched the parts fail to fit raises this to
    /// make the next attempt roomier. 0 = shrink as far as the target wants.
    pub fit_floor: f64,
    /// Module regions from the floorplan stage. `None` = place the whole
    /// board as one problem, which is what every caller did before the
    /// floorplan existed and still the default.
    pub floorplan: Option<eda_model::floorplan::Floorplan>,
}

impl Default for PlaceOptions {
    fn default() -> Self {
        PlaceOptions { seed: 0, snap: mm(0.1), moves_per_part: 4000, outline: None, spacing: mm(0.6), fit_floor: 0.0, floorplan: None }
    }
}

/// Overlap penalty, `W_OVERLAP * (sqrt(area) + 0.5 mm)` of HPWL-equivalent (the cost is in nanometres of wirelength):
/// a full-body overlap of two headers must cost more than the wirelength
/// saved by leaving them stacked on one edge.
const W_OVERLAP: f64 = 16.0;
const W_OUTSIDE: f64 = 8.0;
/// Explicit proximity/cluster/decoupling rules are hard gates: their pull
/// must beat every other linear term (HPWL 1, compactness 3, use 4).
const W_RULE: f64 = 40.0;
/// Floorplan region pull, per nm of courtyard escaping the module's
/// rectangle. Above `W_OUTSIDE` (the board edge) because a part drifting
/// out of its block is a floorplan violation the gate will fail, but below
/// `W_RULE`: an explicit proximity rule in the intent still outranks the
/// block boundary the floorplan derived from it.
const W_REGION: f64 = 20.0;
const CLUSTER_MM: f64 = 4.0;
/// Congestion overflow penalty, nm of HPWL-equivalent per (track-over-capacity)².
const W_CONGEST: f64 = 6_000_000.0;
/// Per-pad penalty, nm of HPWL-equivalent, for each escape side beyond the
/// 2nd that a neighbour's courtyard blocks.
const W_ESCAPE: f64 = 3_000_000.0;
/// Edge-connector pull, nm of HPWL-equivalent per nm between a connector's
/// courtyard and the nearest board edge (gate: `placement_edge_connector`).
const W_EDGE: f64 = 30.0;
/// Board-use pull, per nm of centring imbalance / span shortfall beyond
/// the targets below (gate: `placement_board_use`, 0.15 / 0.5).
const W_USE: f64 = 4.0;
const USE_MAX_IMBALANCE: f64 = 0.08;
const USE_MIN_SPAN: f64 = 0.58;
/// Per crossing pair of 2-pin-net stubs (gate: `placement_stub_crossings`), nm of HPWL-equivalent.
const W_CROSS: f64 = 15_000_000.0;
/// Net-compactness pull (gate: `placement_net_compactness`, 1.6x): per
/// nm a small net's HPWL exceeds `COMPACT_RATIO` × its packed bound
/// `2·sqrt(Σ member courtyard areas)`. Two 2-pin nets through one
/// resistor sum to the same HPWL wherever the resistor sits between its
/// partners; this is what says "not 38 mm from the MCU".
const W_COMPACT: f64 = 3.0;
const COMPACT_RATIO: f64 = 1.3;
/// A two-tier version of this was tried and reverted, and the result is
/// worth keeping so nobody spends the afternoon again.
///
/// The reasoning was sound: `placement_net_compactness` *fails the run* at
/// 1.6x, so weighting it 3 -- below even the board-use pull, and listed
/// among the soft terms `W_RULE` is documented to outrank -- lets the
/// annealer buy its way through a hard gate. A steep penalty past the
/// gate's own threshold should have fixed that.
///
/// It did not. At 60 (above `W_RULE`) compactness outranked explicit
/// proximity rules and L4 failed all three placement attempts. At 25 it
/// still crowded them out: first-pass success over eight seeds went from
/// 4/8 to 2/8, with `placement_proximity` failing on four seeds where it
/// had never appeared. The gate the penalty was protecting simply traded
/// places with another one.
///
/// The lesson is about measurement, not weights: 25 was chosen by A/B on
/// seed 0 alone, which looked like an improvement because n=1 cannot tell
/// a fix from a reshuffle. An eight-seed sweep was available and was what
/// should have decided it.
/// Auto proximity rule, nm courtyard gap, for a decoupling capacitor and
/// the IC it decouples (gate: `placement_decoupling`, 3 mm).
const DECOUPLING_NM: i64 = 2_200_000;

struct Item {
    id: String,
    /// Edge connector (header/jack/USB): wants a board edge.
    connector: bool,
    /// Courtyard half-extents (hw, hh) at rot 0.
    half: (Nm, Nm),
    /// Where the courtyard's centre is about the item's position at rot 0 (on a top-side pose, mirrored already for a [`Item::bottom`] one, as
    /// `pads` are): zero for a courtyard symmetric about the origin, off it for a footprint whose origin is pin 1 (a pin header, an IDC or JST
    /// connector) -- the centre of [`eda_model::footprint::Footprint::courtyard_box`], where KiCad has the courtyard (`FOOTPRINT::GetCourtyard`).
    /// It turns with the pose ([`courtyard`]).
    offset: (Nm, Nm),
    /// Local pad centres (x, y) at rot 0, per pad number.
    pads: Vec<(String, (Nm, Nm))>,
    /// The least distance, on any side, from the courtyard (as `half`
    /// has it) in to pad copper: how far pads stay off an edge the
    /// courtyard touches.
    pad_inset: Nm,
    /// Pads boxed in by a neighbour on both sides along their row: their
    /// only escape is outward, so the keepout grows on that side of the
    /// courtyard (`Problem::keepout`). Middle pins of a SOT-23-6 row, the
    /// inner pins of a SOIC.
    boxed: Vec<usize>,
    /// A footprint that stays where it is ([`place_partial`]): an obstacle the others are placed around, never moved. Its geometry is taken at its
    /// own pose -- `half` is the box of its courtyard as the board has it turned, `pads` the pad centres about its position -- so it lies at a pose of
    /// rotation 0 whatever its angle or side.
    frozen: bool,
    /// A footprint on the back placed by [`place_partial`]: `pads` are mirrored (x to -x, as `to_board` mirrors a bottom-side part), so the geometry at a
    /// top-side pose is the part's on the back, and the instance written keeps `Side::Bottom`. Always false for [`place`].
    bottom: bool,
    /// A piece of the board's bounding box that is not board -- a cutout, or the box's corner outside an outline that is not a rectangle -- as an
    /// obstacle at this centre ([`place_partial_watched`]'s `blocked`): frozen, with no pads, no label and no spacing of its own.
    obstacle: Option<(Nm, Nm)>,
}

/// Watches a run of [`place_partial_watched`] from another thread: how far it is (`progress`, per mille) and a request to stop (`cancel`), the
/// studio's counterpart of the `WX_PROGRESS_REPORTER` with `PR_CAN_ABORT` that `AUTOPLACE_TOOL::autoplace` gives `AR_AUTOPLACER` (its
/// `KeepRefreshing( false )` returning false ends the placement, `AR_ABORT_PLACEMENT`).
#[derive(Debug, Default)]
pub struct PlaceWatch {
    cancel: std::sync::atomic::AtomicBool,
    progress: std::sync::atomic::AtomicU32,
    running: std::sync::atomic::AtomicBool,
}

impl PlaceWatch {
    pub const fn new() -> Self {
        PlaceWatch { cancel: std::sync::atomic::AtomicBool::new(false), progress: std::sync::atomic::AtomicU32::new(0), running: std::sync::atomic::AtomicBool::new(false) }
    }
    /// A new run starts: not cancelled, nothing done, running.
    pub fn start(&self) {
        use std::sync::atomic::Ordering::SeqCst;
        self.cancel.store(false, SeqCst);
        self.progress.store(0, SeqCst);
        self.running.store(true, SeqCst);
    }
    /// The run is over (placed, refused or cancelled).
    pub fn finish(&self) {
        self.running.store(false, std::sync::atomic::Ordering::SeqCst);
    }
    /// Abort: the run stops at its next look and returns [`PLACE_CANCELLED`].
    pub fn cancel(&self) {
        self.cancel.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    pub fn cancelled(&self) -> bool {
        self.cancel.load(std::sync::atomic::Ordering::SeqCst)
    }
    pub fn running(&self) -> bool {
        self.running.load(std::sync::atomic::Ordering::SeqCst)
    }
    /// How far the run is, 0 to 1000.
    pub fn progress(&self) -> u32 {
        self.progress.load(std::sync::atomic::Ordering::SeqCst)
    }
    fn report(&self, per_mille: u32) {
        self.progress.fetch_max(per_mille.min(1000), std::sync::atomic::Ordering::SeqCst);
    }
}

/// The check code of a run [`PlaceWatch::cancel`] stopped.
pub const PLACE_CANCELLED: &str = "place_cancelled";

/// Indices of pads with an in-line neighbour within `pitch_max` on both
/// sides (same row or same column).
fn boxed_pads(pads: &[(String, (Nm, Nm))], pitch_max: Nm) -> Vec<usize> {
    let mut out = Vec::new();
    for (k, (_, (x, y))) in pads.iter().enumerate() {
        let (mut left, mut right, mut up, mut down) = (false, false, false, false);
        for (j, (_, (ox, oy))) in pads.iter().enumerate() {
            if j == k { continue }
            let (dx, dy) = (*ox - *x, *oy - *y);
            if dy.abs() < mm(0.25) && dx != Nm::ZERO && dx.abs() <= pitch_max { if dx < Nm::ZERO { left = true } else { right = true } }
            if dx.abs() < mm(0.25) && dy != Nm::ZERO && dy.abs() <= pitch_max { if dy < Nm::ZERO { up = true } else { down = true } }
        }
        if (left && right) || (up && down) { out.push(k) }
    }
    out
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Pose {
    x: Nm,
    y: Nm,
    rot: u8, // quarter turns
    /// Refdes label side (the placer's choice; see `Problem::label_side`).
    label: LabelSide,
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E3779B97F4A7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D049BB133111EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
    fn range(&mut self, lo: i64, hi: i64) -> i64 {
        lo + (self.next() % ((hi - lo).max(1) as u64)) as i64
    }
}

/// The real placed instance, carrying the part's identifier. Used to
/// build the output; the `id` clone is paid once per part, not per move.
fn instance(item: &Item, pose: Pose) -> FootprintInstance {
    FootprintInstance { id: item.id.clone(), at: Point { x: pose.x, y: pose.y }, rot: pose.rot as u32 * 90_000, side: if item.bottom { Side::Bottom } else { Side::Top }, label: pose.label }
}

/// The same pose, for geometry only, with no identifier.
///
/// `to_board` and `rotated_extent` read `at`, `rot` and `side` and never
/// the id -- but building a full instance to ask them a question cloned a
/// `String` every time, and `pad_center` and `courtyard` sit in the
/// annealer's innermost loop and inside `full_congestion_penalty`.
///
/// Not a micro-optimisation. L4 on seed 6 ran three and a half hours
/// without finishing, against two to four minutes for its neighbours, and
/// a stack sample put a third of the samples under `pad_center` in
/// `String::clone` and `nanov2_malloc_type`. For a fleet a hang is worse
/// than a failure: a failed board reports and frees the agent, a slow one
/// holds it forever and looks like work.
fn geom(pose: Pose) -> FootprintInstance {
    FootprintInstance { id: String::new(), at: Point { x: pose.x, y: pose.y }, rot: pose.rot as u32 * 90_000, side: Side::Top, label: pose.label }
}

/// The item's (spacing-inflated) courtyard box at `pose`: `half` about the courtyard's centre, which is the position moved by the turned
/// [`Item::offset`] -- the box of the real, off-centre courtyard (`eda_model::footprint::placed_courtyard`), not one symmetric about the position.
fn courtyard(item: &Item, pose: Pose) -> (Nm, Nm, Nm, Nm) {
    let fp = geom(pose);
    let (w, h) = rotated_extent(&fp, (item.half.0 * 2, item.half.1 * 2));
    let (dx, dy) = centre_shift(item, pose.rot);
    let (cx, cy) = (pose.x + dx, pose.y + dy);
    (cx - w / 2, cy - h / 2, cx + w / 2, cy + h / 2)
}

/// How far the courtyard's centre is from the position of an item turned by `rot` quarter turns: [`Item::offset`] turned (`to_board`). Zero for
/// a courtyard symmetric about the origin. The placer's moves pick where a courtyard goes (flush on an edge, in a shelf, beside a neighbour); the
/// pose is that centre less this shift.
fn centre_shift(item: &Item, rot: u8) -> (Nm, Nm) {
    if item.offset == (Nm::ZERO, Nm::ZERO) {
        return (Nm::ZERO, Nm::ZERO);
    }
    let p = eda_model::footprint::to_board(&geom(Pose { x: Nm::ZERO, y: Nm::ZERO, rot, label: LabelSide::Above }), item.offset);
    (p.x, p.y)
}

fn overlap(a: (Nm, Nm, Nm, Nm), b: (Nm, Nm, Nm, Nm)) -> i64 {
    let w = (a.2.min(b.2) - a.0.max(b.0)).max(Nm::ZERO);
    let h = (a.3.min(b.3) - a.1.max(b.1)).max(Nm::ZERO);
    w.get() * h.get()
}

/// Edge-to-edge gap between two rectangles (0 when they touch/overlap).
fn gap(a: (Nm, Nm, Nm, Nm), b: (Nm, Nm, Nm, Nm)) -> f64 {
    let dx = ((a.0 - b.2).max(b.0 - a.2).max(Nm::ZERO)).as_f64();
    let dy = ((a.1 - b.3).max(b.1 - a.3).max(Nm::ZERO)).as_f64();
    (dx * dx + dy * dy).sqrt()
}

/// How far a courtyard escapes a floorplan region, nm, summed over both
/// axes. Linear in distance on purpose: the board-outline term uses
/// `sqrt(area)`, which saturates almost immediately, and a saturating
/// penalty lets a part wander arbitrarily far out of its block for a
/// modest wirelength gain. A block boundary has to get more expensive the
/// further you are from it, the way the proximity rules do.
fn region_escape(c: (Nm, Nm, Nm, Nm), r: (Nm, Nm, Nm, Nm)) -> f64 {
    let dx = (r.0 - c.0).max(Nm::ZERO) + (c.2 - r.2).max(Nm::ZERO);
    let dy = (r.1 - c.1).max(Nm::ZERO) + (c.3 - r.3).max(Nm::ZERO);
    (dx.max(Nm::ZERO) + dy.max(Nm::ZERO)).as_f64()
}

fn outside_area(r: (Nm, Nm, Nm, Nm), bb: (Nm, Nm, Nm, Nm)) -> i64 {
    let area = (r.2 - r.0).get() * (r.3 - r.1).get();
    area - overlap(r, bb)
}

struct Problem<'a> {
    items: Vec<Item>,
    index: HashMap<String, usize>,
    /// Nets as (item index, pad index) lists.
    nets: Vec<Vec<(usize, usize)>>,
    /// Which nets touch each item.
    nets_of: Vec<Vec<usize>>,
    /// Per net: HPWL above which `W_COMPACT` applies, or `None` for nets
    /// the gate doesn't judge (wide fan-out, or touching an edge connector).
    compact_limit: Vec<Option<f64>>,
    /// (item a, item b, max distance nm)
    pair_rules: Vec<(usize, usize, i64)>,
    /// The same pairs with the rule's true maximum (nm), for the final
    /// repair pass that measures exactly as the gate does.
    pair_rules_true: Vec<(usize, usize, i64)>,
    /// Separation rules as (a, b, min gap nm): the repulsive mirror of
    /// `pair_rules`. Overshoot by 300 µm for the same reason proximity
    /// undershoots -- the gate measures true courtyards after snapping.
    sep_rules: Vec<(usize, usize, i64)>,
    /// (item, candidate items, max distance nm): the nearest candidate
    /// must be within max — decoupling caps that could serve several ICs.
    group_rules: Vec<(usize, Vec<usize>, i64)>,
    /// 2-pin nets between distinct parts as (item, pad, item, pad).
    stubs: Vec<(usize, usize, usize, usize)>,
    /// Per stub: one end is a free 2-pin part (R/C/D…). A crossing of two
    /// such stubs is the placer's to fix (swap the two). Matches the gate.
    stub_free: Vec<bool>,
    stubs_of: Vec<Vec<usize>>,
    bbox: (Nm, Nm, Nm, Nm),
    /// Extra keepout beyond the spaced courtyard on a side where a boxed
    /// pad must escape: room for a via site, minus the spacing already
    /// in `Item::half`.
    escape_lane: Nm,
    /// Lane for parts with at most 8 pads (see `build_problem`).
    escape_lane_small: Nm,
    /// Board minus the router's edge keep-away: where a non-connector
    /// part's courtyard must stay so its pads are not sealed against the
    /// edge (L4 sweep: D3 in a corner failed placement_pad_reach on every
    /// anneal seed). Connectors still go to `bbox`.
    inner: (Nm, Nm, Nm, Nm),
    /// How far pad copper keeps from the board edge, whatever the bound.
    copper_edge: Nm,
    outline: Vec<Point>,
    /// No outline was given: we placed on a generous square and will
    /// shrink it to the cluster afterwards, so board-use terms don't apply.
    auto_outline: bool,
    spacing: Nm,
    /// Refdes font size for this board; the label box above each courtyard
    /// is part of the part's keep-out (gate `placement_refdes_clear`).
    font: Nm,
    model: &'a ConstraintModel,
    /// Congestion grid bin size, nm (~2 mm).
    bin_nm: Nm,
    /// Tracks that can cross one bin, all routing layers combined —
    /// `layers * bin_nm / (track_width + clearance)`.
    congest_capacity: f64,
    /// Nets eligible for congestion accounting: 2-6 pins. Wide fan-out
    /// nets (GND/VCC) spread over the whole board aren't a local
    /// congestion signal and would dominate the bin sums if included.
    congest_nets: Vec<usize>,
    /// Memoised `keepout`, one entry per item, keyed on the pose it was
    /// computed for. `keepout` is pure but expensive (courtyard, label
    /// side, refdes box) and the escape-probe scan asks for the same
    /// neighbour's rectangle `pads x 4` times per move, so a one-entry
    /// cache per item turns nearly all of those into a compare and a copy.
    /// `Cell`, not `RefCell`: the payload is `Copy` and this crate is
    /// single-threaded.
    keep_cache: Vec<Cell<Option<(Pose, (Nm, Nm, Nm, Nm))>>>,
    /// Per item: the floorplan rectangle it must stay inside, if the
    /// caller ran the floorplan stage. `None` for a part the floorplan
    /// left free, and for every part when there is no floorplan.
    region: Vec<Option<(Nm, Nm, Nm, Nm)>>,
    /// The items the placer may move, in index order: every item for [`place`], the parts asked for in [`place_partial`] (the others are
    /// `Item::frozen`). The annealer, the polish and the rule repair pick from this list only.
    movable: Vec<usize>,
    /// [`place_partial_watched`]'s watcher: the annealer reports its progress to it and stops when it is cancelled.
    watch: Option<&'a PlaceWatch>,
}

impl Problem<'_> {
    /// Has the run been aborted ([`PlaceWatch::cancel`])?
    fn cancelled(&self) -> bool {
        self.watch.is_some_and(PlaceWatch::cancelled)
    }
    /// Courtyard (spacing-inflated) plus the refdes label box above it: the
    /// rectangle two parts must not share. Proximity gaps and outline
    /// containment still use the bare courtyard, as the gates do.
    /// Board-space courtyard sides (left, right, top, bottom) that a boxed
    /// pad of item `i` faces: its only escape direction.
    fn escape_faces(&self, i: usize, pose: Pose) -> (bool, bool, bool, bool) {
        let c = courtyard(&self.items[i], pose);
        let (mut l, mut r, mut t, mut b) = (false, false, false, false);
        for &k in &self.items[i].boxed {
            let p = self.pad_center(i, k, pose);
            let d = [(p.x - c.0, 0), (c.2 - p.x, 1), (p.y - c.1, 2), (c.3 - p.y, 3)];
            match d.iter().min_by_key(|(v, _)| *v).unwrap().1 { 0 => l = true, 1 => r = true, 2 => t = true, _ => b = true }
        }
        (l, r, t, b)
    }

    /// Label side for item `i` at `pose`: never on a side a boxed pad must
    /// escape through (the refdes box is hard for the router, and it
    /// sealed D3.2 on L4 on every anneal seed); otherwise the pose's choice.
    fn label_side(&self, i: usize, pose: Pose) -> LabelSide {
        if self.items[i].boxed.is_empty() {
            return pose.label;
        }
        let (l, r, t, b) = self.escape_faces(i, pose);
        let blocked = |side: LabelSide| match side { LabelSide::Above => t, LabelSide::Below => b, LabelSide::Left => l, LabelSide::Right => r };
        if !blocked(pose.label) {
            return pose.label;
        }
        for side in [LabelSide::Above, LabelSide::Below, LabelSide::Left, LabelSide::Right] {
            if !blocked(side) {
                return side;
            }
        }
        pose.label
    }

    fn keepout(&self, i: usize, pose: Pose) -> (Nm, Nm, Nm, Nm) {
        if let Some((p, r)) = self.keep_cache[i].get() {
            if p == pose {
                return r;
            }
        }
        let r = self.keepout_uncached(i, pose);
        self.keep_cache[i].set(Some((pose, r)));
        r
    }

    fn keepout_uncached(&self, i: usize, pose: Pose) -> (Nm, Nm, Nm, Nm) {
        let bare = courtyard(&self.items[i], pose);
        if self.items[i].obstacle.is_some() {
            return bare;
        }
        let mut c = bare;
        let side = self.label_side(i, pose);
        let lane = if self.items[i].pads.len() <= 8 { self.escape_lane_small } else { self.escape_lane };
        if !self.items[i].boxed.is_empty() && lane > Nm::ZERO {
            let (l, r, t, b) = self.escape_faces(i, pose);
            let e = lane;
            c = (c.0 - if l { e } else { Nm::ZERO }, c.1 - if t { e } else { Nm::ZERO }, c.2 + if r { e } else { Nm::ZERO }, c.3 + if b { e } else { Nm::ZERO });
        }
        // The label hangs off the *bare* courtyard (the gate's geometry);
        // it is silkscreen and needs no routing-channel spacing of its own,
        // so it is unioned with the spacing-inflated courtyard as is.
        let sp = self.spacing;
        let l = eda_model::footprint::refdes_box_side((bare.0 + sp, bare.1 + sp, bare.2 - sp, bare.3 - sp), &self.items[i].id, self.font, self.bbox.1, side);
        (c.0.min(l.0), c.1.min(l.1), c.2.max(l.2), c.3.max(l.3))
    }

    /// The rectangle item `i`'s keepout must lie inside: `inner`, or the
    /// board for a connector, and never so near the edge that a pad's
    /// copper breaks the edge clearance.
    fn bounds(&self, i: usize) -> (Nm, Nm, Nm, Nm) {
        let b = if self.items[i].connector { self.bbox } else { self.inner };
        let s = (self.copper_edge - self.items[i].pad_inset).max(Nm::ZERO);
        (b.0.max(self.bbox.0 + s), b.1.max(self.bbox.1 + s), b.2.min(self.bbox.2 - s), b.3.min(self.bbox.3 - s))
    }

    fn pad_center(&self, i: usize, k: usize, pose: Pose) -> Point {
        let fp = geom(pose);
        eda_model::footprint::to_board(&fp, self.items[i].pads[k].1)
    }

    fn hpwl(&self, net: usize, poses: &[Pose]) -> Nm {
        let (x0, y0, x1, y1) = self.net_bbox(net, poses);
        if x0 == Nm::MAX {
            Nm::ZERO
        } else {
            (x1 - x0) + (y1 - y0)
        }
    }

    /// Net's pad bounding box; (`Nm::MAX`, ...) when the net has no placed
    /// pads (shouldn't happen — `build_problem` drops sub-2-pin nets).
    fn net_bbox(&self, net: usize, poses: &[Pose]) -> (Nm, Nm, Nm, Nm) {
        let (mut x0, mut y0, mut x1, mut y1) = (Nm::MAX, Nm::MAX, Nm::MIN, Nm::MIN);
        for &(i, k) in &self.nets[net] {
            let p = self.pad_center(i, k, poses[i]);
            x0 = x0.min(p.x);
            y0 = y0.min(p.y);
            x1 = x1.max(p.x);
            y1 = y1.max(p.y);
        }
        (x0, y0, x1, y1)
    }

    /// RUDY-style demand this net adds to each grid bin it overlaps:
    /// `net_hpwl * (bin ∩ net_bbox area) / net_bbox area / bin_nm`, a
    /// dimensionless "tracks needed" estimate spread uniformly over the
    /// net's bounding box. Empty for ineligible (wide fan-out) nets.
    fn congest_contrib(&self, net: usize, poses: &[Pose], out: &mut Vec<((i32, i32), f64)>) {
        let (x0, y0, x1, y1) = self.net_bbox(net, poses);
        if x0 == Nm::MAX {
            return;
        }
        let (w, h) = ((x1 - x0).max(Nm::new(1)), (y1 - y0).max(Nm::new(1)));
        let area = w.as_f64() * h.as_f64();
        let hpwl = (w + h).as_f64();
        let bin = self.bin_nm;
        let (bx0, by0, bx1, by1) = ((x0.div_euclid(bin)) as i32, (y0.div_euclid(bin)) as i32, (x1.div_euclid(bin)) as i32, (y1.div_euclid(bin)) as i32);
        if (bx1 - bx0 + 1) as i64 * (by1 - by0 + 1) as i64 > 64 {
            // Too spread out right now to be a useful local congestion
            // signal (and too many bins to touch on every move); it'll
            // start contributing once the annealer pulls it in tighter.
            return;
        }
        for by in by0..=by1 {
            for bx in bx0..=bx1 {
                let (cx0, cy0, cx1, cy1) = (bx as i64 * bin, by as i64 * bin, (bx as i64 + 1) * bin, (by as i64 + 1) * bin);
                let ow = ((x1.min(cx1) - x0.max(cx0)).max(Nm::ZERO)).as_f64();
                let oh = ((y1.min(cy1) - y0.max(cy0)).max(Nm::ZERO)).as_f64();
                let ov = ow * oh;
                if ov > 0.0 {
                    out.push(((bx, by), hpwl * ov / area / bin.as_f64()));
                }
            }
        }
    }

    /// Penalty for one bin's demand over `congest_capacity`: squared
    /// overflow, so a bin already saturated resists piling on further.
    fn bin_penalty(&self, demand: f64) -> f64 {
        let over = demand - self.congest_capacity;
        if over > 0.0 {
            W_CONGEST * over * over
        } else {
            0.0
        }
    }

    /// Pin-escape cost for item `i`: for each of its pads, count how many
    /// of the 4 cardinal escape directions are blocked by a neighbour's
    /// courtyard within one clearance of the pad — a pad boxed in on 3-4
    /// sides is hard or impossible to route out of even if there's no
    /// overlap. `esc` is a short probe, one clearance + a hair, along each
    /// axis from the pad centre.
    fn escape_cost(&self, i: usize, poses: &[Pose]) -> f64 {
        let esc = self.model.board.clearance + self.spacing + mm(0.2);
        let mut cost = 0.0;
        for k in 0..self.items[i].pads.len() {
            let p = self.pad_center(i, k, poses[i]);
            let probes = [(esc, Nm::ZERO), (-esc, Nm::ZERO), (Nm::ZERO, esc), (Nm::ZERO, -esc)];
            let mut blocked = 0;
            for (dx, dy) in probes {
                let probe = (p.x.min(p.x + dx), p.y.min(p.y + dy), p.x.max(p.x + dx), p.y.max(p.y + dy));
                for j in 0..self.items.len() {
                    if j == i {
                        continue;
                    }
                    if overlap(probe, self.keepout(j, poses[j])) > 0 {
                        blocked += 1;
                        break;
                    }
                }
            }
            if blocked >= 3 {
                // 3 or 4 sides blocked: a real escape problem, not just a
                // tight neighbour on one side (routing can usually still
                // exit past a single blocked side).
                cost += W_ESCAPE * (blocked - 2) as f64;
            }
        }
        cost
    }

    fn compact_cost(&self, net: usize, hpwl: f64) -> f64 {
        match self.compact_limit[net] {
            Some(limit) if hpwl > limit => W_COMPACT * (hpwl - limit),
            _ => 0.0,
        }
    }

    /// Cost contribution of item `i` (its nets, its overlaps, its rules).
    fn local_cost(&self, i: usize, poses: &[Pose]) -> f64 {
        let mut c = 0.0;
        for &n in &self.nets_of[i] {
            let h = self.hpwl(n, poses).as_f64();
            c += h + self.compact_cost(n, h);
        }
        let ci = self.keepout(i, poses[i]);
        for j in 0..self.items.len() {
            if j != i {
                let ov = overlap(ci, self.keepout(j, poses[j]));
                if ov > 0 {
                    // sqrt keeps the penalty in nm units and dominant.
                    c += W_OVERLAP * ((ov as f64).sqrt() + 500_000.0);
                }
            }
        }
        let out = outside_area(ci, self.bounds(i));
        if out > 0 {
            c += W_OUTSIDE * ((out as f64).sqrt() + 500_000.0);
        }
        if let Some(r) = self.region[i] {
            let out = region_escape(courtyard(&self.items[i], poses[i]), r);
            if out > 0.0 {
                c += W_REGION * out;
            }
        }
        for &(a, b, max) in &self.pair_rules {
            if a == i || b == i {
                let d = self.rule_gap(a, b, poses);
                if d > max as f64 {
                    c += W_RULE * (d - max as f64);
                }
            }
        }
        for &(a, b, min) in &self.sep_rules {
            if a == i || b == i {
                let d = self.rule_gap(a, b, poses);
                if d < min as f64 {
                    c += W_RULE * (min as f64 - d);
                }
            }
        }
        for (a, bs, max) in &self.group_rules {
            if *a == i || bs.contains(&i) {
                c += self.group_rule_cost(*a, bs, *max, poses);
            }
        }
        c += self.escape_cost(i, poses);
        c += self.edge_cost(i, poses);
        c += self.crossing_cost(i, poses);
        c
    }

    /// For an edge connector, the same pose moved flush against the
    /// nearest usable edge (long side along it); anything else unchanged.
    /// Connectors live on edges by construction — every move that touches
    /// one ends here — so the edge cost only has to catch what
    /// legalisation later pushes inward.
    fn flush_to_edge(&self, i: usize, pose: Pose, snap_nm: Nm) -> Pose {
        if !self.items[i].connector {
            return pose;
        }
        let r = courtyard(&self.items[i], pose);
        let (w, h) = (r.2 - r.0, r.3 - r.1);
        let (left, right, top, bottom) = (r.0 - self.bbox.0, self.bbox.2 - r.2, r.1 - self.bbox.1, self.bbox.3 - r.3);
        // Classify on the raw courtyard, the way the gate does: spacing is
        // a clearance margin, not part of the connector's shape. See
        // `raw_courtyard`.
        let (vertical_ok, _, horizontal_ok, _) = eda_model::footprint::usable_edges(self.raw_courtyard(i, pose));
        let mut best: Option<(Nm, Pose)> = None;
        let mut consider = |gap: Nm, p: Pose| {
            if best.map_or(true, |(g, _)| gap < g) {
                best = Some((gap, p));
            }
        };
        // The courtyard's centre flush on the edge, less its shift from the position (an off-centre courtyard: `centre_shift`).
        let (dx, dy) = centre_shift(&self.items[i], pose.rot);
        if vertical_ok {
            consider(left, Pose { x: snap_up(self.bbox.0 + w / 2 - dx, snap_nm), ..pose });
            consider(right, Pose { x: snap_down(self.bbox.2 - w / 2 - dx, snap_nm), ..pose });
        }
        if horizontal_ok {
            consider(top, Pose { y: snap_up(self.bbox.1 + h / 2 - dy, snap_nm), ..pose });
            consider(bottom, Pose { y: snap_down(self.bbox.3 - h / 2 - dy, snap_nm), ..pose });
        }
        best.map_or(pose, |(_, p)| p)
    }

    /// The part's *raw* courtyard: `courtyard()` inflated by `spacing` on
    /// every side, undone.
    ///
    /// This matters for one thing only, and it is a bug that cost L4 a
    /// whole placement. Which edges a connector may lie along is decided
    /// from its aspect ratio, and adding the same spacing to both
    /// half-extents pulls that ratio toward 1.0 -- a part the gate calls
    /// elongated (top/bottom only, ratio 1.36) can look square to the
    /// annealer (all four edges, ratio 1.24). The annealer then flushes it
    /// against a left edge it believes is usable, and
    /// `placement_edge_connector` measures against edges it never allowed.
    ///
    /// Spacing is a clearance margin. It belongs in overlap tests and
    /// nowhere near a question about the part's own shape.
    fn raw_courtyard(&self, i: usize, pose: Pose) -> (Nm, Nm, Nm, Nm) {
        let r = courtyard(&self.items[i], pose);
        (r.0 + self.spacing, r.1 + self.spacing, r.2 - self.spacing, r.3 - self.spacing)
    }

    /// Distance from an edge connector's courtyard to the nearest usable
    /// board edge. Zero for non-connectors.
    ///
    /// Calls the gate's own function rather than restating the rule. The
    /// restatement is what drifted: it was applied to the spacing-inflated
    /// courtyard, so the two disagreed about which edges were legal for
    /// exactly the parts near the 1.3 ratio boundary.
    fn edge_cost(&self, i: usize, poses: &[Pose]) -> f64 {
        if !self.items[i].connector {
            return 0.0;
        }
        let gap = eda_model::footprint::edge_connector_gap(self.raw_courtyard(i, poses[i]), self.bbox);
        W_EDGE * (gap.max(Nm::ZERO)).as_f64()
    }

    /// Crossing pairs between item `i`'s 2-pin stubs and every other stub.
    fn crossing_cost(&self, i: usize, poses: &[Pose]) -> f64 {
        let mut n = 0;
        for &s in &self.stubs_of[i] {
            let (a, ka, b, kb) = self.stubs[s];
            let (p, q) = (self.pad_center(a, ka, poses[a]), self.pad_center(b, kb, poses[b]));
            for (t, &(c, kc, d, kd)) in self.stubs.iter().enumerate() {
                if t == s || !(self.stub_free[s] && self.stub_free[t]) {
                    continue;
                }
                let (u, v) = (self.pad_center(c, kc, poses[c]), self.pad_center(d, kd, poses[d]));
                if segments_cross(p, q, u, v) {
                    n += 1;
                }
            }
        }
        W_CROSS * n as f64
    }

    /// Board-use penalty over the union of all courtyards: centring
    /// imbalance beyond `USE_MAX_IMBALANCE` and span shortfall below
    /// `USE_MIN_SPAN`, each in nm. Global — recomputed per move, O(n).
    fn use_cost(&self, poses: &[Pose]) -> f64 {
        if self.items.len() < 2 || self.auto_outline {
            return 0.0;
        }
        let (mut x0, mut y0, mut x1, mut y1) = (Nm::MAX, Nm::MAX, Nm::MIN, Nm::MIN);
        for (i, it) in self.items.iter().enumerate() {
            // a cutout is no part: the board's use is the parts'
            if it.obstacle.is_some() {
                continue;
            }
            let r = courtyard(it, poses[i]);
            x0 = x0.min(r.0);
            y0 = y0.min(r.1);
            x1 = x1.max(r.2);
            y1 = y1.max(r.3);
        }
        // The gate measures true courtyards: strip the spacing inflation
        // from the union so a span that only just clears the target here
        // clears it there too.
        let (x0, y0, x1, y1) = (x0 + self.spacing, y0 + self.spacing, x1 - self.spacing, y1 - self.spacing);
        let (w, h) = ((self.bbox.2 - self.bbox.0).as_f64(), (self.bbox.3 - self.bbox.1).as_f64());
        let imb_x = ((x0 - self.bbox.0) - (self.bbox.2 - x1)).abs().as_f64();
        let imb_y = ((y0 - self.bbox.1) - (self.bbox.3 - y1)).abs().as_f64();
        let short_x = USE_MIN_SPAN * w - (x1 - x0).as_f64();
        let short_y = USE_MIN_SPAN * h - (y1 - y0).as_f64();
        W_USE * ((imb_x - USE_MAX_IMBALANCE * w).max(0.0) + (imb_y - USE_MAX_IMBALANCE * h).max(0.0) + short_x.max(0.0) + short_y.max(0.0))
    }

    /// Full congestion penalty, built from scratch — only for `total_cost`
    /// bookkeeping (called a handful of times per run, not per move; the
    /// per-move delta is tracked incrementally by `anneal`'s own grid).
    fn full_congestion_penalty(&self, poses: &[Pose]) -> f64 {
        let mut demand: HashMap<(i32, i32), f64> = HashMap::new();
        let mut buf = Vec::new();
        for &n in &self.congest_nets {
            buf.clear();
            self.congest_contrib(n, poses, &mut buf);
            for &(bin, d) in &buf {
                *demand.entry(bin).or_insert(0.0) += d;
            }
        }
        demand.values().map(|&d| self.bin_penalty(d)).sum()
    }

    fn group_rule_cost(&self, a: usize, bs: &[usize], max: i64, poses: &[Pose]) -> f64 {
        let d = bs.iter().map(|&b| self.rule_gap(a, b, poses)).fold(f64::MAX, f64::min);
        if d > max as f64 {
            W_RULE * (d - max as f64)
        } else {
            0.0
        }
    }

    /// True-courtyard edge gap (spacing inflation removed), matching the
    /// placement gate's definition of proximity.
    fn rule_gap(&self, a: usize, b: usize, poses: &[Pose]) -> f64 {
        let shrink = |r: (Nm, Nm, Nm, Nm)| (r.0 + self.spacing, r.1 + self.spacing, r.2 - self.spacing, r.3 - self.spacing);
        gap(shrink(courtyard(&self.items[a], poses[a])), shrink(courtyard(&self.items[b], poses[b])))
    }

    /// Cost breakdown for `EDA_PLACE_DEBUG`: (hpwl, overlap+outside, rules+compactness, escape, edge, cross, use, congest).
    fn breakdown(&self, poses: &[Pose]) -> [f64; 8] {
        let mut b = [0.0; 8];
        for n in 0..self.nets.len() {
            let h = self.hpwl(n, poses).as_f64();
            b[0] += h;
            b[2] += self.compact_cost(n, h);
        }
        for i in 0..self.items.len() {
            let ci = self.keepout(i, poses[i]);
            for j in i + 1..self.items.len() {
                let ov = overlap(ci, self.keepout(j, poses[j]));
                if ov > 0 {
                    b[1] += W_OVERLAP * ((ov as f64).sqrt() + 500_000.0);
                }
            }
            let out = outside_area(ci, self.bounds(i));
            if out > 0 {
                b[1] += W_OUTSIDE * ((out as f64).sqrt() + 500_000.0);
            }
            b[3] += self.escape_cost(i, poses);
            b[4] += self.edge_cost(i, poses);
            b[5] += self.crossing_cost(i, poses) / 2.0;
        }
        for &(a, bb, max) in &self.pair_rules {
            let d = self.rule_gap(a, bb, poses);
            if d > max as f64 {
                b[2] += W_RULE * (d - max as f64);
            }
        }
        for (a, bs, max) in &self.group_rules {
            b[2] += self.group_rule_cost(*a, bs, *max, poses);
        }
        b[6] = self.use_cost(poses);
        b[7] = self.full_congestion_penalty(poses);
        b
    }

    fn total_cost(&self, poses: &[Pose]) -> f64 {
        let mut c = 0.0;
        for n in 0..self.nets.len() {
            let h = self.hpwl(n, poses).as_f64();
            c += h + self.compact_cost(n, h);
        }
        for i in 0..self.items.len() {
            let ci = self.keepout(i, poses[i]);
            for j in i + 1..self.items.len() {
                let ov = overlap(ci, self.keepout(j, poses[j]));
                if ov > 0 {
                    c += W_OVERLAP * ((ov as f64).sqrt() + 500_000.0);
                }
            }
            let out = outside_area(ci, self.bounds(i));
            if out > 0 {
                c += W_OUTSIDE * ((out as f64).sqrt() + 500_000.0);
            }
            if let Some(r) = self.region[i] {
                let out = region_escape(courtyard(&self.items[i], poses[i]), r);
                if out > 0.0 {
                    c += W_REGION * out;
                }
            }
        }
        for &(a, b, max) in &self.pair_rules {
            let d = self.rule_gap(a, b, poses);
            if d > max as f64 {
                c += W_RULE * (d - max as f64);
            }
        }
        for &(a, b, min) in &self.sep_rules {
            let d = self.rule_gap(a, b, poses);
            if d < min as f64 {
                c += W_RULE * (min as f64 - d);
            }
        }
        for (a, bs, max) in &self.group_rules {
            c += self.group_rule_cost(*a, bs, *max, poses);
        }
        for i in 0..self.items.len() {
            c += self.escape_cost(i, poses);
            c += self.edge_cost(i, poses);
            c += self.crossing_cost(i, poses) / 2.0;
        }
        c += self.use_cost(poses);
        c += self.full_congestion_penalty(poses);
        c
    }
}

fn orient(a: Point, b: Point, c: Point) -> i128 {
    (b.x - a.x).area(c.y - a.y) - (b.y - a.y).area(c.x - a.x)
}

/// Proper crossing of segments ab and cd (shared endpoints don't count).
fn segments_cross(a: Point, b: Point, c: Point, d: Point) -> bool {
    let o1 = orient(a, b, c).signum();
    let o2 = orient(a, b, d).signum();
    let o3 = orient(c, d, a).signum();
    let o4 = orient(c, d, b).signum();
    o1 != o2 && o3 != o4 && o1 != 0 && o2 != 0 && o3 != 0 && o4 != 0
}

/// Reference `J…` or a value/mpn naming a header/jack/USB/terminal.
fn is_edge_connector(part: &eda_model::Part) -> bool {
    eda_model::footprint::is_edge_connector(part)
}

fn decoupling_pairs(model: &ConstraintModel) -> Vec<(String, String)> {
    eda_model::decoupling_pairs(model)
}

fn snap_up(v: Nm, s: Nm) -> Nm {
    if s <= Nm::new(1) {
        v
    } else {
        v.div_euclid(s) * s + if v.rem_euclid(s) == Nm::ZERO { Nm::ZERO } else { s }
    }
}

fn snap_down(v: Nm, s: Nm) -> Nm {
    if s <= Nm::new(1) {
        v
    } else {
        v.div_euclid(s) * s
    }
}

fn snap(v: Nm, s: Nm) -> Nm {
    if s <= Nm::new(1) {
        v
    } else {
        s * eda_model::units::kiround(v.as_f64() / s.as_f64())
    }
}

/// What [`place_partial`] keeps: the parts it may move, the footprints that stay where they are, and which of the movable ones are on the back.
struct Keep<'k> {
    movable: &'k BTreeSet<String>,
    fixed: HashMap<String, FootprintInstance>,
    bottom: BTreeSet<String>,
    /// The rectangles of the board's box that are not board ([`place_partial_watched`]'s `blocked`), each an obstacle item.
    blocked: &'k [(Nm, Nm, Nm, Nm)],
}

/// A footprint that stays where it is, as an item at a pose of rotation 0 on its position: the box of its courtyard turned as the board has it, its pads
/// where they are about its position (mirrored and turned by `to_board`). Never moved, so its geometry need only be right at that one pose.
fn frozen_item(part: &eda_model::Part, fp: &eda_model::footprint::Footprint, at: &FootprintInstance, spacing: Nm) -> Item {
    // the courtyard as the board has it (turned, flipped, off-centre where it is: `placed_courtyard`), about its position
    let c = eda_model::footprint::placed_courtyard_of(fp, at);
    let (w, h) = (c.2 - c.0, c.3 - c.1);
    let offset = ((c.0 + c.2) / 2 - at.at.x, (c.1 + c.3) / 2 - at.at.y);
    let mut pads: Vec<(String, (Nm, Nm))> = fp
        .pads
        .iter()
        .map(|p| {
            let b = eda_model::footprint::to_board(at, p.at);
            (p.number.clone(), (b.x - at.at.x, b.y - at.at.y))
        })
        .collect();
    pads.sort_by(|a, b| a.0.cmp(&b.0));
    let boxed = boxed_pads(&pads, mm(1.3));
    Item { id: part.reference.clone(), connector: false, half: (w / 2 + spacing, h / 2 + spacing), offset, pads, pad_inset: Nm::ZERO, boxed, frozen: true, bottom: false, obstacle: None }
}

fn build_problem<'a>(model: &'a ConstraintModel, opts: &PlaceOptions) -> Result<Problem<'a>, Vec<CheckResult>> {
    build_problem_with(model, opts, None)
}

fn build_problem_with<'a>(model: &'a ConstraintModel, opts: &PlaceOptions, keep: Option<&Keep>) -> Result<Problem<'a>, Vec<CheckResult>> {
    let mut fails = Vec::new();
    let mut items = Vec::new();
    let mut parts: Vec<&eda_model::Part> = model.parts.iter().collect();
    parts.sort_by(|a, b| a.reference.cmp(&b.reference));
    for part in parts {
        // A partial placement takes the parts asked for and the footprints on the board; a part that is neither is not on the board and stays off it.
        let fixed = keep.and_then(|k| k.fixed.get(&part.reference));
        if keep.is_some_and(|k| fixed.is_none() && !k.movable.contains(&part.reference)) {
            continue;
        }
        match model.footprint_of(part) {
            Some(fp) => {
                if let Some(at) = fixed {
                    items.push(frozen_item(part, &fp, at, opts.spacing));
                    continue;
                }
                let bottom = keep.is_some_and(|k| k.bottom.contains(&part.reference));
                let mirror = if bottom { -1 } else { 1 };
                let mut pads: Vec<(String, (Nm, Nm))> = fp.pads.iter().map(|p| (p.number.clone(), (p.at.0 * mirror, p.at.1))).collect();
                pads.sort_by(|a, b| a.0.cmp(&b.0));
                // the courtyard where it is (`Footprint::courtyard_box`): its centre is off the origin for a footprint whose origin is pin 1
                let (x0, y0, x1, y1) = fp.courtyard_box();
                let (hw, hh) = ((x1 - x0) / 2, (y1 - y0) / 2);
                let (ox, oy) = ((x0 + x1) / 2, (y0 + y1) / 2);
                let half = (hw + opts.spacing, hh + opts.spacing);
                let pad_inset = fp.pads.iter().map(|p| (half.0 - (p.at.0 - ox).abs() - p.size.0 / 2).min(half.1 - (p.at.1 - oy).abs() - p.size.1 / 2)).min().unwrap_or(Nm::ZERO);
                let boxed = boxed_pads(&pads, mm(1.3));
                items.push(Item { id: part.reference.clone(), connector: is_edge_connector(part), half, offset: (ox * mirror, oy), pads, pad_inset, boxed, frozen: false, bottom, obstacle: None });
            }
            // A footprint that stays and that the model has no geometry for is no obstacle it can know of.
            None if fixed.is_some() => {}
            None => fails.push(CheckResult::fail(
                "place_precondition",
                &part.reference,
                format!("no footprint geometry (footprint={:?}, package={:?}); define it in `footprints` or use a built-in package name", part.footprint, part.package),
            )),
        }
    }
    if !fails.is_empty() {
        return Err(fails);
    }
    if items.is_empty() {
        return Err(vec![CheckResult::fail("place_precondition", "model", "no parts to place")]);
    }
    // What of the board's box is not board: each rectangle an obstacle the parts keep their copper-to-edge clearance from.
    let edge = model.board.tuning.copper_edge_clearance();
    for (k, r) in keep.map(|k| k.blocked).unwrap_or(&[]).iter().enumerate() {
        let half = ((r.2 - r.0) / 2 + edge, (r.3 - r.1) / 2 + edge);
        let centre = ((r.0 + r.2) / 2, (r.1 + r.3) / 2);
        items.push(Item { id: format!("Edge.Cuts#{k}"), connector: false, half, offset: (Nm::ZERO, Nm::ZERO), pads: Vec::new(), pad_inset: Nm::ZERO, boxed: Vec::new(), frozen: true, bottom: false, obstacle: Some(centre) });
    }
    let index: HashMap<String, usize> = items.iter().enumerate().map(|(i, it)| (it.id.clone(), i)).collect();

    let mut nets = Vec::new();
    let mut nets_of = vec![Vec::new(); items.len()];
    for net in &model.nets {
        let mut members = Vec::new();
        for pin in &net.pins {
            let Some((r, p)) = pin.split_once('.') else { continue };
            let Some(&i) = index.get(r) else { continue };
            if let Some(k) = items[i].pads.iter().position(|(n, _)| n == p) {
                members.push((i, k));
            }
        }
        if members.len() >= 2 {
            let n = nets.len();
            for &(i, _) in &members {
                if !nets_of[i].contains(&n) {
                    nets_of[i].push(n);
                }
            }
            nets.push(members);
        }
    }

    // Gate's packed bound per net, from true courtyard areas.
    let compact_limit: Vec<Option<f64>> = nets
        .iter()
        .map(|members| {
            let parts: std::collections::BTreeSet<usize> = members.iter().map(|&(i, _)| i).collect();
            if parts.len() < 2 || parts.len() > 6 || parts.iter().any(|&i| items[i].connector) {
                return None;
            }
            let area: f64 = parts.iter().map(|&i| ((items[i].half.0 - opts.spacing) * 2).as_f64() * ((items[i].half.1 - opts.spacing) * 2).as_f64()).sum();
            Some((COMPACT_RATIO * 2.0 * area.sqrt()).max(6_000_000.0))
        })
        .collect();

    let mut stubs = Vec::new();
    let mut stub_free = Vec::new();
    let mut stubs_of = vec![Vec::new(); items.len()];
    let free_two_pin = |id: &str| model.part(id).map_or(false, |p| p.pins.len() == 2 && !id.starts_with('J') && !id.starts_with('U'));
    for members in &nets {
        if members.len() == 2 && members[0].0 != members[1].0 {
            let (a, ka) = members[0];
            let (b, kb) = members[1];
            stubs_of[a].push(stubs.len());
            stubs_of[b].push(stubs.len());
            stubs.push((a, ka, b, kb));
            stub_free.push(free_two_pin(&items[a].id) || free_two_pin(&items[b].id));
        }
    }

    let mut pair_rules = Vec::new();
    let mut pair_rules_true = Vec::new();
    // A capacitor on a shared power net "decouples" every IC on it; like
    // the gate, only the nearest candidate IC has to be close.
    let mut group_rules: Vec<(usize, Vec<usize>, i64)> = Vec::new();
    for (c, u) in decoupling_pairs(model) {
        if let (Some(&ic), Some(&iu)) = (index.get(&c), index.get(&u)) {
            match group_rules.iter_mut().find(|(a, _, _)| *a == ic) {
                Some((_, bs, _)) => bs.push(iu),
                None => group_rules.push((ic, vec![iu], DECOUPLING_NM)),
            }
        }
    }
    for rule in &model.placement_rules {
        if let PlacementRule::Proximity { a, b, max_mm, .. } = rule {
            if let (Some(&ia), Some(&ib)) = (index.get(a), index.get(b)) {
                // 300 µm under the rule: the gate measures true courtyards
                // after snapping, and a linear penalty barely resists a
                // few-µm excess.
                pair_rules.push((ia, ib, ((max_mm * 1e6) as i64 - 300_000).max(0)));
                pair_rules_true.push((ia, ib, (max_mm * 1e6) as i64));
            }
        }
    }
    let mut sep_rules = Vec::new();
    for rule in &model.placement_rules {
        if let PlacementRule::Separation { a, b, min_mm, .. } = rule {
            if let (Some(&ia), Some(&ib)) = (index.get(a), index.get(b)) {
                sep_rules.push((ia, ib, (min_mm * 1e6) as i64 + 300_000));
            }
        }
    }
    for cl in &model.clusters {
        if let Some(&ia) = index.get(&cl.anchor) {
            for m in &cl.members {
                if let Some(&im) = index.get(m) {
                    pair_rules.push((ia, im, (CLUSTER_MM * 1e6) as i64));
                }
            }
        }
    }

    let auto_outline = opts.outline.is_none() && model.board.outline.is_none();
    let outline = match opts.outline.clone().or_else(|| model.board.outline.clone()) {
        Some(o) if o.len() >= 3 => o,
        Some(_) => return Err(vec![CheckResult::fail("place_precondition", "outline", "outline needs at least 3 points")]),
        None => {
            // Auto square: 2.5x the summed courtyard area, rounded up to mm.
            let area: f64 = items.iter().map(|it| (it.half.0 * 2).as_f64() * (it.half.1 * 2).as_f64()).sum();
            let side = Nm::new(((area * 2.5).sqrt() / 1e6).ceil() as i64) * NM_PER_MM;
            let side = side.max(items.iter().map(|it| it.half.0.max(it.half.1) * 2 + mm(1.0)).max().unwrap_or(mm(1.0)));
            vec![Point { x: Nm::ZERO, y: Nm::ZERO }, Point { x: side, y: Nm::ZERO }, Point { x: side, y: side }, Point { x: Nm::ZERO, y: side }]
        }
    };
    let bbox = (
        outline.iter().map(|p| p.x).min().unwrap(),
        outline.iter().map(|p| p.y).min().unwrap(),
        outline.iter().map(|p| p.x).max().unwrap(),
        outline.iter().map(|p| p.y).max().unwrap(),
    );
    // Edge keep-away for pads: the router's edge clearance plus room for a
    // via site (diameter + clearance each side) and one track, so a pad
    // row facing the edge can still escape (D3 on L4 sat 2.7 mm from the
    // edge with a 1 mm² pocket and no via site).
    let edge_margin = model.board.tuning.edge_clearance_nm + model.board.track_width + model.board.clearance;
    let inner = (bbox.0 + edge_margin, bbox.1 + edge_margin, bbox.2 - edge_margin, bbox.3 - edge_margin);
    let inner = if inner.2 > inner.0 && inner.3 > inner.1 { inner } else { bbox };
    // A track lane (not a via site): the label-side rule is what unsealed
    // D2/D3 on L4; a via-sized lane on IC pad rows made every 1.5 mm
    // decoupling rule infeasible (caps ended at 1.55 mm).
    let escape_lane = (model.board.track_width + 2 * model.board.clearance - opts.spacing).max(Nm::ZERO);
    // Small packages (SOT-23-6, SOT-23-5) have pockets a few cells wide
    // between their own pads and need room for a via site outward;
    // IC rows open onto the board and only need a track lane.
    let escape_lane_small = (model.board.via_diameter + 2 * model.board.clearance + model.board.track_width - opts.spacing).max(Nm::ZERO);

    let bin_nm: Nm = mm(2.0);
    let pitch = (model.board.track_width + model.board.clearance).max(Nm::new(1));
    let congest_capacity = model.board.layers.len() as f64 * bin_nm.as_f64() / pitch.as_f64();
    let congest_nets: Vec<usize> = (0..nets.len()).filter(|&n| nets[n].len() >= 2 && nets[n].len() <= 6).collect();

    let font = model.board.refdes_font(&outline);
    let keep_cache = (0..items.len()).map(|_| Cell::new(None)).collect();
    // A floorplan that names a part this board does not have is a stale
    // plan, not a harmless mismatch: fail rather than silently placing the
    // rest of the board without the block it thought it had.
    if let Some(fp) = &opts.floorplan {
        let unknown: Vec<&str> = fp.modules.iter().flat_map(|m| m.refs.iter()).filter(|r| !index.contains_key(r.as_str())).map(|r| r.as_str()).collect();
        if !unknown.is_empty() {
            return Err(vec![CheckResult::fail("floorplan_stale", "modules", format!("the floorplan assigns parts this design does not have: {}", unknown.join(" ")))]);
        }
    }
    let region: Vec<Option<(Nm, Nm, Nm, Nm)>> = items.iter().map(|it| opts.floorplan.as_ref().and_then(|f| f.region_of(&it.id))).collect();
    let movable = (0..items.len()).filter(|&i| !items[i].frozen).collect();
    Ok(Problem { region, keep_cache, sep_rules, items, index, nets, nets_of, compact_limit, pair_rules, pair_rules_true, group_rules, stubs, stub_free, stubs_of, bbox, escape_lane, escape_lane_small, inner, copper_edge: model.board.tuning.copper_edge_clearance(), outline, auto_outline, spacing: opts.spacing, font, model, bin_nm, congest_capacity, congest_nets, movable, watch: None })
}

/// Connectivity-aware placement order: the highest-degree part seeds a
/// breadth-first walk over the shared-net graph (each item's neighbours —
/// other items on any of its nets — visited in degree order), so directly
/// connected parts land next to each other on the shelf pack below instead
/// of in whatever order they happened to sort alphabetically. Anything
/// left unreached (disconnected islands) is appended by degree.
fn connectivity_order(pb: &Problem) -> Vec<usize> {
    let n = pb.items.len();
    let degree = |i: usize| pb.nets_of[i].len();
    let mut order = Vec::with_capacity(n);
    let mut visited = vec![false; n];
    let mut remaining: Vec<usize> = (0..n).collect();
    remaining.sort_by_key(|&i| (std::cmp::Reverse(degree(i)), pb.items[i].id.clone()));

    let mut queue: std::collections::VecDeque<usize> = std::collections::VecDeque::new();
    for &seed in &remaining.clone() {
        if visited[seed] {
            continue;
        }
        visited[seed] = true;
        queue.push_back(seed);
        while let Some(i) = queue.pop_front() {
            order.push(i);
            let mut neighbours: Vec<usize> = Vec::new();
            for &net in &pb.nets_of[i] {
                for &(oi, _) in &pb.nets[net] {
                    if oi != i && !visited[oi] && !neighbours.contains(&oi) {
                        neighbours.push(oi);
                    }
                }
            }
            neighbours.sort_by_key(|&k| (std::cmp::Reverse(degree(k)), pb.items[k].id.clone()));
            for k in neighbours {
                if !visited[k] {
                    visited[k] = true;
                    queue.push_back(k);
                }
            }
        }
    }
    order
}

/// Initial placement: shelf packing. Parts in connectivity order are laid
/// left-to-right in rows across the board width; every row is as tall as
/// its tallest member. Overlap-free and inside the board by construction
/// whenever the board is big enough, which is what makes legalisation a
/// no-op for the common case.
fn initial(pb: &Problem, snap_nm: Nm) -> Vec<Pose> {
    let n = pb.items.len();
    let order = connectivity_order(pb);
    let mut poses = vec![Pose { x: Nm::ZERO, y: Nm::ZERO, rot: 0, label: LabelSide::Above }; n];
    let (bx0, by0, bx1, by1) = pb.bbox;

    // Edge connectors first, walking the perimeter: along the top edge
    // left to right, then down the right edge, along the bottom, up the
    // left — long side along the edge, flush against it. The inner
    // rectangle left over is inset by the thickest connector on each edge.
    let mut inset = [Nm::ZERO; 4]; // top, right, bottom, left
    let mut edge = 0usize;
    let mut along = Nm::ZERO;
    for &i in order.iter().filter(|&&i| pb.items[i].connector) {
        let (hw, hh) = pb.items[i].half;
        let (long, thick) = ((hw.max(hh)) * 2, (hw.min(hh)) * 2);
        let mut placed = false;
        for _ in 0..4 {
            let edge_len = if edge % 2 == 0 { bx1 - bx0 } else { by1 - by0 };
            if along + long <= edge_len || along == Nm::ZERO {
                let rot: u8 = if (edge % 2 == 0) == (hw >= hh) { 0 } else { 1 };
                let c = along + long / 2;
                let (x, y) = match edge {
                    0 => (bx0 + c, by0 + thick / 2),
                    1 => (bx1 - thick / 2, by0 + c),
                    2 => (bx1 - c, by1 - thick / 2),
                    _ => (bx0 + thick / 2, by1 - c),
                };
                // (x, y) is where the courtyard's centre goes; the position is off it by the courtyard's shift
                let (dx, dy) = centre_shift(&pb.items[i], rot);
                poses[i] = pb.flush_to_edge(i, Pose { x: snap(x - dx, snap_nm), y: snap(y - dy, snap_nm), rot, label: LabelSide::Above }, snap_nm);
                inset[edge] = inset[edge].max(thick);
                along += long;
                placed = true;
                break;
            }
            edge = (edge + 1) % 4;
            along = Nm::ZERO;
        }
        if !placed {
            let (dx, dy) = centre_shift(&pb.items[i], 0);
            poses[i] = pb.flush_to_edge(i, Pose { x: bx0 + long / 2 - dx, y: by0 + thick / 2 - dy, rot: 0, label: LabelSide::Above }, snap_nm);
        }
    }

    // Everyone else: shelf packing across the inner rectangle, in
    // connectivity order so directly connected parts land adjacent.
    let (ix0, iy0, ix1) = (bx0 + inset[3], by0 + inset[0], bx1 - inset[1]);
    let mut x = ix0;
    let mut y = iy0;
    let mut row_h = Nm::ZERO;
    for &i in order.iter().filter(|&&i| !pb.items[i].connector) {
        let (w, h) = (pb.items[i].half.0 * 2, pb.items[i].half.1 * 2);
        if x + w > ix1 && x > ix0 {
            x = ix0;
            y += row_h;
            row_h = Nm::ZERO;
        }
        let (dx, dy) = centre_shift(&pb.items[i], 0);
        poses[i] = Pose { x: snap(x + w / 2 - dx, snap_nm), y: snap(y + h / 2 - dy, snap_nm), rot: 0, label: LabelSide::Above };
        x += w;
        row_h = row_h.max(h);
    }
    poses
}

fn anneal(pb: &Problem, poses: &mut [Pose], opts: &PlaceOptions) {
    let n = pb.items.len();
    // The items a move may touch: all of them, or a partial placement's movable ones (`Problem::movable`). With every item movable the picks
    // below are the indices themselves, so a full placement draws the same moves as before the list existed.
    let mv = &pb.movable;
    let m = mv.len();
    if n == 0 || m == 0 {
        return;
    }
    let mut rng = Rng(opts.seed ^ 0xA5A5_5A5A_1234_5678);
    let span = ((pb.bbox.2 - pb.bbox.0).max(pb.bbox.3 - pb.bbox.1)).as_f64();
    // Floor: a six-part board gets the schedule of a 25-part one — the
    // moves are cheap and the extra length is what lets a star net fold
    // into a ring instead of freezing in the first tidy local minimum.
    let total_moves = opts.moves_per_part * m.max(25);
    let mut cur = pb.total_cost(poses);
    let t0 = (cur / n as f64).max(1_000_000.0);
    let t_end = 10_000.0;
    let mut best = cur;
    let mut best_poses: Vec<Pose> = poses.to_vec();

    // Incremental RUDY-style congestion grid: bin -> demand. Rebuilt from
    // scratch here once, then kept in sync per move (only the touched
    // nets' bins change), so per-move cost stays cheap.
    let mut demand: HashMap<(i32, i32), f64> = HashMap::new();
    {
        let mut buf = Vec::new();
        for &net in &pb.congest_nets {
            buf.clear();
            pb.congest_contrib(net, poses, &mut buf);
            for &(bin, d) in &buf {
                *demand.entry(bin).or_insert(0.0) += d;
            }
        }
    }
    use std::collections::HashSet;
    let mut touched_nets: HashSet<usize> = HashSet::new();
    let mut touched_bins: HashSet<(i32, i32)> = HashSet::new();
    let mut old_contribs: Vec<((i32, i32), f64)> = Vec::new();
    let mut new_contribs: Vec<((i32, i32), f64)> = Vec::new();

    for step in 0..total_moves {
        let frac = step as f64 / total_moves.max(1) as f64;
        // `KeepRefreshing( false )` every so often: the progress shown, and an abort ends the run (the caller returns it as cancelled)
        if step % 1024 == 0 {
            if let Some(w) = pb.watch {
                if w.cancelled() {
                    break;
                }
                w.report((frac * 900.0) as u32);
            }
        }
        let temp = t0 * (t_end / t0).powf(frac);
        let reach = (span * (1.0 - frac) * 0.5).max(opts.snap.as_f64() * 2.0);

        let kind = rng.below(10);
        let pick = rng.below(m);
        let i = mv[pick];
        let old_i = poses[i];
        let mut j = usize::MAX;
        let mut old_j = old_i;
        if kind >= 6 && kind < 8 && m > 1 {
            let pick_j = rng.below(m);
            j = if pick_j == pick { mv[(pick + 1) % m] } else { mv[pick_j] };
            old_j = poses[j];
        }

        // Congestion nets touched by this move, and their demand
        // contribution before it (bin_penalty uses current `demand`).
        touched_nets.clear();
        touched_bins.clear();
        old_contribs.clear();
        for &net in &pb.nets_of[i] {
            if pb.congest_nets.contains(&net) {
                touched_nets.insert(net);
            }
        }
        if j != usize::MAX {
            for &net in &pb.nets_of[j] {
                if pb.congest_nets.contains(&net) {
                    touched_nets.insert(net);
                }
            }
        }
        for &net in &touched_nets {
            let start = old_contribs.len();
            pb.congest_contrib(net, poses, &mut old_contribs);
            for &(bin, _) in &old_contribs[start..] {
                touched_bins.insert(bin);
            }
        }
        let penalty_before_congest: f64 = touched_bins.iter().map(|b| pb.bin_penalty(*demand.get(b).unwrap_or(&0.0))).sum();
        let use_before = pb.use_cost(poses);

        let before = if kind < 5 {
            let c = pb.local_cost(i, poses);
            let dx = rng.range(-(reach as i64), reach as i64 + 1);
            let dy = rng.range(-(reach as i64), reach as i64 + 1);
            poses[i] = Pose {
                x: snap((old_i.x + Nm::new(dx)).clamp(pb.bbox.0, pb.bbox.2), opts.snap),
                y: snap((old_i.y + Nm::new(dy)).clamp(pb.bbox.1, pb.bbox.3), opts.snap),
                rot: old_i.rot,
                label: LabelSide::Above,
            };
            poses[i] = pb.flush_to_edge(i, poses[i], opts.snap);
            c
        } else if kind < 6 {
            // Jump: anywhere on the board, or — for an edge connector —
            // flush against a random edge with its long side along it.
            // Reach-limited displacement can't carry a long header across
            // a board already holding other parts; this can.
            let c = pb.local_cost(i, poses);
            let (hw, hh) = pb.items[i].half;
            if pb.items[i].connector {
                let side = rng.below(4);
                let rot: u8 = if (side < 2) == (hw >= hh) { 1 } else { 0 };
                let (w, h) = if rot == 1 { (hh * 2, hw * 2) } else { (hw * 2, hh * 2) };
                let x = match side {
                    0 => pb.bbox.0 + w / 2,
                    1 => pb.bbox.2 - w / 2,
                    _ => Nm::new(rng.range((pb.bbox.0 + w / 2).get(), ((pb.bbox.2 - w / 2).max(pb.bbox.0 + w / 2) + Nm::new(1)).get())),
                };
                let y = match side {
                    2 => pb.bbox.1 + h / 2,
                    3 => pb.bbox.3 - h / 2,
                    _ => Nm::new(rng.range((pb.bbox.1 + h / 2).get(), ((pb.bbox.3 - h / 2).max(pb.bbox.1 + h / 2) + Nm::new(1)).get())),
                };
                let (dx, dy) = centre_shift(&pb.items[i], rot);
                poses[i] = Pose { x: snap(x - dx, opts.snap), y: snap(y - dy, opts.snap), rot, label: LabelSide::Above };
            } else {
                poses[i] = Pose {
                    x: snap(Nm::new(rng.range(pb.bbox.0.get(), (pb.bbox.2 + Nm::new(1)).get())), opts.snap),
                    y: snap(Nm::new(rng.range(pb.bbox.1.get(), (pb.bbox.3 + Nm::new(1)).get())), opts.snap),
                    rot: old_i.rot,
                label: LabelSide::Above,
            };
            }
            c
        } else if kind < 8 && m > 1 {
            let c = pb.local_cost(i, poses) + pb.local_cost(j, poses);
            poses[i] = pb.flush_to_edge(i, Pose { x: old_j.x, y: old_j.y, rot: old_i.rot, label: LabelSide::Above }, opts.snap);
            poses[j] = pb.flush_to_edge(j, Pose { x: old_i.x, y: old_i.y, rot: old_j.rot, label: LabelSide::Above }, opts.snap);
            c
        } else {
            let c = pb.local_cost(i, poses);
            poses[i] = pb.flush_to_edge(i, Pose { rot: (old_i.rot + 1 + rng.below(3) as u8) % 4, ..old_i }, opts.snap);
            c
        };
        let after = if j != usize::MAX { pb.local_cost(i, poses) + pb.local_cost(j, poses) } else { pb.local_cost(i, poses) };

        new_contribs.clear();
        for &net in &touched_nets {
            let start = new_contribs.len();
            pb.congest_contrib(net, poses, &mut new_contribs);
            for &(bin, _) in &new_contribs[start..] {
                touched_bins.insert(bin);
            }
        }
        for &(bin, d) in &old_contribs {
            *demand.entry(bin).or_insert(0.0) -= d;
        }
        for &(bin, d) in &new_contribs {
            *demand.entry(bin).or_insert(0.0) += d;
        }
        let penalty_after_congest: f64 = touched_bins.iter().map(|b| pb.bin_penalty(*demand.get(b).unwrap_or(&0.0))).sum();

        // Local cost double-counts the (i,j) overlap term symmetrically on
        // both sides of the delta, so the delta stays exact.
        let delta = (after - before) + (penalty_after_congest - penalty_before_congest) + (pb.use_cost(poses) - use_before);
        let accept = delta <= 0.0 || rng.unit() < (-delta / temp).exp();
        if accept {
            cur += delta;
            if cur < best {
                best = cur;
                best_poses.copy_from_slice(poses);
            }
        } else {
            poses[i] = old_i;
            if j != usize::MAX {
                poses[j] = old_j;
            }
            // Undo the grid update: remove what we added, restore what we removed.
            for &(bin, d) in &new_contribs {
                *demand.entry(bin).or_insert(0.0) -= d;
            }
            for &(bin, d) in &old_contribs {
                *demand.entry(bin).or_insert(0.0) += d;
            }
        }
    }
    // Recompute exactly and keep whichever is truly better.
    let exact_cur = pb.total_cost(poses);
    let exact_best = pb.total_cost(&best_poses);
    if exact_best < exact_cur {
        poses.copy_from_slice(&best_poses);
    }
}

/// Greedy polish: for every item try each rotation at its current spot,
/// flush against every other item's courtyard on all four sides (centre-
/// and corner-aligned) and, for connectors, flush on each board edge;
/// keep the best exact-cost improvement that is overlap-free and inside
/// the board. Sweeps until nothing improves (bounded). Annealing gets
/// the global shape right; this folds nets tight in a way random
/// displacement rarely finishes — a six-way star net into a ring, a
/// stranded header onto its edge.
fn polish(pb: &Problem, poses: &mut [Pose], snap_nm: Nm) {
    let n = pb.items.len();
    let clean_at = |pb: &Problem, poses: &[Pose], i: usize| -> bool {
        let ci = pb.keepout(i, poses[i]);
        if outside_area(ci, pb.bounds(i)) > 0 {
            return false;
        }
        (0..n).all(|j| j == i || overlap(ci, pb.keepout(j, poses[j])) == 0)
    };
    let cost_of = |pb: &Problem, poses: &[Pose], i: usize| pb.local_cost(i, poses) + pb.use_cost(poses) + pb.full_congestion_penalty(poses);
    for _sweep in 0..4 {
        let mut improved = false;
        for &i in &pb.movable {
            let start = poses[i];
            let base = cost_of(pb, poses, i);
            let mut best = (base, start);
            for rot in 0..4u8 {
                let probe = Pose { rot, ..start };
                let ci = pb.keepout(i, probe);
                let (w, h) = (ci.2 - ci.0, ci.3 - ci.1);
                // The candidates below are where the courtyard's centre goes; the pose is off it by the courtyard's shift
                // (`centre_shift`, zero for a courtyard symmetric about the origin). The first is the pose as it is.
                let (sx, sy) = centre_shift(&pb.items[i], rot);
                let mut cands: Vec<(Nm, Nm)> = vec![(start.x + sx, start.y + sy)];
                for j in 0..n {
                    if j == i {
                        continue;
                    }
                    let cj = pb.keepout(j, poses[j]);
                    let (jdx, jdy) = centre_shift(&pb.items[j], poses[j].rot);
                    let (jx, jy) = (poses[j].x + jdx, poses[j].y + jdy);
                    // Right / left / below / above of j, centre-aligned and
                    // aligned to j's near corners.
                    // Snapped outward so the snapped courtyards still
                    // touch rather than overlap.
                    for ay in [jy, cj.1 + h / 2, cj.3 - h / 2] {
                        cands.push((snap_up(cj.2 + w / 2, snap_nm), ay));
                        cands.push((snap_down(cj.0 - w / 2, snap_nm), ay));
                    }
                    for ax in [jx, cj.0 + w / 2, cj.2 - w / 2] {
                        cands.push((ax, snap_up(cj.3 + h / 2, snap_nm)));
                        cands.push((ax, snap_down(cj.1 - h / 2, snap_nm)));
                    }
                }
                // Around every pad of the other parts on this item's
                // nets: the spots a designer tries first when a stub
                // crosses or a net is long, and ones no neighbour's
                // courtyard edge happens to line up with.
                for &net in &pb.nets_of[i] {
                    for &(j, k) in &pb.nets[net] {
                        if j == i {
                            continue;
                        }
                        let q = pb.pad_center(j, k, poses[j]);
                        // Three rings out from the pad: the nearest spot
                        // is often inside a decoupling ring or another
                        // part's courtyard; the next ones are not.
                        for (dx, dy) in [(w, Nm::ZERO), (-w, Nm::ZERO), (Nm::ZERO, h), (Nm::ZERO, -h), (w, h), (-w, h), (w, -h), (-w, -h)] {
                            for m in [3, 6, 10] {
                                cands.push((q.x + dx * m / 4, q.y + dy * m / 4));
                            }
                        }
                    }
                }
                if pb.items[i].connector {
                    for t in [0.25, 0.5, 0.75] {
                        let x = pb.bbox.0 + Nm::new(((pb.bbox.2 - pb.bbox.0).as_f64() * t) as i64);
                        let y = pb.bbox.1 + Nm::new(((pb.bbox.3 - pb.bbox.1).as_f64() * t) as i64);
                        cands.push((snap_up(pb.bbox.0 + w / 2, snap_nm), y));
                        cands.push((snap_down(pb.bbox.2 - w / 2, snap_nm), y));
                        cands.push((x, snap_up(pb.bbox.1 + h / 2, snap_nm)));
                        cands.push((x, snap_down(pb.bbox.3 - h / 2, snap_nm)));
                    }
                }
                for (x, y) in cands {
                    let (x, y) = (x - sx, y - sy);
                    poses[i] = Pose { x: snap(x, snap_nm), y: snap(y, snap_nm), rot, label: LabelSide::Above };
                    if clean_at(pb, poses, i) {
                        let c = cost_of(pb, poses, i);
                        if c < best.0 - 1.0 {
                            best = (c, poses[i]);
                        }
                    }
                }
            }
            poses[i] = best.1;
            if best.0 < base - 1.0 {
                improved = true;
                if std::env::var_os("EDA_PLACE_DEBUG").is_some() {
                    eprintln!("polish: {} {:.0} -> {:.0} at ({},{}) rot {}", pb.items[i].id, base, best.0, best.1.x, best.1.y, best.1.rot);
                }
            }
        }
        if !improved {
            break;
        }
    }
}

/// Margin, nm, from the placed cluster's true courtyards to an auto-sized
/// board edge (routing channel + mechanical clearance).
const AUTO_OUTLINE_MARGIN: Nm = Nm::new(2_000_000);

/// Shrink an auto-sized outline to the placed cluster: the board becomes
/// the union of true courtyards plus `AUTO_OUTLINE_MARGIN`, except on a
/// side where an edge connector is the outermost part — there the margin
/// is just the routing spacing plus edge clearance so the header stays on
/// the edge. Rounded out to a 0.5 mm grid and re-based at (0, 0). A generous square is
/// right for annealing (room to move) and wrong as a deliverable (a
/// breakout with a quarter of bare copper reads as unfinished).
fn shrink_outline(pb: &Problem, poses: &mut [Pose]) -> (Vec<Point>, (Nm, Nm, Nm, Nm)) {
    let sp = pb.spacing;
    let (mut x0, mut y0, mut x1, mut y1) = (Nm::MAX, Nm::MAX, Nm::MIN, Nm::MIN);
    let mut flush = [false; 4]; // left, top, right, bottom held by a connector
    let rects: Vec<(Nm, Nm, Nm, Nm)> = pb.items.iter().zip(poses.iter()).map(|(it, p)| {
        let r = courtyard(it, *p);
        (r.0 + sp, r.1 + sp, r.2 - sp, r.3 - sp)
    }).collect();
    for r in &rects {
        x0 = x0.min(r.0);
        y0 = y0.min(r.1);
        x1 = x1.max(r.2);
        y1 = y1.max(r.3);
    }
    for (it, r) in pb.items.iter().zip(rects.iter()) {
        if it.connector {
            flush[0] |= r.0 == x0;
            flush[1] |= r.1 == y0;
            flush[2] |= r.2 == x1;
            flush[3] |= r.3 == y1;
        }
    }
    // On a tiny board the margin is capped at a quarter of the cluster so
    // the parts still span most of it (`placement_board_use`: ≥ 0.5). A
    // held side keeps the routing spacing plus KiCad's 0.5 mm copper-to-
    // edge clearance, so a track skirting the header's outer pads still
    // clears the edge, and is not rounded further out (gate
    // `placement_edge_connector`: ≤ 1.5 mm); the opposite side absorbs
    // the rounding so the board dimension still comes out on the grid.
    const HELD: Nm = Nm::new(1_200_000);
    const GRID: Nm = Nm::new(500_000);
    let span_of = |lo: Nm, hi: Nm, held_lo: bool, held_hi: bool| -> (Nm, Nm) {
        let margin = AUTO_OUTLINE_MARGIN.min((hi - lo) / 4);
        match (held_lo, held_hi) {
            (true, true) => (snap_down(lo - HELD, mm(0.1)), snap_up(hi + HELD, mm(0.1))),
            (true, false) => {
                let b0 = snap_down(lo - HELD, mm(0.1));
                (b0, b0 + snap_up(hi + margin - b0, GRID))
            }
            (false, true) => {
                let b1 = snap_up(hi + HELD, mm(0.1));
                (b1 - snap_up(b1 - (lo - margin), GRID), b1)
            }
            (false, false) => (snap_down(lo - margin, GRID), snap_up(hi + margin, GRID)),
        }
    };
    let (bx0, bx1) = span_of(x0, x1, flush[0], flush[2]);
    let (by0, by1) = span_of(y0, y1, flush[1], flush[3]);
    for p in poses.iter_mut() {
        p.x -= bx0;
        p.y -= by0;
    }
    let (w, h) = (bx1 - bx0, by1 - by0);
    (vec![Point { x: Nm::ZERO, y: Nm::ZERO }, Point { x: w, y: Nm::ZERO }, Point { x: w, y: h }, Point { x: Nm::ZERO, y: h }], (Nm::ZERO, Nm::ZERO, w, h))
}

/// Push overlapping courtyards apart (each half the penetration along the
/// axis of least overlap) and pull stragglers inside the board.
/// Deterministic, bounded; returns whether the result is clean.
/// Final pass for proximity rules, measured exactly as the gate does
/// (true courtyard gap against the rule's true maximum). The anneal's
/// linear penalty leaves near misses of a few hundred µm (sweep: 5.17 mm
/// against 5, 1.62 against 1.5); here the part that is not an edge
/// connector walks toward its partner in snap steps until the rule holds
/// or the next step would overlap something or leave the board.
// A gate-closed repair pass was built here and removed. The result is
// worth keeping, and so is the way the evidence for it fell apart.
//
// The premise still looks right: every cost term in this file models what
// `check_placement` will say, and both placement bugs found the same day
// were that model drifting from the gate. So the pass ran after
// legalisation, asked the real gate what was failing, applied a targeted
// repair, and kept a move only when the gate's own failure count strictly
// dropped -- an acceptance rule no weight can offer.
//
// One genuine defect turned up: the first cut scored with
// `check_placement_locality`, which does not contain
// `placement_proximity`, so any repair that broke a proximity rule
// counted as a strict improvement. Six of eight L4 seeds then failed on
// proximity, and scoring with the full `check_placement` took that back
// to three. That part is mechanism, not noise.
//
// What could *not* be shown is that the pass helps. Corrected, it
// measured 2/8 first-pass -- identical to removing it entirely. It is
// gone because it buys a gates dependency and a repair loop for no
// measurable gain, not because it was proven harmful.
//
// The caution for whoever tries again: L4 first-pass over eight seeds is
// a chaotic statistic. Two builds whose cost functions are algebraically
// identical, differing only in float rounding, measured 4/8 and 2/8.
// Annealing amplifies a last-bit difference into a different board, so
// n=8 cannot resolve anything smaller than a large effect. Several
// conclusions reached on that metric in one afternoon -- including a
// reverted compactness weight -- rest on less evidence than they seemed
// to at the time.

fn repair_rules(pb: &Problem, poses: &mut [Pose], snap_nm: Nm, debug: bool) {
    let n = pb.items.len();
    // A repair pose must be clean in every sense the gates check, the
    // floorplan region included. Without the region test this pass happily
    // shoves a part a millimetre out of its own block to close a proximity
    // rule, and the run then fails `placement_region` having "fixed"
    // `placement_proximity` -- which is what it did on every board until
    // this clause existed.
    let clean_at = |poses: &[Pose], i: usize| -> bool {
        let ci = pb.keepout(i, poses[i]);
        outside_area(ci, pb.bounds(i)) == 0
            && pb.region[i].map_or(true, |r| region_escape(courtyard(&pb.items[i], poses[i]), r) == 0.0)
            && (0..n).all(|j| j == i || overlap(ci, pb.keepout(j, poses[j])) == 0)
    };
    for _ in 0..3 {
        let mut any = false;
        for &(a, b, max) in &pb.pair_rules_true {
            if pb.rule_gap(a, b, poses) <= max as f64 {
                continue;
            }
            // Try the non-connector (or smaller) part first, then the
            // other one; a connector only slides along its own edge (one
            // axis), which legalize re-flushes afterwards.
            let area = |i: usize| { let c = courtyard(&pb.items[i], poses[i]); (c.2 - c.0).get() * (c.3 - c.1).get() };
            let first = match (pb.items[a].connector, pb.items[b].connector) {
                (true, false) => b,
                (false, true) => a,
                _ => if area(a) <= area(b) { a } else { b },
            };
            for mover in [first, if first == a { b } else { a }] {
            if pb.items[mover].frozen {
                continue;
            }
            let axis_only = pb.items[mover].connector;
            // Windowed search: the best clean pose for the mover within
            // ±8 snaps, then repeat from there. A single axis step is
            // often blocked by a neighbour's keepout while a diagonal or
            // a two-snap hop is not.
            for _round in 0..6 {
                let d0 = pb.rule_gap(a, b, poses);
                if d0 <= max as f64 {
                    break;
                }
                let start = poses[mover];
                let mut best: Option<(f64, Pose)> = None;
                for label in [LabelSide::Above, LabelSide::Below, LabelSide::Left, LabelSide::Right] {
                for rot in 0..4u8 {
                if axis_only && rot != start.rot { continue }
                for sx in -40..=40i64 {
                    for sy in -40..=40i64 {
                        if sx == 0 && sy == 0 && rot == start.rot && label == start.label { continue }
                        if axis_only && sx != 0 && sy != 0 { continue }
                        let probe = Pose { x: start.x + sx * snap_nm, y: start.y + sy * snap_nm, rot, label };
                        poses[mover] = probe;
                        if clean_at(poses, mover) {
                            let d = pb.rule_gap(a, b, poses);
                            if d < d0 && best.map_or(true, |(bd, _)| d < bd) {
                                best = Some((d, probe));
                            }
                        }
                    }
                }
                }
                }
                match best {
                    Some((_, p)) => { poses[mover] = p; any = true; }
                    None => { poses[mover] = start; break; }
                }
            }
            if pb.rule_gap(a, b, poses) <= max as f64 { break; }
            }
            if debug {
                eprintln!("place debug: rule {}-{} gap {:.0} (max {max}) after repair", pb.items[a].id, pb.items[b].id, pb.rule_gap(a, b, poses));
            }
        }
        if !any {
            break;
        }
    }
}

fn legalize(pb: &Problem, poses: &mut [Pose], snap_nm: Nm) -> bool {
    let n = pb.items.len();
    let clamp_inside = |pb: &Problem, poses: &mut [Pose], i: usize| {
        let ci = pb.keepout(i, poses[i]);
        let bb = pb.bounds(i);
        let mut dx = Nm::ZERO;
        let mut dy = Nm::ZERO;
        if ci.0 < bb.0 {
            dx += bb.0 - ci.0;
        }
        if ci.2 > bb.2 {
            dx -= ci.2 - bb.2;
        }
        if ci.1 < bb.1 {
            dy += bb.1 - ci.1;
        }
        if ci.3 > bb.3 {
            dy -= ci.3 - bb.3;
        }
        if dx != Nm::ZERO || dy != Nm::ZERO {
            // Snap toward the interior so an odd half-extent can't
            // oscillate half a snap outside the edge forever.
            poses[i].x = snap(poses[i].x + dx, snap_nm) + dx.signum() * snap_nm;
            poses[i].y = snap(poses[i].y + dy, snap_nm) + dy.signum() * snap_nm;
            true
        } else {
            false
        }
    };
    let frozen = |i: usize| pb.items[i].frozen;
    for _ in 0..500 {
        let mut moved = false;
        for &i in &pb.movable {
            moved |= clamp_inside(pb, poses, i);
        }
        for i in 0..n {
            for j in i + 1..n {
                // Two footprints that stay are none of a partial placement's business, whatever they overlap.
                if frozen(i) && frozen(j) {
                    continue;
                }
                let ci = pb.keepout(i, poses[i]);
                let cj = pb.keepout(j, poses[j]);
                if overlap(ci, cj) == 0 {
                    continue;
                }
                let px = (ci.2 - cj.0).min(cj.2 - ci.0);
                let py = (ci.3 - cj.1).min(cj.3 - ci.1);
                let dir_x: i64 = if poses[j].x >= poses[i].x { 1 } else { -1 };
                let dir_y: i64 = if poses[j].y >= poses[i].y { 1 } else { -1 };
                // An edge connector is an anchor: the other part takes
                // the whole push, and a connector that does move is
                // re-flushed so it never drifts off its edge.
                let (ci_conn, cj_conn) = (pb.items[i].connector, pb.items[j].connector);
                // A footprint that stays is an anchor too, firmer than a connector: the part being placed takes the whole push.
                let (wi, wj) = match (frozen(i), frozen(j), ci_conn, cj_conn) {
                    (true, _, _, _) => (0, 2),
                    (_, true, _, _) => (2, 0),
                    (_, _, true, false) => (0, 2),
                    (_, _, false, true) => (2, 0),
                    _ => (1, 1),
                };
                // Two connectors on one edge separate along that edge
                // (their centres differ most along it); pushing them
                // apart across it would only bounce off the board edge.
                let along_x = if ci_conn && cj_conn { (poses[i].x - poses[j].x).abs() >= (poses[i].y - poses[j].y).abs() } else { px <= py };
                // (A footprint that stays is not even snapped: it is where the board has it.)
                if along_x {
                    let step = px / 2 + snap_nm;
                    if !frozen(j) {
                        poses[j].x = snap(poses[j].x + dir_x * step * wj, snap_nm);
                    }
                    if !frozen(i) {
                        poses[i].x = snap(poses[i].x - dir_x * step * wi, snap_nm);
                    }
                } else {
                    let step = py / 2 + snap_nm;
                    if !frozen(j) {
                        poses[j].y = snap(poses[j].y + dir_y * step * wj, snap_nm);
                    }
                    if !frozen(i) {
                        poses[i].y = snap(poses[i].y - dir_y * step * wi, snap_nm);
                    }
                }
                poses[i] = pb.flush_to_edge(i, poses[i], snap_nm);
                poses[j] = pb.flush_to_edge(j, poses[j], snap_nm);
                moved = true;
            }
        }
        if !moved {
            return true;
        }
    }
    // Final verdict. A part sitting outside its floorplan block counts as
    // not legal here, so `place`'s own re-anneal loop gets a chance at it
    // rather than handing the gate a placement it is bound to fail.
    for i in 0..n {
        let ci = pb.keepout(i, poses[i]);
        if !frozen(i) && outside_area(ci, pb.bounds(i)) > 0 {
            return false;
        }
        if pb.region[i].map_or(false, |r| region_escape(courtyard(&pb.items[i], poses[i]), r) > 0.0) {
            return false;
        }
        for j in i + 1..n {
            if !(frozen(i) && frozen(j)) && overlap(ci, pb.keepout(j, poses[j])) > 0 {
                return false;
            }
        }
    }
    true
}

/// A placement generator. Every placer — ours, Cypress, anything wrapped —
/// speaks this so the loop can run N candidates from any mix and let the
/// gates and critic choose. Options live on the implementor.
pub trait Placer {
    fn name(&self) -> &str;
    fn place(&self, design: &Design, model: &ConstraintModel, seed: u64) -> Result<Design, Vec<CheckResult>>;
}

/// `eda-place`'s own annealer as a `Placer`.
pub struct Anneal(pub PlaceOptions);

impl Placer for Anneal {
    fn name(&self) -> &str {
        "eda-place"
    }
    fn place(&self, design: &Design, model: &ConstraintModel, seed: u64) -> Result<Design, Vec<CheckResult>> {
        place(design, model, &PlaceOptions { seed, ..self.0.clone() })
    }
}

/// Place every part of `model` on the board. `design` supplies provenance
/// and (if present) the schematic section, which is carried through
/// untouched; the returned design has a fresh `placement` section.
pub fn place(design: &Design, model: &ConstraintModel, opts: &PlaceOptions) -> Result<Design, Vec<CheckResult>> {
    // Size the board to the parts before packing them into it. Without
    // this the placer honours whatever outline the intent declared, and a
    // board two to three times larger than it needs passes every gate --
    // the parts are centred and spread across it, which is all the
    // board-use gate used to ask.
    let fitted;
    let opts = if opts.outline.is_none() && model.board.outline.is_some() && model.solver.fit_board_utilization > 0.0 {
        let outline = model.board.outline.clone().unwrap_or_default();
        let c = Point {
            x: (outline.iter().map(|p| p.x).min().unwrap_or(Nm::ZERO) + outline.iter().map(|p| p.x).max().unwrap_or(Nm::ZERO)) / 2,
            y: (outline.iter().map(|p| p.y).min().unwrap_or(Nm::ZERO) + outline.iter().map(|p| p.y).max().unwrap_or(Nm::ZERO)) / 2,
        };
        // `fit_outline` measures a placement, so give it one: every part
        // parked at the centre of the declared outline.
        let mut seed = design.clone();
        seed.placement = Some(PlacementSection {
            outline,
            footprints: model
                .parts
                .iter()
                .map(|p| FootprintInstance { id: p.reference.clone(), at: c, rot: 0, side: Side::Top, label: LabelSide::Above })
                .collect(),
            modules: Vec::new(),
        });
        let shrunk = eda_model::board::fit_outline(&seed, model, model.solver.fit_board_utilization, opts.fit_floor);
        fitted = PlaceOptions { outline: shrunk.placement.map(|pl| pl.outline), ..opts.clone() };
        &fitted
    } else {
        opts
    };
    // The floorplan is cut on the board the parts will actually get, not
    // the one the intent declared, so it runs after fitting and never
    // before. A caller that already has a plan keeps it.
    let planned;
    let opts = if model.solver.floorplan && opts.floorplan.is_none() {
        let o = opts.outline.clone().or_else(|| model.board.outline.clone()).unwrap_or_default();
        if o.is_empty() {
            return Err(vec![CheckResult::fail("floorplan_precondition", "board.outline", "solver.floorplan needs a board outline to cut into modules; none was declared and none was fitted")]);
        }
        let bb = (
            o.iter().map(|p| p.x).min().unwrap_or(Nm::ZERO),
            o.iter().map(|p| p.y).min().unwrap_or(Nm::ZERO),
            o.iter().map(|p| p.x).max().unwrap_or(Nm::ZERO),
            o.iter().map(|p| p.y).max().unwrap_or(Nm::ZERO),
        );
        let fp = eda_model::floorplan::plan(model, bb, opts.snap.max(mm(0.1)), opts.seed)
            .map_err(|e| vec![CheckResult::fail("floorplan_arrange", "modules", e)])?;
        planned = PlaceOptions { floorplan: Some(fp), ..opts.clone() };
        &planned
    } else {
        opts
    };
    let mut pb = build_problem(model, opts)?;
    let debug = std::env::var_os("EDA_PLACE_DEBUG").is_some();
    if debug {
        eprintln!("place debug: {} of {} items have a floorplan region", pb.region.iter().filter(|r| r.is_some()).count(), pb.items.len());
    }
    // Stage snapshots. The pipeline is initial -> anneal -> legalize ->
    // polish -> repair_rules, and until now the gates only ever saw the
    // last of those, so a failure could not be attributed to the stage
    // that caused it. With `EDA_PLACE_STAGES=<dir>` each stage drops a
    // design.json that `eda check --design` can score, which is also the
    // per-step scoring a constructive placer needs.
    let stage_dir = std::env::var_os("EDA_PLACE_STAGES").map(std::path::PathBuf::from);
    if let Some(d) = &stage_dir {
        std::fs::create_dir_all(d).expect("EDA_PLACE_STAGES directory is not creatable");
    }
    let mut stage_n = 0usize;
    macro_rules! stage {
        ($tag:expr, $poses:expr) => {
            if let Some(d) = &stage_dir {
                let mut snap = design.clone();
                snap.provenance.seed = opts.seed;
                let mut fps: Vec<FootprintInstance> = pb
                    .items
                    .iter()
                    .enumerate()
                    .zip($poses.iter())
                    .map(|((i, it), p): ((usize, &Item), &Pose)| instance(it, Pose { label: pb.label_side(i, *p), ..*p }))
                    .collect();
                fps.sort_by(|a, b| a.id.cmp(&b.id));
                snap.placement = Some(PlacementSection {
                    outline: pb.outline.clone(),
                    footprints: fps,
                    modules: opts
                        .floorplan
                        .as_ref()
                        .map(|f| f.modules.iter().map(|m| eda_model::ir::ModuleRegion { name: m.name.clone(), refs: m.refs.clone(), rect: m.rect }).collect())
                        .unwrap_or_default(),
                });
                snap.routing = None;
                let path = d.join(format!("{stage_n:02}_{}.json", $tag));
                std::fs::write(&path, serde_json::to_vec_pretty(&snap).expect("a Design always serialises"))
                    .unwrap_or_else(|e| panic!("could not write the stage snapshot {}: {e}", path.display()));
                stage_n += 1;
            }
        };
    }

    let t0 = std::time::Instant::now();
    let mut poses = initial(&pb, opts.snap);
    stage!("initial", poses);
    anneal(&pb, &mut poses, opts);
    stage!("anneal", poses);
    if debug {
        eprintln!("place debug: anneal {:.1}s", t0.elapsed().as_secs_f64());
        let rc: f64 = (0..pb.items.len()).map(|i| pb.region[i].map_or(0.0, |r| W_REGION * region_escape(courtyard(&pb.items[i], poses[i]), r))).sum();
        eprintln!("place debug: region cost after anneal {rc:.0}");
        for i in 0..pb.items.len() {
            if let Some(r) = pb.region[i] {
                let c = courtyard(&pb.items[i], poses[i]);
                if region_escape(c, r) > 0.0 { eprintln!("  out: {} courtyard {:?} region {:?}", pb.items[i].id, c, r); }
            }
        }
    }
    let mut clean = legalize(&pb, &mut poses, opts.snap);
    stage!("legalize", poses);
    // A run that legalisation can't clean up is a bad local minimum, not a
    // verdict on the board: re-anneal from the shelf pack under other
    // seeds before giving up.
    for retry in 1..=3u64 {
        if clean {
            break;
        }
        poses = initial(&pb, opts.snap);
        anneal(&pb, &mut poses, &PlaceOptions { seed: opts.seed.wrapping_add(retry.wrapping_mul(0x9E37_79B9)), ..opts.clone() });
        clean = legalize(&pb, &mut poses, opts.snap);
        stage!(format!("reseed{retry}"), poses);
    }
    // The edge inset is a heuristic against sealed pads, not a rule: on a
    // board too cramped for it (corpus dense_small_outline) give it up and
    // let placement_pad_reach be the judge.
    if !clean && pb.inner != pb.bbox {
        if debug {
            eprintln!("place debug: legalisation failed with the edge inset; retrying against the full outline");
        }
        pb.inner = pb.bbox;
        clean = legalize(&pb, &mut poses, opts.snap);
        for retry in 4..=6u64 {
            if clean {
                break;
            }
            poses = initial(&pb, opts.snap);
            anneal(&pb, &mut poses, &PlaceOptions { seed: opts.seed.wrapping_add(retry.wrapping_mul(0x9E37_79B9)), ..opts.clone() });
            clean = legalize(&pb, &mut poses, opts.snap);
            stage!(format!("reseed{retry}"), poses);
        }
    }
    if clean {
        let t1 = std::time::Instant::now();
        polish(&pb, &mut poses, opts.snap);
        clean = legalize(&pb, &mut poses, opts.snap);
        stage!("polish", poses);
        if clean {
            repair_rules(&pb, &mut poses, opts.snap, debug);
            clean = legalize(&pb, &mut poses, opts.snap);
            stage!("repair_rules", poses);
        }
        if debug {
            eprintln!("place debug: polish {:.1}s", t1.elapsed().as_secs_f64());
        }
    }

    if std::env::var_os("EDA_PLACE_DEBUG").is_some() {
        for si in 0..pb.stubs.len() {
            for ti in si + 1..pb.stubs.len() {
                if !(pb.stub_free[si] && pb.stub_free[ti]) {
                    continue;
                }
                let ((a, ka, b, kb), (c, kc, d, kd)) = (pb.stubs[si], pb.stubs[ti]);
                let (p, q) = (pb.pad_center(a, ka, poses[a]), pb.pad_center(b, kb, poses[b]));
                let (u, v) = (pb.pad_center(c, kc, poses[c]), pb.pad_center(d, kd, poses[d]));
                if segments_cross(p, q, u, v) {
                    eprintln!("place debug: crossing {}.{}-{}.{} x {}.{}-{}.{}", pb.items[a].id, pb.items[a].pads[ka].0, pb.items[b].id, pb.items[b].pads[kb].0, pb.items[c].id, pb.items[c].pads[kc].0, pb.items[d].id, pb.items[d].pads[kd].0);
                }
            }
        }
        let b = pb.breakdown(&poses);
        eprintln!("place debug: cost hpwl {:.0} overlap/outside {:.0} rules {:.0} escape {:.0} edge {:.0} cross {:.0} use {:.0} congest {:.0}", b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]);
    }
    let mut outline = pb.outline.clone();
    if clean && pb.auto_outline {
        let (o, _) = shrink_outline(&pb, &mut poses);
        outline = o;
    }
    if debug {
        for (i, it) in pb.items.iter().enumerate() {
            if !it.boxed.is_empty() {
                eprintln!("place debug: {} boxed {:?} faces {:?} label {:?} pads {:?}", it.id, it.boxed, pb.escape_faces(i, poses[i]), pb.label_side(i, poses[i]), it.pads.iter().map(|p| (p.0.as_str(), p.1)).collect::<Vec<_>>());
            }
        }
    }
    // The counter only orders the snapshot filenames; the last increment
    // has no reader, and this says so rather than letting a warning stand.
    let _ = stage_n;
    let mut footprints: Vec<FootprintInstance> = pb.items.iter().enumerate().zip(poses.iter()).map(|((i, it), p)| instance(it, Pose { label: pb.label_side(i, *p), ..*p })).collect();
    footprints.sort_by(|a, b| a.id.cmp(&b.id));

    let mut out = design.clone();
    out.provenance.seed = opts.seed;
    let modules = opts
        .floorplan
        .as_ref()
        .map(|f| f.modules.iter().map(|m| eda_model::ir::ModuleRegion { name: m.name.clone(), refs: m.refs.clone(), rect: m.rect }).collect())
        .unwrap_or_default();
    out.placement = Some(PlacementSection { outline, footprints, modules });
    out.routing = None;

    if !clean {
        let mut fails = vec![CheckResult::fail("place_legalize", "design", "could not resolve all courtyard overlaps within the outline; enlarge the board or relax rules")];
        if std::env::var_os("EDA_PLACE_DEBUG").is_some() {
            for (it, p) in pb.items.iter().zip(poses.iter()) {
                eprintln!("place debug: {} at ({},{}) rot {} courtyard {:?}", it.id, p.x, p.y, p.rot, courtyard(it, *p));
            }
        }
        // Report the offenders so the caller can act.
        for i in 0..pb.items.len() {
            let ci = pb.keepout(i, poses[i]);
            let outside = outside_area(ci, pb.bounds(i));
            if outside > 0 {
                fails.push(CheckResult::fail("place_outside", &pb.items[i].id, format!("{outside} nm² outside its bound (keepout {ci:?}, bound {:?}; non-connectors keep the edge margin)", pb.bounds(i))));
            }
            for j in i + 1..pb.items.len() {
                let ov = overlap(pb.keepout(i, poses[i]), pb.keepout(j, poses[j]));
                if ov > 0 {
                    fails.push(CheckResult::fail("place_overlap", format!("{}/{}", pb.items[i].id, pb.items[j].id), format!("{ov} nm²")));
                }
            }
        }
        return Err(fails);
    }
    // Fitting sized the board before the parts landed; trimming takes back
    // whatever rim they left empty. Edges holding an edge connector are
    // left alone, so connectors stay flush and nothing is re-placed.
    if model.solver.fit_board_utilization > 0.0 {
        let edges: std::collections::BTreeSet<String> =
            model.parts.iter().filter(|p| eda_model::footprint::is_edge_connector(p)).map(|p| p.reference.clone()).collect();
        for _ in 0..3 {
            match eda_model::board::trim_empty_edges(&out, model, &edges) {
                Some(t) => out = t,
                None => break,
            }
        }
    }
    // Silence unused-field lints for fields kept for diagnostics.
    let _ = (&pb.index, &pb.model, placed_pads as fn(&ConstraintModel, &eda_model::Part, &FootprintInstance) -> Option<Vec<eda_model::footprint::PlacedPad>>);
    Ok(out)
}

/// Place some of the board's footprints among the others, which stay where they are.
///
/// KiCad's Place > Auto-Place Footprints > "Place Selected Footprints" and "Place Off-Board Footprints" (`AUTOPLACE_TOOL::autoplaceSelected` and
/// `autoplaceOffboard`, pcbnew/autorouter/autoplace_tool.cpp at 8303b2ad) hand the footprints to `AR_AUTOPLACER`, a cost search over a routing matrix of
/// the board's cells (`ar_autoplacer.cpp`, `ar_matrix.cpp`). The studio runs this placer in its place (UI-LEFT P19, the user's choice of 2026-11-05):
/// the annealer, legaliser, polish and rule repair of [`place`], on the board's own outline -- never fitted, floorplanned, shrunk or trimmed --
/// with every footprint of `design.placement` that is not in `movable` an obstacle that never moves (`Item::frozen`). A movable part on the back is
/// placed on the back; its rotation is the quarter turn the placer chooses, as for [`place`].
///
/// Returns the new pose of every movable part (a part the model has no footprint geometry for is refused, `place_precondition`); the caller applies
/// them. A placement the legaliser cannot make overlap-free and inside the outline is refused with its offenders (`place_legalize`, `place_outside`,
/// `place_overlap`), as [`place`] refuses one -- two footprints that stay are not offenders, whatever they overlap.
pub fn place_partial(design: &Design, model: &ConstraintModel, opts: &PlaceOptions, movable: &BTreeSet<String>) -> Result<Vec<FootprintInstance>, Vec<CheckResult>> {
    place_partial_watched(design, model, opts, movable, &[], None)
}

/// [`place_partial`] on a board whose box is not all board, watched from another thread.
///
/// `blocked` are the rectangles of the outline's bounding box that are not board: the cutouts and the corners outside an outline that is not a rectangle
/// (the caller decomposes the board's outlines with their holes, `BOARD::GetBoardPolygonOutlines`); each is an obstacle no part may overlap, kept the
/// copper-to-edge clearance from, so a part is not put in a hole of the board. `watch` gets the progress and may abort the run: it then returns
/// [`PLACE_CANCELLED`] and nothing is placed (`AR_ABORT_PLACEMENT`, `commit.Revert()`).
pub fn place_partial_watched(
    design: &Design,
    model: &ConstraintModel,
    opts: &PlaceOptions,
    movable: &BTreeSet<String>,
    blocked: &[(Nm, Nm, Nm, Nm)],
    watch: Option<&PlaceWatch>,
) -> Result<Vec<FootprintInstance>, Vec<CheckResult>> {
    let cancelled = || vec![CheckResult::fail(PLACE_CANCELLED, "autoplace", "the placement was aborted")];
    let placement = design.placement.as_ref();
    let outline = opts
        .outline
        .clone()
        .or_else(|| placement.map(|p| p.outline.clone()))
        .filter(|o| o.len() >= 3)
        .ok_or_else(|| vec![CheckResult::fail("place_precondition", "outline", "the board has no outline to place the footprints in")])?;
    let unknown: Vec<&str> = movable.iter().filter(|r| model.part(r).is_none()).map(String::as_str).collect();
    if !unknown.is_empty() {
        return Err(vec![CheckResult::fail("place_precondition", unknown.join(" "), "no such part on the board")]);
    }
    let on_board = |keep: bool| -> Vec<&FootprintInstance> { placement.map(|p| p.footprints.iter().filter(|f| movable.contains(&f.id) == keep).collect()).unwrap_or_default() };
    let keep = Keep {
        movable,
        fixed: on_board(false).into_iter().map(|f| (f.id.clone(), f.clone())).collect(),
        bottom: on_board(true).into_iter().filter(|f| f.side == Side::Bottom).map(|f| f.id.clone()).collect(),
        blocked,
    };
    let opts = PlaceOptions { outline: Some(outline), floorplan: None, ..opts.clone() };
    let mut pb = build_problem_with(model, &opts, Some(&keep))?;
    pb.watch = watch;
    if pb.movable.is_empty() {
        return Ok(Vec::new());
    }
    // The footprints that stay, at their own positions (their geometry is already turned: `frozen_item`).
    let frozen: Vec<(usize, Pose)> = pb
        .items
        .iter()
        .enumerate()
        .filter(|(_, it)| it.frozen)
        .map(|(i, it)| match it.obstacle {
            Some((x, y)) => (i, Pose { x, y, rot: 0, label: LabelSide::Above }),
            None => {
                let f = &keep.fixed[&it.id];
                (i, Pose { x: f.at.x, y: f.at.y, rot: 0, label: f.label })
            }
        })
        .collect();
    let start = |pb: &Problem| -> Vec<Pose> {
        let mut poses = initial(pb, opts.snap);
        for &(i, p) in &frozen {
            poses[i] = p;
        }
        poses
    };
    let reseeded = |retry: u64| PlaceOptions { seed: opts.seed.wrapping_add(retry.wrapping_mul(0x9E37_79B9)), ..opts.clone() };
    let mut poses = start(&pb);
    anneal(&pb, &mut poses, &opts);
    if pb.cancelled() {
        return Err(cancelled());
    }
    let mut clean = legalize(&pb, &mut poses, opts.snap);
    for retry in 1..=3u64 {
        if clean || pb.cancelled() {
            break;
        }
        poses = start(&pb);
        anneal(&pb, &mut poses, &reseeded(retry));
        clean = legalize(&pb, &mut poses, opts.snap);
    }
    if !clean && pb.inner != pb.bbox {
        pb.inner = pb.bbox;
        clean = legalize(&pb, &mut poses, opts.snap);
        for retry in 4..=6u64 {
            if clean || pb.cancelled() {
                break;
            }
            poses = start(&pb);
            anneal(&pb, &mut poses, &reseeded(retry));
            clean = legalize(&pb, &mut poses, opts.snap);
        }
    }
    if pb.cancelled() {
        return Err(cancelled());
    }
    if let Some(w) = watch {
        w.report(900);
    }
    if clean {
        polish(&pb, &mut poses, opts.snap);
        clean = legalize(&pb, &mut poses, opts.snap);
        if clean {
            repair_rules(&pb, &mut poses, opts.snap, false);
            clean = legalize(&pb, &mut poses, opts.snap);
        }
    }
    if pb.cancelled() {
        return Err(cancelled());
    }
    if let Some(w) = watch {
        w.report(1000);
    }
    if !clean {
        let mut fails = vec![CheckResult::fail("place_legalize", "design", "could not place the footprints without overlapping the others or leaving the board; make room or place fewer")];
        for &i in &pb.movable {
            let ci = pb.keepout(i, poses[i]);
            let outside = outside_area(ci, pb.bounds(i));
            if outside > 0 {
                fails.push(CheckResult::fail("place_outside", &pb.items[i].id, format!("{outside} nm² outside its bound")));
            }
            for j in 0..pb.items.len() {
                let ov = if j == i || (!pb.items[j].frozen && j < i) { 0 } else { overlap(ci, pb.keepout(j, poses[j])) };
                if ov > 0 {
                    fails.push(CheckResult::fail("place_overlap", format!("{}/{}", pb.items[i].id, pb.items[j].id), format!("{ov} nm²")));
                }
            }
        }
        return Err(fails);
    }
    Ok(pb.movable.iter().map(|&i| instance(&pb.items[i], Pose { label: pb.label_side(i, poses[i]), ..poses[i] })).collect())
}

/// Total half-perimeter wirelength of a placed design, nm. A cheap,
/// generator-agnostic quality number for scorecards.
pub fn hpwl(design: &Design, model: &ConstraintModel) -> Option<Nm> {
    let pl = design.placement.as_ref()?;
    let mut centers: HashMap<String, Point> = HashMap::new();
    for fp in &pl.footprints {
        let part = model.part(&fp.id)?;
        for pad in placed_pads(model, part, fp)? {
            centers.insert(format!("{}.{}", fp.id, pad.number), pad.center);
        }
    }
    let mut total = Nm::ZERO;
    for net in &model.nets {
        let pts: Vec<&Point> = net.pins.iter().filter_map(|p| centers.get(p)).collect();
        if pts.len() < 2 {
            continue;
        }
        let x0 = pts.iter().map(|p| p.x).min().unwrap();
        let x1 = pts.iter().map(|p| p.x).max().unwrap();
        let y0 = pts.iter().map(|p| p.y).min().unwrap();
        let y1 = pts.iter().map(|p| p.y).max().unwrap();
        total += (x1 - x0) + (y1 - y0);
    }
    Some(total)
}
