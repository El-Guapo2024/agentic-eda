//! `CN_CONNECTIVITY_ALGO` (`pcbnew/connectivity/connectivity_algo.{h,cpp}`):
//! find every pair of touching items, then flood-fill same-net clusters.
//!
//! `Build`/`searchConnections`/`CN_VISITOR` become [`build_graph`]:
//! spatially index every item, then for each pair whose boxes and layer
//! spans overlap, test the geometry (see [`crate::geom::touches`]) and
//! record a symmetric edge. `SearchClusters` becomes [`search_clusters`].
//!
//! One deliberate simplification, not a shortcut: KiCad's `SearchClusters`
//! takes a `CLUSTER_SEARCH_MODE`. `CSM_PROPAGATE` (net inference, used by
//! `PropagateNets`) floods across *any* touching items regardless of net
//! and then votes on which net should win -- `CN_CLUSTER`'s origin-net/
//! rank/"conflicting" bookkeeping exists entirely for that mode. Ratsnest
//! uses `CSM_RATSNEST`, whose flood-fill already refuses to cross a net
//! boundary (`if (withinAnyNet && n->Net() != root->Net()) continue;` in
//! `connectivity_algo.cpp`), so every item in one of its clusters already
//! shares one net by construction -- the rank/conflict machinery can
//! never fire and is dead code for that mode. Since this crate has no use
//! for `CSM_PROPAGATE` (every item's net is already given -- see the
//! crate root docs), [`search_clusters`] only implements the
//! `CSM_RATSNEST` shape: a [`Cluster`] is simply "a same-net,
//! physically-connected group of items."

use std::collections::VecDeque;

use eda_model::ir::Design;
use eda_model::ConstraintModel;

use crate::geom;
use crate::grid::Grid;
use crate::items::{self, layers_overlap, CnItem};
use eda_drc::zone_copper::ZoneCopper;

pub struct ConnGraph {
    pub items: Vec<CnItem>,
}

/// Build every [`CnItem`] and connect every pair that physically touches --
/// `CN_CONNECTIVITY_ALGO::Build` + `searchConnections`. Unlike upstream we
/// have no incremental/dirty-item story (there is no live editing session
/// here): every item is (re)built and every candidate pair is (re)tested
/// on each call.
pub fn build_graph(design: &Design, model: &ConstraintModel, copper: &ZoneCopper) -> ConnGraph {
    let mut items = items::build_items(design, model, copper);
    if items.len() < 2 {
        return ConnGraph { items };
    }

    let boxes: Vec<_> = items.iter().map(|it| it.bbox).collect();
    let grid = Grid::build(&boxes);

    let mut edges: Vec<Vec<usize>> = vec![Vec::new(); items.len()];
    for i in 0..items.len() {
        for j in grid.query(items[i].bbox) {
            if j <= i {
                continue; // unordered pairs, each tested once
            }
            if !layers_overlap(&items[i], &items[j]) {
                continue;
            }
            // CN_VISITOR::operator(): two items that can't change net
            // (pads, zones) and disagree on net are never even
            // shape-tested -- KiCad's dead-short-avoidance early-out.
            // Items that *can* change net (tracks/vias) are still tested
            // against a different net's pad/zone: whether that overlap
            // should exist at all is a DRC (clearance/short) question,
            // out of scope here (see the crate root docs).
            if !items[i].can_change_net && !items[j].can_change_net && items[i].net != items[j].net {
                continue;
            }
            if touch(&items[i], &items[j]) {
                edges[i].push(j);
                edges[j].push(i);
            }
        }
    }

    // The pieces of one padstack pad are one pad: every piece touches every other (`CN_ITEM` of a pad spans its layers).
    let mut pieces: std::collections::BTreeMap<usize, Vec<usize>> = std::collections::BTreeMap::new();
    for (i, it) in items.iter().enumerate() {
        if let Some(group) = it.pad_piece_of {
            pieces.entry(group).or_default().push(i);
        }
    }
    for members in pieces.values() {
        for &a in members {
            for &b in members {
                if a != b && !edges[a].contains(&b) {
                    edges[a].push(b);
                }
            }
        }
    }

    for (it, mut e) in items.iter_mut().zip(edges) {
        e.sort_unstable();
        it.connected = e;
    }

    ConnGraph { items }
}

