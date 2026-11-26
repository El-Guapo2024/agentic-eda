//! The annealer keeps a footprint's courtyard where KiCad has it (`FOOTPRINT::GetCourtyard`, `eda_model::footprint::placed_courtyard`): off the
//! origin for one whose origin is pin 1. `Connector_IDC:IDC-Header_2x20_P2.54mm_Vertical` (F.CrtYd x -4.68..6.22, y -5.6..53.86) is 10.9 x 59.46
//! mm; the box symmetric about its origin that holds it is 12.44 x 107.72, which fits none of the boards below -- only the real one does.

use eda_model::footprint::{placed_courtyard, Footprint, Pad, PadKind, PadShape};
use eda_model::ir::{Design, FootprintInstance, LabelSide, PlacementSection, Point, Provenance, Side};
use eda_model::units::{mm, Nm};
use eda_model::{CheckStatus, ConstraintModel, Net, Part, Pin, PinKind};
use eda_place::{place, place_partial, PlaceOptions};
use std::collections::BTreeSet;

fn idc_2x20() -> Footprint {
    let pad = |i: usize| Pad { number: (i + 1).to_string(), at: (mm(2.54 * (i % 2) as f64), mm(2.54 * (i / 2) as f64)), size: (mm(1.7), mm(1.7)), shape: PadShape::Circle, kind: PadKind::ThroughHole, drill: Some(mm(1.0)), drill_slot: None, rot: 0, roundrect_ratio: None, opposite_side: false, ext: Default::default() };
    let (x0, y0, x1, y1) = (mm(-4.68), mm(-5.6), mm(6.22), mm(53.86));
    Footprint { name: "Connector_IDC:IDC-Header_2x20_P2.54mm_Vertical".into(), pads: (0..40).map(pad).collect(), courtyard: Some((x1, y1)), courtyard_outlines: vec![vec![(x0, y0), (x1, y0), (x1, y1), (x0, y1)]], ..Default::default() }
}

fn part(reference: &str, package: Option<&str>, footprint: Option<&str>, npins: usize, edge: Option<bool>) -> Part {
    Part {
        reference: reference.into(),
        mpn: None,
        lcsc: None,
        value: None,
        package: package.map(Into::into),
        footprint: footprint.map(Into::into),
        pins: (1..=npins).map(|i| Pin { number: i.to_string(), name: None, kind: PinKind::Signal }).collect(),
        body_nm: None,
        symbol: None,
        datasheet: None,
        edge,
    }
}

/// The header and four resistors on its first pins.
fn model(edge: bool) -> ConstraintModel {
    let mut parts = vec![part("J1", None, Some("Connector_IDC:IDC-Header_2x20_P2.54mm_Vertical"), 40, Some(edge))];
    let mut nets = vec![];
    for i in 1..=4 {
        parts.push(part(&format!("R{i}"), Some("0603"), None, 2, None));
        nets.push(Net { name: format!("S{i}"), pins: vec![format!("R{i}.1"), format!("J1.{i}")] });
    }
    ConstraintModel { parts, nets, footprints: vec![idc_2x20()], ..Default::default() }
}

fn outline(w: f64, h: f64) -> Vec<Point> {
    vec![Point { x: Nm::ZERO, y: Nm::ZERO }, Point { x: mm(w), y: Nm::ZERO }, Point { x: mm(w), y: mm(h) }, Point { x: Nm::ZERO, y: mm(h) }]
}

fn design(footprints: Vec<FootprintInstance>, w: f64, h: f64) -> Design {
    Design {
        footprint_library: None,
        sheet_contents: None,
        bus_aliases: vec![],
        symbol_library: None,
        schema: eda_model::ir::SCHEMA_VERSION,
        provenance: Provenance { engine_version: "test".into(), intent_hash: "x".into(), seed: 0, stage_hashes: vec![] },
        schematic: None,
        nets: None,
        placement: Some(PlacementSection { outline: outline(w, h), footprints, modules: vec![] }),
        routing: None,
        drawings: None,
    }
}

fn within_outline_fails(d: &Design, m: &ConstraintModel) -> Vec<eda_model::CheckResult> {
    eda_gates::check_placement(d, m).into_iter().filter(|c| c.status == CheckStatus::Fail && (c.check == "placement_within_outline" || c.check == "placement_footprint")).collect()
}

