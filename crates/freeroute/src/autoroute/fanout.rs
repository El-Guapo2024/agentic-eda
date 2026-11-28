//! The fanout before the batch passes: each SMD pin given a short escape
//! trace and a via of its net, so the passes route via to via rather than
//! pin to pin, and a pin of a plane net reaches its plane. Ported from
//! FreeRouting 2.5.0's `autoroute/pipeline/BatchFanout.java` (the pass
//! sequencing) and `RoutingBoard.fanout` (one pin), with the maze's escape
//! lengths (`MazeSearchEngine`, `isFanout`): the via no nearer the pin's
//! centre than `min_escape_length_mm`, the trace on the pin's layer no
//! farther than `max_escape_length_mm`.
//!
//! What is not taken from 2.5: the per-pin time limit (`TimeLimit`,
//! `max_milliseconds_per_pin` times the pass) and the stage timeout -- the
//! port's searches have no clock, and a fanout pass is bounded by its pins;
//! `fallbackToBoardVias`, which only matters for a net class with a via
//! rule of its own that has no vias (the boards from designs have one via
//! rule); `enforceStrictDrc`, which rips a routed escape with a clearance
//! violation -- the port inserts only what its clearance check passes; and
//! the progress listener and diagnostics.

use std::collections::HashMap;

use crate::geometry::FloatPoint;
use crate::model::ItemKind;
use crate::routing::RoutingBoard;

use super::batch::{progress, pure_smd_net, route_connection, RouteResult, Routed, PURE_SMD_VIA_COST_FACTOR};
use super::control::{Control, FanoutEscape};

/// The fanout's settings: FreeRouting 2.5's `FanoutSettings`, with its
/// defaults (`DefaultSettings`).
#[derive(Debug, Clone, PartialEq)]
pub struct FanoutSettings {
    /// `max_passes`: 20.
    pub max_passes: i32,
    /// `min_escape_length_mm`: 2.5 mm, in board units.
    pub min_escape_length: f64,
    /// `max_escape_length_mm`: 4.5 mm, in board units.
    pub max_escape_length: f64,
    /// `ripup_allowed`: true.
    pub ripup_allowed: bool,
}

impl FanoutSettings {
    /// FreeRouting 2.5's defaults on a board of `units_per_mm` units to the
    /// millimetre (`communication.getResolution(UM)` times 1000).
    pub fn defaults(units_per_mm: f64) -> FanoutSettings {
        FanoutSettings { max_passes: 20, min_escape_length: 2.5 * units_per_mm, max_escape_length: 4.5 * units_per_mm, ripup_allowed: true }
    }
}

/// What one pin's fanout came to: `AutorouteAttemptState`, as
/// `RoutingBoard.fanout` returns it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FanoutResult {
    Routed,
    /// The pin is on more than one layer, or of more than one net, or
    /// already reaches another layer.
    AlreadyConnected,
    /// Nothing of its net is left to connect.
    NoUnconnectedNets,
    NotRouted,
    InsertError,
    /// The net's class has no via to fan out with: skipped, not failed
    /// (`BatchFanout.fanoutPass`, "its net class has no vias defined").
    NoVias,
}

/// What one fanout pass did. FreeRouting logs it as "fanout pass: n,
/// routed: r, not routed: f, errors: e, extra vias: +v".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FanoutPassSummary {
    pub pass_no: i32,
    pub routed: usize,
    pub not_routed: usize,
    pub insert_errors: usize,
    pub already_connected: usize,
    pub extra_vias: usize,
}