/// `CN_VISITOR::operator()`'s collision of two items. A zone and an item: the item's shape on the zone's layer, flashed (`checkZoneItemConnection`:
/// `GetEffectiveShape( layer, ALWAYS_FLASHED )`, a padstack via's circle of that layer's diameter, [`CnItem::flashed_shape_on`]). Two other items: on each
/// copper layer they share, the shapes they have there (`GetEffectiveShape( layer, flashing )`: a pad or via that removes its unused copper is its hole on a
/// layer it is `ConditionallyFlashed` on, a padstack via the circle of the layer's own diameter, [`CnItem::shape_on`]; UI-LEFT-3 P3-15); they touch when they
/// collide on one of those layers.
fn touch(a: &CnItem, b: &CnItem) -> bool {
    let zone = |i: &CnItem| matches!(i.shape, crate::items::ItemShape::Zone { .. });
    if zone(a) && !zone(b) {
        return geom::touches(&a.shape, &a.anchors, b.flashed_shape_on(a.layer_lo), &b.anchors);
    }
    if zone(b) && !zone(a) {
        return geom::touches(a.flashed_shape_on(b.layer_lo), &a.anchors, &b.shape, &b.anchors);
    }
    if (a.one_shape() && b.one_shape()) || zone(a) || zone(b) {
        return geom::touches(&a.shape, &a.anchors, &b.shape, &b.anchors);
    }
    let mut tried: Vec<(usize, usize)> = Vec::new();
    for layer in a.layer_lo.max(b.layer_lo)..=a.layer_hi.min(b.layer_hi) {
        let key = (a.shape_key(layer), b.shape_key(layer));
        if tried.contains(&key) {
            continue;
        }
        tried.push(key);
        if geom::touches(a.shape_on(layer), &a.anchors, b.shape_on(layer), &b.anchors) {
            return true;
        }
    }
    false
}

/// A same-net, physically-connected group of items -- see the module docs
/// for why this needs no origin-net/conflict bookkeeping the way
/// `CN_CLUSTER` does.
pub struct Cluster {
    pub net: String,
    /// Indices into the owning [`ConnGraph`]'s `items`.
    pub items: Vec<usize>,
}

/// `CN_CONNECTIVITY_ALGO::SearchClusters(CSM_RATSNEST)`: flood-fill
/// same-net connected components across every item with a net. Root
/// selection walks the item list in a fixed order (KiCad's own root
/// order is essentially pointer-address order -- arbitrary -- so a
/// deterministic index order is a strict improvement, not a deviation
/// that changes which clusters exist).
pub fn search_clusters(graph: &ConnGraph) -> Vec<Cluster> {
    let n = graph.items.len();
    let mut visited = vec![false; n];
    let mut clusters = Vec::new();

    for root in 0..n {
        if visited[root] || graph.items[root].net.is_empty() {
            continue;
        }
        let root_net = graph.items[root].net.clone();
        let mut members = Vec::new();
        let mut q = VecDeque::new();
        visited[root] = true;
        q.push_back(root);

        while let Some(cur) = q.pop_front() {
            members.push(cur);
            for &nb in &graph.items[cur].connected {
                if visited[nb] || graph.items[nb].net != root_net {
                    continue;
                }
                visited[nb] = true;
                q.push_back(nb);
            }
        }

        clusters.push(Cluster { net: root_net, items: members });
    }

    clusters.sort_by(|a, b| a.net.cmp(&b.net));
    clusters
}

#[cfg(test)]
mod tests {
    use eda_model::units::mm;
    use eda_model::units::Nm;
    use super::*;
    use crate::items::ItemRef;
    use crate::tests_support::{pad_center, two_pad_model};
    use eda_model::ir::Track;