fn inside(c: (Nm, Nm, Nm, Nm), w: f64, h: f64) -> bool {
    c.0 > Nm::ZERO && c.1 > Nm::ZERO && c.2 < mm(w) && c.3 < mm(h)
}

#[test]
fn the_annealer_places_an_off_centre_courtyard_where_only_the_real_box_fits() {
    // 75 x 75 mm: the header fits along any edge (59.46 mm), its symmetric box (107.72) on none
    for edge in [true, false] {
        let m = model(edge);
        let opts = PlaceOptions { outline: Some(outline(75.0, 75.0)), ..Default::default() };
        let out = place(&design(vec![], 75.0, 75.0), &m, &opts).unwrap_or_else(|e| panic!("edge connector {edge}: {e:#?}"));
        let fails = within_outline_fails(&out, &m);
        assert!(fails.is_empty(), "edge connector {edge}: {fails:#?}");
        let pl = out.placement.as_ref().unwrap();
        let j1 = pl.footprints.iter().find(|f| f.id == "J1").unwrap();
        let c = placed_courtyard(&m, &m.parts[0], j1).unwrap();
        assert!(inside(c, 75.0, 75.0), "edge connector {edge}: J1 at {j1:?} has its courtyard {c:?} off the board");
        // and the resistors keep clear of the real courtyard
        for r in pl.footprints.iter().filter(|f| f.id != "J1") {
            let cr = placed_courtyard(&m, m.part(&r.id).unwrap(), r).unwrap();
            assert!(cr.2 <= c.0 || cr.0 >= c.2 || cr.3 <= c.1 || cr.1 >= c.3, "{} {cr:?} overlaps J1's courtyard {c:?}", r.id);
        }
    }
}

#[test]
fn place_partial_places_an_off_centre_courtyard_on_the_back_and_keeps_clear_of_a_fixed_one() {
    // J1 on the back, movable; x mirrors there, so its courtyard is x -6.22..4.68 about the origin
    let m = model(true);
    let j1 = FootprintInstance { id: "J1".into(), at: Point { x: mm(30.0), y: mm(30.0) }, rot: 0, side: Side::Bottom, label: LabelSide::Above };
    let d = design(vec![j1], 70.0, 70.0);
    let movable: BTreeSet<String> = ["J1", "R1", "R2", "R3", "R4"].iter().map(|s| s.to_string()).collect();
    let placed = place_partial(&d, &m, &PlaceOptions::default(), &movable).unwrap_or_else(|e| panic!("{e:#?}"));
    let j1 = placed.iter().find(|f| f.id == "J1").unwrap();
    assert_eq!(j1.side, Side::Bottom);
    let c = placed_courtyard(&m, &m.parts[0], j1).unwrap();
    assert!(inside(c, 70.0, 70.0), "J1 at {j1:?} has its courtyard {c:?} off the board");

    // J1 stays where it is, turned a quarter: (x, y) -> (-y, x) makes its courtyard x -53.86..5.6, y -4.68..6.22 about
    // (60, 10), so x 6.14..65.6, y 5.32..16.22. The resistors keep clear of that, not of the symmetric box (which is off the board).
    let j1 = FootprintInstance { id: "J1".into(), at: Point { x: mm(60.0), y: mm(10.0) }, rot: 90_000, side: Side::Top, label: LabelSide::Above };
    let fixed = placed_courtyard(&m, &m.parts[0], &j1).unwrap();
    assert_eq!(fixed, (mm(6.14), mm(5.32), mm(65.6), mm(16.22)));
    let d = design(vec![j1], 70.0, 40.0);
    let movable: BTreeSet<String> = ["R1", "R2", "R3", "R4"].iter().map(|s| s.to_string()).collect();
    let placed = place_partial(&d, &m, &PlaceOptions::default(), &movable).unwrap_or_else(|e| panic!("{e:#?}"));
    for r in &placed {
        let cr = placed_courtyard(&m, m.part(&r.id).unwrap(), r).unwrap();
        assert!(inside(cr, 70.0, 40.0), "{} {cr:?}", r.id);
        assert!(cr.2 <= fixed.0 || cr.0 >= fixed.2 || cr.3 <= fixed.1 || cr.1 >= fixed.3, "{} {cr:?} overlaps J1's courtyard {fixed:?}", r.id);
    }
}