/// Fan out one SMD pin: route from it, and what it already connects, to
/// the first via -- toward the nearest of its unconnected items first when
/// there are at most four, else toward all of them -- then pull the
/// changed area tight. Ripup is allowed at `ripup_costs` when it is not
/// negative. `RoutingBoard.fanout` (FreeRouting 2.5).
pub fn fanout_pin(rb: &mut RoutingBoard, pin: usize, ripup_costs: i32, settings: &FanoutSettings) -> FanoutResult {
    let item = rb.item(pin);
    if item.first_layer != item.last_layer || item.nets.len() != 1 {
        return FanoutResult::AlreadyConnected;
    }
    let (net, layer) = (item.nets[0], item.first_layer);
    let ItemKind::Pin { center, .. } = item.kind else { return FanoutResult::AlreadyConnected };
    let connected = rb.connected_set(pin, net);
    if connected.iter().any(|&c| rb.item(c).first_layer != layer || rb.item(c).last_layer != layer) {
        return FanoutResult::AlreadyConnected;
    }
    let unconnected = rb.unconnected_set(pin, net);
    if unconnected.is_empty() {
        return FanoutResult::NoUnconnectedNets;
    }
    // By the distance of each one's bounding box centre from the pin's
    // centre (a stable sort, as `List.sort`).
    let c = FloatPoint::from_int(center);
    let dist = |rb: &RoutingBoard, i: usize| {
        let b = rb.item_bounding_box(i);
        let (cx, cy) = ((b.ll.x as f64 + b.ur.x as f64) / 2.0, (b.ll.y as f64 + b.ur.y as f64) / 2.0);
        (cx - c.x) * (cx - c.x) + (cy - c.y) * (cy - c.y)
    };
    let mut sorted = unconnected.clone();
    sorted.sort_by(|&a, &b| dist(rb, a).total_cmp(&dist(rb, b)));
    // `new AutorouteControl(this, pinNetNo, routerSettings)`: the plain via
    // costs, 2.x's discount for a pure SMD net (`rebuildViaInfo`).
    let s = &rb.board.settings;
    let Some(mut ctrl) = Control::try_new(&rb.board, net, s.via_costs, s.trace_costs.clone()) else {
        return FanoutResult::NoVias;
    };
    if rb.smd_via_discount && rb.board.layer_count() > 1 && pure_smd_net(rb, net) {
        ctrl.min_normal_via_cost *= PURE_SMD_VIA_COST_FACTOR;
        ctrl.min_cheap_via_cost = 0.8 * ctrl.min_normal_via_cost;
    }
    ctrl.is_fanout = true;
    ctrl.fanout = Some(FanoutEscape { pin_center: center, pin_layer: layer, min_length: settings.min_escape_length, max_length: settings.max_escape_length });
    ctrl.remove_unconnected_vias = false;
    if ripup_costs >= 0 {
        ctrl.ripup_allowed = true;
        ctrl.ripup_costs = ripup_costs;
    }
    let route = |rb: &mut RoutingBoard, dest: &[usize]| {
        let mut out = Routed { result: RouteResult::NotRouted, ripped: Vec::new(), start: Vec::new(), dest: Vec::new(), located: None, tree: None };
        route_connection(rb, net, &ctrl, &connected, dest, &mut out);
        out.result
    };
    let result = if sorted.len() <= 4 {
        // The closest first; failing that, all of them at once.
        let first = route(rb, &sorted[..1]);
        if first != RouteResult::Routed && first != RouteResult::AlreadyConnected && sorted.len() > 1 {
            route(rb, &unconnected)
        } else {
            first
        }
    } else {
        // A large net (power, ground, a bus): all at once.
        route(rb, &unconnected)
    };
    match result {
        RouteResult::Routed => FanoutResult::Routed,
        RouteResult::AlreadyConnected => FanoutResult::AlreadyConnected,
        RouteResult::NotRouted => FanoutResult::NotRouted,
        RouteResult::InsertError => FanoutResult::InsertError,
    }
}

/// An SMD pin to fan out, with what orders it in its component.
struct FanoutPin {
    item: usize,
    distance_to_component_center: f64,
}

/// A component with SMD pins of a net, its pins in fanout order.
struct FanoutComponent {
    id: i32,
    pins: Vec<FanoutPin>,
}

/// The components with SMD pins on a net, by pin count descending then
/// component number, each one's pins outermost first (FreeRouting's
/// default `pin_sorting_order`, "outer_first": by distance from the
/// centre of gravity of the component's SMD pins, descending, ties by the
/// pin's index). `BatchFanout.Component` and its `Pin`; the pin's index
/// in its package is the order its pins came onto the board, by item
/// number.
fn sorted_components(rb: &RoutingBoard) -> Vec<FanoutComponent> {
    let mut by_component: HashMap<i32, Vec<usize>> = HashMap::new();
    for i in rb.items_in_order() {
        let it = rb.item(i);
        if matches!(it.kind, ItemKind::Pin { .. }) && it.first_layer == it.last_layer && !it.nets.is_empty() && it.component > 0 {
            by_component.entry(it.component).or_default().push(i);
        }
    }
    let mut components: Vec<FanoutComponent> = by_component
        .into_iter()
        .map(|(id, mut pins)| {
            pins.sort_by_key(|&p| rb.item(p).id);
            let centers: Vec<FloatPoint> = pins.iter().map(|&p| FloatPoint::from_int(rb.item(p).center().expect("a pin has a centre"))).collect();
            let n = centers.len() as f64;
            let g = FloatPoint { x: centers.iter().map(|c| c.x).sum::<f64>() / n, y: centers.iter().map(|c| c.y).sum::<f64>() / n };
            let mut pins: Vec<FanoutPin> = pins.iter().zip(&centers).map(|(&item, c)| FanoutPin { item, distance_to_component_center: c.distance(&g) }).collect();
            // Stable: equal distances keep the pins' index order.
            pins.sort_by(|a, b| b.distance_to_component_center.total_cmp(&a.distance_to_component_center));
            FanoutComponent { id, pins }
        })
        .collect();
    components.sort_by(|a, b| b.pins.len().cmp(&a.pins.len()).then(a.id.cmp(&b.id)));
    components
}