    #[test]
    fn two_pads_with_no_copper_are_two_separate_clusters() {
        let (design, model) = two_pad_model();
        let graph = build_graph(&design, &model, &ZoneCopper::default());
        let clusters = search_clusters(&graph);
        assert_eq!(clusters.len(), 2);
        assert!(clusters.iter().all(|c| c.net == "N1"));
        assert!(clusters.iter().all(|c| c.items.len() == 1));
    }

    #[test]
    fn a_track_between_them_merges_into_one_cluster() {
        let (mut design, model) = two_pad_model();
        let (a, b) = (pad_center(&design, &model, "R1", "1"), pad_center(&design, &model, "R2", "1"));
        design.routing.as_mut().unwrap().tracks.push(Track { id: "t1".into(), net: "N1".into(), pins: vec![], layer: "F.Cu".into(), width: mm(0.2), pts: vec![a, b], arc_mid_offset: None });
        let graph = build_graph(&design, &model, &ZoneCopper::default());
        let clusters = search_clusters(&graph);
        assert_eq!(clusters.len(), 1);
        assert_eq!(clusters[0].items.len(), 3, "2 pads + 1 track segment");
    }

    /// A plated through-hole pad J1.1 on net N: a 1.6 mm circle at the front, a 3 mm square on the inner layers and a 2.4 x 1.0 mm oval at the back of a four-layer board.
    fn padstack_model(side: eda_model::ir::Side) -> (eda_model::ir::Design, eda_model::ConstraintModel) {
        use eda_model::padstack::{PadLayerShape, PadStack, PadStackMode};
        use eda_model::{BoardRules, Footprint, Net, Pad, PadKind, PadShape, Part, Pin, PinKind};
        let part = Part { reference: "J1".into(), mpn: None, lcsc: None, value: None, package: Some("TH1".into()), footprint: Some("TH1".into()), pins: vec![Pin { number: "1".into(), name: None, kind: PinKind::Passive }], body_nm: None, symbol: None, datasheet: None, edge: None };
        let mut pad = Pad { number: "1".into(), at: (Nm::ZERO, Nm::ZERO), size: (mm(1.6), mm(1.6)), shape: PadShape::Circle, kind: PadKind::ThroughHole, drill: Some(mm(0.8)), drill_slot: None, rot: 0, roundrect_ratio: None, opposite_side: false, ext: Default::default() };
        pad.ext.stack = PadStack { mode: PadStackMode::FrontInnerBack, inner: Some(PadLayerShape::plain(PadShape::Rect, (mm(3.0), mm(3.0)))), back: Some(PadLayerShape::plain(PadShape::Oval, (mm(2.4), mm(1.0)))), ..Default::default() };
        let model = eda_model::ConstraintModel {
            parts: vec![part],
            nets: vec![Net { name: "N".into(), pins: vec!["J1.1".into()] }],
            footprints: vec![Footprint { name: "TH1".into(), pads: vec![pad], courtyard: Some((mm(2.0), mm(2.0))), model: None, courtyard_outlines: vec![], models3d: vec![], art: Default::default(), library: None }],
            board: BoardRules { layers: vec!["F.Cu".into(), "In1.Cu".into(), "In2.Cu".into(), "B.Cu".into()], ..Default::default() },
            ..Default::default()
        };
        let (mut design, _) = two_pad_model();
        design.placement.as_mut().unwrap().footprints = vec![eda_model::ir::FootprintInstance { id: "J1".into(), at: eda_model::ir::Point { x: mm(10.0), y: mm(10.0) }, rot: 0, side, label: Default::default() }];
        (design, model)
    }

    /// The track on `layer` whose end is at (10 mm + dx, 10 mm), and what the pad's pieces and the track have to say about one another.
    fn track_touches_the_pad(layer: &str, dx: Nm, side: eda_model::ir::Side) -> (usize, bool) {
        let (mut design, model) = padstack_model(side);
        design.routing.as_mut().unwrap().tracks.push(Track { id: "t1".into(), net: "N".into(), pins: vec![], layer: layer.into(), width: mm(0.2), pts: vec![eda_model::ir::Point { x: mm(10.0) + dx, y: mm(10.0) }, eda_model::ir::Point { x: mm(10.0) + dx + mm(3.0), y: mm(10.0) }], arc_mid_offset: None });
        let graph = build_graph(&design, &model, &ZoneCopper::default());
        let pads: Vec<usize> = graph.items.iter().enumerate().filter(|(_, i)| matches!(i.item, ItemRef::Pad { .. })).map(|(i, _)| i).collect();
        let track = graph.items.iter().position(|i| matches!(i.item, ItemRef::TrackSeg { .. })).unwrap();
        (pads.len(), pads.iter().any(|p| graph.items[track].connected.contains(p)))
    }

    #[test]
    fn a_track_connects_to_a_padstack_pad_where_the_copper_of_its_layer_is() {
        use eda_model::ir::Side;
        // 1.2 mm from the centre: outside the 0.8 mm circle of the front, inside the 1.5 mm half side of the inner square, outside the oval's 1.2 mm half length by nothing.
        let (pieces, on_inner) = track_touches_the_pad("In1.Cu", mm(1.2), Side::Top);
        assert_eq!(pieces, 3, "an item for the front, one for the inner layers and one for the back");
        assert!(on_inner, "the inner square reaches the track's end");
        assert!(!track_touches_the_pad("F.Cu", mm(1.2), Side::Top).1, "the front circle does not");
        assert!(track_touches_the_pad("B.Cu", mm(1.15), Side::Top).1, "the back oval is 2.4 mm long: it reaches 1.15 mm");
        assert!(!track_touches_the_pad("B.Cu", mm(1.5), Side::Top).1, "a track end within its half width of the copper connects, farther does not");
        // A bottom-side footprint has the oval on the board's front.
        assert!(track_touches_the_pad("F.Cu", mm(1.15), Side::Bottom).1);
        assert!(!track_touches_the_pad("B.Cu", mm(1.15), Side::Bottom).1);
    }

    #[test]
    fn the_pieces_of_one_padstack_pad_are_one_pad_to_the_clusters() {
        let (mut design, model) = padstack_model(eda_model::ir::Side::Top);
        // A track on In1 ends in the inner square and a second one on B.Cu ends in the oval: the pad joins them.
        for (id, layer, x) in [("t1", "In1.Cu", mm(11.2)), ("t2", "B.Cu", mm(11.15))] {
            design.routing.as_mut().unwrap().tracks.push(Track { id: id.into(), net: "N".into(), pins: vec![], layer: layer.into(), width: mm(0.2), pts: vec![eda_model::ir::Point { x, y: mm(10.0) }, eda_model::ir::Point { x: x + mm(3.0), y: mm(10.0) }], arc_mid_offset: None });
        }
        let graph = build_graph(&design, &model, &ZoneCopper::default());
        let clusters = search_clusters(&graph);
        assert_eq!(clusters.len(), 1, "one pad, two tracks: one cluster");
    }