fn via_count(rb: &RoutingBoard) -> usize {
    rb.items_in_order().into_iter().filter(|&i| matches!(rb.item(i).kind, ItemKind::Via { .. })).count()
}

/// Fan out the board's SMD pins, pass after pass: `BatchFanout.fanoutBoard`
/// (FreeRouting 2.5). Each pass tries every pin of every component in
/// order, ripup costs the start costs times the pass; a pin that failed is
/// tried again only once its component has had another pin escape since.
/// The passes stop when one routes nothing, after `max_passes`, when the
/// routed count and the via count repeat three passes running, or when a
/// pass leaves the board as it found it. Pins of nets the autorouter
/// ignores (a staged run's nets outside the stage) are left alone; fixed
/// copper is never ripped, as in any pass.
pub fn fanout_board(rb: &mut RoutingBoard, settings: &FanoutSettings) -> Vec<FanoutPassSummary> {
    const STAGNATION_PASS_LIMIT: usize = 3;
    let components = sorted_components(rb);
    let pin_count: usize = components.iter().map(|c| c.pins.len()).sum();
    progress(|| format!("fanout: {pin_count} SMD pin(s) on {} component(s)", components.len()));
    let mut failed_generation: HashMap<usize, u32> = HashMap::new();
    let mut component_generation: HashMap<i32, u32> = HashMap::new();
    let mut summaries = Vec::new();
    let mut previous_state: Option<(usize, usize)> = None;
    let mut identical = 0;
    let mut last_hash = rb.routing_hash();
    for pass in 0..settings.max_passes {
        if rb.stop_requested() {
            break;
        }
        let ripup_costs = rb.board.settings.start_ripup_costs * (pass + 1);
        let ripup_costs = if settings.ripup_allowed { ripup_costs } else { -1 };
        let vias_before = via_count(rb);
        let mut summary = FanoutPassSummary { pass_no: pass + 1, routed: 0, not_routed: 0, insert_errors: 0, already_connected: 0, extra_vias: 0 };
        for component in &components {
            for pin in &component.pins {
                if rb.stop_requested() {
                    break;
                }
                if rb.has_ignored_nets(pin.item) {
                    continue;
                }
                let generation = component_generation.get(&component.id).copied().unwrap_or(0);
                if failed_generation.get(&pin.item).is_some_and(|&g| g == generation) {
                    continue;
                }
                rb.start_marking_changed_area();
                match fanout_pin(rb, pin.item, ripup_costs, settings) {
                    FanoutResult::Routed => {
                        summary.routed += 1;
                        *component_generation.entry(component.id).or_default() += 1;
                    }
                    FanoutResult::AlreadyConnected => summary.already_connected += 1,
                    FanoutResult::NotRouted => {
                        summary.not_routed += 1;
                        failed_generation.insert(pin.item, generation);
                    }
                    FanoutResult::InsertError => {
                        summary.insert_errors += 1;
                        failed_generation.insert(pin.item, generation);
                    }
                    FanoutResult::NoUnconnectedNets | FanoutResult::NoVias => {}
                }
            }
        }
        let vias = via_count(rb);
        summary.extra_vias = vias.saturating_sub(vias_before);
        progress(|| {
            format!("fanout pass: {}, routed: {}, not routed: {}, errors: {}, extra vias: +{}", summary.pass_no, summary.routed, summary.not_routed, summary.insert_errors, summary.extra_vias)
        });
        let routed = summary.routed;
        summaries.push(summary);
        if routed == 0 {
            break;
        }
        // Pins ripping each other's escapes alternate between two boards:
        // the outcome repeats while the hash does not.
        let state = (routed, vias);
        if previous_state == Some(state) {
            identical += 1;
            if identical >= STAGNATION_PASS_LIMIT {
                break;
            }
        } else {
            identical = 0;
            previous_state = Some(state);
        }
        let hash = rb.routing_hash();
        if hash == last_hash {
            break;
        }
        last_hash = hash;
    }
    summaries
}