    /// A pad turned by other than a multiple of 90 degrees is not its bounding box: KiCad collides its true shape (`PAD::GetEffectiveShape`), and a
    /// via in a corner of the box but off the copper (as next to the 135-degree capacitors of `issue5093`) touches nothing.
    #[test]
    fn a_pad_turned_45_degrees_connects_where_its_copper_is_not_its_box() {
        use eda_model::ir::{Point, Via};
        use eda_model::{Footprint, Pad, PadKind, PadShape};
        let (mut design, mut model) = two_pad_model();
        let pad = Pad { number: "1".into(), at: (Nm::ZERO, Nm::ZERO), size: (mm(1.0), mm(0.4)), shape: PadShape::Rect, kind: PadKind::Smd, drill: None, drill_slot: None, rot: 0, roundrect_ratio: None, opposite_side: false, ext: Default::default() };
        model.footprints.push(Footprint { name: "SKEW".into(), pads: vec![pad], courtyard: None, model: None, courtyard_outlines: vec![], models3d: vec![], art: Default::default(), library: None });
        model.parts[0].footprint = Some("SKEW".into());
        model.parts[0].package = Some("SKEW".into());
        let fp = &mut design.placement.as_mut().unwrap().footprints[0];
        fp.rot = 45_000;
        let c = fp.at;
        // Along one diagonal is the pad's long axis (inside its copper), along the other 0.49 mm off it (outside the 0.2 mm half width); both in the box.
        let rt = design.routing.as_mut().unwrap();
        for (id, dx, dy) in [("v1", mm(0.35), mm(0.35)), ("v2", mm(0.35), mm(-0.35))] {
            rt.vias.push(Via { id: id.into(), net: "N1".into(), at: Point { x: c.x + dx, y: c.y + dy }, drill: mm(0.1), diameter: mm(0.2), from_layer: "F.Cu".into(), to_layer: "B.Cu".into() });
        }
        let graph = build_graph(&design, &model, &ZoneCopper::default());
        let pad_idx = graph.items.iter().position(|i| matches!(&i.item, ItemRef::Pad { reference, .. } if reference == "R1")).unwrap();
        let touching: Vec<&str> = graph.items[pad_idx].connected.iter().filter_map(|&j| match &graph.items[j].item {
            ItemRef::Via { via_id } => Some(via_id.as_str()),
            _ => None,
        }).collect();
        assert_eq!(touching.len(), 1, "one via is on the copper, the other off it: {touching:?}");
    }

    /// `CN_VISITOR::operator()`: on a layer where a via removes its unused copper (`ConditionallyFlashed`), it is `NEVER_FLASHED` and collides as its hole
    /// (`PCB_VIA::GetEffectiveShape`: a circle of the drill), so a track that reaches the ring the via would have there but not the hole does not touch it (`issue5830`).
    #[test]
    fn a_via_that_removes_its_unused_layers_touches_a_track_on_an_inner_layer_by_its_hole() {
        use eda_model::ir::{Point, Via};
        use eda_model::padstack::UnconnectedLayers;
        let (mut design, mut model) = two_pad_model();
        model.board.layers = vec!["F.Cu".into(), "In1.Cu".into(), "In2.Cu".into(), "B.Cu".into()];
        let at = Point { x: mm(10.0), y: mm(15.0) };
        let rt = design.routing.as_mut().unwrap();
        rt.vias.push(Via { id: "v1".into(), net: "N1".into(), at, drill: mm(0.4), diameter: mm(0.8), from_layer: "F.Cu".into(), to_layer: "B.Cu".into() });
        // In1: an end 0.3 mm from the centre, on the 0.4 mm ring but off the 0.2 mm hole (half width 0.05 mm). In2: an end 0.2 mm from it, at the hole.
        rt.tracks.push(Track { id: "t1".into(), net: "N1".into(), pins: vec![], layer: "In1.Cu".into(), width: mm(0.1), pts: vec![Point { x: at.x + mm(0.3), y: at.y }, Point { x: at.x + mm(3.0), y: at.y }], arc_mid_offset: None });
        rt.tracks.push(Track { id: "t2".into(), net: "N1".into(), pins: vec![], layer: "In2.Cu".into(), width: mm(0.1), pts: vec![Point { x: at.x - mm(0.2), y: at.y }, Point { x: at.x - mm(3.0), y: at.y }], arc_mid_offset: None });
        let touching = |design: &eda_model::ir::Design| -> Vec<String> {
            let graph = build_graph(design, &model, &ZoneCopper::default());
            let via = graph.items.iter().position(|i| matches!(i.item, ItemRef::Via { .. })).unwrap();
            graph.items[via].connected.iter().filter_map(|&j| match &graph.items[j].item {
                ItemRef::TrackSeg { track_id, .. } => Some(track_id.clone()),
                _ => None,
            }).collect()
        };
        assert_eq!(touching(&design), vec!["t1".to_string(), "t2".to_string()], "a via that keeps every layer is its whole ring on each");
        let mut extra = eda_model::via_extra::ViaExtra { id: "v1".into(), ..Default::default() };
        extra.set_unconnected_layers(UnconnectedLayers::RemoveExceptStartAndEnd);
        design.drawings.get_or_insert_with(Default::default).via_extras.push(extra);
        assert_eq!(touching(&design), vec!["t2".to_string()], "on the inner layers it is its hole");
    }

    #[test]
    fn different_nets_never_merge_even_when_pads_touch() {
        let (mut design, mut model) = two_pad_model();
        // Move R2 on top of R1 so their pads coincide; they must still be
        // two clusters because their nets differ.
        model.nets[0].pins = vec!["R1.1".into()];
        model.nets.push(eda_model::Net { name: "N2".into(), pins: vec!["R2.1".into()] });
        if let Some(pl) = design.placement.as_mut() {
            pl.footprints[1].at = pl.footprints[0].at;
        }
        let graph = build_graph(&design, &model, &ZoneCopper::default());
        let clusters = search_clusters(&graph);
        // Pads on different, fixed nets are never even shape-tested (see
        // `build_graph`), so no edge should have formed between them.
        let r1 = graph.items.iter().position(|i| matches!(&i.item, ItemRef::Pad{reference,number} if reference=="R1" && number=="1")).unwrap();
        let r2 = graph.items.iter().position(|i| matches!(&i.item, ItemRef::Pad{reference,number} if reference=="R2" && number=="1")).unwrap();
        assert!(!graph.items[r1].connected.contains(&r2));
        assert_eq!(clusters.len(), 2);
    }

    /// The fill of one zone: `ZoneCopper` with one fragment, `outline` in mm (below the two pads, which sit at y = 5 mm).
    fn bar_fill(copper: &mut ZoneCopper, id: &str, outline: &[(f64, f64)]) -> eda_model::ir::Zone {
        let chain = outline.iter().map(|&(x, y)| eda_clipper2::Point64 { x: mm(x).get(), y: mm(y).get(), z: 0 }).collect();
        copper.zones.insert((id.into(), "F.Cu".into()), eda_shape_poly_set::ShapePolySet::from_outline(chain));
        eda_model::ir::Zone { id: id.into(), net: "N1".into(), layer: "F.Cu".into(), outline: outline.iter().map(|&(x, y)| eda_model::ir::Point { x: mm(x), y: mm(y) }).collect(), ..Default::default() }
    }

    /// R5-Z1, `CN_VISITOR::checkZoneZoneConnection`: two same-net fills that cross as a "+" with no vertex of either inside the other are two clusters (kicad-cli:
    /// "Missing connection between items: Zone [GND] .. / Zone [GND] .."); shorten one bar so a vertex lies inside the other, and they are one.
    #[test]
    fn two_crossing_fills_without_a_vertex_inside_are_not_connected() {
        let clusters_of = |vertical: &[(f64, f64)]| {
            let (mut design, model) = two_pad_model();
            let mut copper = ZoneCopper::default();
            let zones = vec![bar_fill(&mut copper, "h", &[(0.0, 14.0), (10.0, 14.0), (10.0, 16.0), (0.0, 16.0)]), bar_fill(&mut copper, "v", vertical)];
            design.routing.as_mut().unwrap().zones = zones;
            let graph = build_graph(&design, &model, &copper);
            search_clusters(&graph).into_iter().filter(|c| c.items.iter().all(|&i| matches!(graph.items[i].item, ItemRef::ZoneOutline { .. }))).count()
        };
        assert_eq!(clusters_of(&[(4.0, 10.0), (6.0, 10.0), (6.0, 20.0), (4.0, 20.0)]), 2, "edges crossing join nothing");
        assert_eq!(clusters_of(&[(4.0, 10.0), (6.0, 10.0), (6.0, 15.0), (4.0, 15.0)]), 1, "a vertex inside the other fill joins them");
    }

    /// UI-LEFT-3 P3-15, `CN_VISITOR::operator()` and `checkZoneItemConnection` (`GetEffectiveShape( layer )`): a via whose padstack is front/inner/back is a
    /// circle of each layer's own diameter. A track on In1.Cu ending 0.5 mm from the centre of a via 0.6 mm wide on F.Cu and 1.2 mm wide inside touches it; the
    /// same track on F.Cu does not; and a zone fill on In1.Cu reaching 0.5 mm from it joins it.
    #[test]
    fn a_padstack_via_touches_by_each_layers_own_diameter() {
        use eda_model::via_extra::{ViaExtra, ViaPadstack};
        let graph_of = |layer: &str, with_stack: bool, fill: bool| {
            let (mut design, mut model) = two_pad_model();
            model.board.layers = vec!["F.Cu".into(), "In1.Cu".into(), "In2.Cu".into(), "B.Cu".into()];
            let at = eda_model::ir::Point { x: mm(10.0), y: mm(15.0) };
            let rt = design.routing.as_mut().unwrap();
            rt.vias.push(eda_model::ir::Via { id: "v1".into(), net: "N1".into(), at, drill: mm(0.3), diameter: mm(0.6), from_layer: "F.Cu".into(), to_layer: "B.Cu".into() });
            rt.tracks.push(Track { id: "t1".into(), net: "N1".into(), pins: vec![], layer: layer.into(), width: mm(0.2), pts: vec![eda_model::ir::Point { x: at.x + mm(0.5), y: at.y }, eda_model::ir::Point { x: at.x + mm(5.0), y: at.y }], arc_mid_offset: None });
            let mut copper = ZoneCopper::default();
            if fill {
                rt.tracks.clear();
                let ring = [(10.5, 14.0), (14.0, 14.0), (14.0, 16.0), (10.5, 16.0)];
                let chain = ring.iter().map(|&(x, y)| eda_clipper2::Point64 { x: mm(x).get(), y: mm(y).get(), z: 0 }).collect();
                copper.zones.insert(("z1".into(), "In1.Cu".into()), eda_shape_poly_set::ShapePolySet::from_outline(chain));
                rt.zones.push(eda_model::ir::Zone { id: "z1".into(), net: "N1".into(), layer: "In1.Cu".into(), outline: ring.iter().map(|&(x, y)| eda_model::ir::Point { x: mm(x), y: mm(y) }).collect(), ..Default::default() });
            }
            if with_stack {
                let mut extra = ViaExtra { id: "v1".into(), ..Default::default() };
                let stack = ViaPadstack { mode: eda_model::padstack::PadStackMode::FrontInnerBack, sizes: [("Inner".to_string(), mm(1.2)), ("B.Cu".to_string(), mm(0.6))].into_iter().collect() };
                extra.set_padstack(Some(&stack), mm(0.6), &model.board.layers);
                design.drawings = Some(eda_model::ir::DrawingsSection { via_extras: vec![extra], ..Default::default() });
            }
            let graph = build_graph(&design, &model, &copper);
            let via = graph.items.iter().position(|i| matches!(&i.item, ItemRef::Via { via_id } if via_id == "v1")).unwrap();
            !graph.items[via].connected.is_empty()
        };
        assert!(graph_of("In1.Cu", true, false), "the inner ring is 1.2 mm wide: the track touches it");
        assert!(!graph_of("F.Cu", true, false), "the front ring is 0.6 mm wide: the track is clear of it");
        assert!(!graph_of("In1.Cu", false, false), "a normal via is 0.6 mm wide on every layer");
        assert!(graph_of("", true, true), "the inner fill reaches the 1.2 mm ring");
        assert!(!graph_of("", false, true), "but not a 0.6 mm one");
    }
}
