//! The router keeps the clearances the board's rules give (round 2, R-1: `PNS_PCBNEW_RULE_RESOLVER::Clearance` asks the DRC engine, so a pad's
//! local clearance, a custom rule and a net tie count) and keeps out of keepout rule areas (R-2: `syncZone`, `IsKeepout`). Each case routes in
//! Walk around mode as the studio does (`Router`), checks the committed copper here, and -- under `EDA_SLOW_TESTS=1` -- has kicad-cli's DRC of
//! the board with the route on it judge it (`eda_kicad_engine::drc`, the derived `.kicad_pcb`, `.kicad_pro` and `.kicad_dru`): no
//! `clearance` or `items_not_allowed` violation of the new track.

use eda_drc::kimath::Shape;
use eda_model::footprint::{Footprint, Pad, PadKind, PadShape};
use eda_model::ir::{Design, DrawingsSection, FootprintExtra, FootprintInstance, FootprintZoneOverrides, Nm, PadZoneOverride, PlacementSection, Point, Provenance, RoutingSection, Side, Zone};
use eda_model::units::mm;
use eda_model::{ConstraintModel, Net, Part, Pin, PinKind};
use eda_pns::router::{RouteCommit, Router};
use eda_pns::settings::Mode;

fn p(x: f64, y: f64) -> Point {
    Point { x: mm(x), y: mm(y) }
}

fn part(reference: &str, footprint: &str, pins: usize) -> Part {
    Part { reference: reference.into(), mpn: None, lcsc: None, value: None, package: None, footprint: Some(footprint.into()), pins: (1..=pins).map(|i| Pin { number: i.to_string(), name: None, kind: PinKind::Passive }).collect(), body_nm: None, symbol: None, datasheet: None, edge: None }
}

fn smd(number: &str, at: (Nm, Nm)) -> Pad {
    Pad { opposite_side: false, ext: Default::default(), number: number.into(), at, size: (mm(1.0), mm(1.0)), shape: PadShape::Rect, kind: PadKind::Smd, drill: None, drill_slot: None, rot: 0, roundrect_ratio: None }
}

fn footprint(name: &str, pads: Vec<Pad>) -> Footprint {
    Footprint { name: name.into(), pads, courtyard: None, model: None, courtyard_outlines: vec![], models3d: vec![], art: Default::default(), library: None }
}

/// A 30 x 20 mm board: `PAD1` footprints (one 1 mm square SMD pad) at `fps`, on the nets `nets` (`("SIG", ["R1.1", "R3.1"])`), and a two-pad
/// `TIE2` footprint (two 1 mm squares side by side, touching) when asked.
fn board(fps: &[(&str, &str, Point)], nets: &[(&str, &[&str])]) -> (Design, ConstraintModel) {
    let parts = fps.iter().map(|(r, f, _)| part(r, f, match *f { "TIE2" => 2, "MH3" => 0, _ => 1 })).collect();
    let th = Pad { opposite_side: false, ext: Default::default(), number: "1".into(), at: (Nm::ZERO, Nm::ZERO), size: (mm(1.6), mm(1.6)), shape: PadShape::Circle, kind: PadKind::ThroughHole, drill: Some(mm(0.8)), drill_slot: None, rot: 0, roundrect_ratio: None };
    let model = ConstraintModel {
        parts,
        nets: nets.iter().map(|(n, pins)| Net { name: n.to_string(), pins: pins.iter().map(|s| s.to_string()).collect() }).collect(),
        footprints: vec![
            footprint("PAD1", vec![smd("1", (Nm::ZERO, Nm::ZERO))]),
            footprint("TIE2", vec![smd("1", (Nm::ZERO, Nm::ZERO)), smd("2", (mm(1.0), Nm::ZERO))]),
            // a through-hole pad: 1.6 mm round, 0.8 mm hole
            footprint("TH1", vec![th]),
            // a 3 mm mounting hole: a non-plated pad of the hole's size
            footprint("MH3", vec![Pad { opposite_side: false, ext: Default::default(), number: String::new(), at: (Nm::ZERO, Nm::ZERO), size: (mm(3.0), mm(3.0)), shape: PadShape::Circle, kind: PadKind::NonPlatedHole, drill: Some(mm(3.0)), drill_slot: None, rot: 0, roundrect_ratio: None }]),
        ],
        ..Default::default()
    };
    let design = Design {
        footprint_library: None,
        sheet_contents: None,
        bus_aliases: vec![],
        symbol_library: None,
        schema: eda_model::ir::SCHEMA_VERSION,
        provenance: Provenance { engine_version: "t".into(), intent_hash: "x".into(), seed: 0, stage_hashes: vec![] },
        schematic: None,
        nets: None,
        placement: Some(PlacementSection { outline: vec![p(0.0, 0.0), p(30.0, 0.0), p(30.0, 20.0), p(0.0, 20.0)], footprints: fps.iter().map(|(r, _, at)| FootprintInstance { id: r.to_string(), at: *at, rot: 0, side: Side::Top, label: Default::default() }).collect(), modules: vec![] }),
        routing: Some(RoutingSection { tracks: vec![], vias: vec![], zones: vec![], track_width_presets: vec![], via_presets: vec![], diff_pair_presets: vec![], teardrop_settings: Default::default() }),
        drawings: Some(DrawingsSection::default()),
    };
    (design, model)
}

/// Route `from` -> `to` in Walk around mode, as the studio does, and commit.
fn route(design: &Design, model: &ConstraintModel, from: Point, to: Point) -> RouteCommit {
    route_on(design, model, from, to, "F.Cu")
}

/// [`route`] on `layer`.
fn route_on(design: &Design, model: &ConstraintModel, from: Point, to: Point, layer: &str) -> RouteCommit {
    let mut router = Router::new(design, model);
    router.settings.mode = Mode::Walkaround;
    router.start(from, layer, mm(0.2)).expect("starts on the pad");
    let pv = router.preview(to).expect("a session");
    assert!(!pv.colliding, "the route is clear: {:?}", pv.head.pts);
    router.finish(to).expect("commits")
}

fn apply(design: &Design, commit: &RouteCommit) -> Design {
    let mut d = design.clone();
    let rt = d.routing.as_mut().unwrap();
    rt.tracks.retain(|t| !commit.remove_track_ids.contains(&t.id));
    rt.tracks.extend(commit.tracks.iter().cloned());
    rt.vias.extend(commit.vias.iter().cloned());
    d.assign_missing_ids();
    d
}

/// The least gap from the committed tracks' copper to a 1 mm square pad at `c`.
fn gap_to_pad(commit: &RouteCommit, c: Point) -> f64 {
    let pad = Shape::Rect { x0: c.x - mm(0.5), y0: c.y - mm(0.5), x1: c.x + mm(0.5), y1: c.y + mm(0.5) };
    let pad = &pad;
    commit.tracks.iter().flat_map(|t| t.pts.windows(2).map(move |w| Shape::Stadium { a: w[0], b: w[1], r: t.width / 2 }.gap_to(pad))).fold(f64::MAX, f64::min)
}

/// kicad-cli's DRC of the board with the route on it, under `EDA_SLOW_TESTS=1`: the violations of `kinds`. `None` when the slow tier is off.
fn kicad_violations(design: &Design, model: &ConstraintModel, kinds: &[&str]) -> Option<Vec<String>> {
    if std::env::var_os("EDA_SLOW_TESTS").is_none() {
        eprintln!("EDA_SLOW_TESTS not set: kicad-cli's DRC is not asked");
        return None;
    }
    static RUN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let run = RUN.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let work = std::env::temp_dir().join(format!("pns-rules-kicad-{}-{run}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).unwrap();
    let report = eda_kicad_engine::drc(design, model, &work, false).unwrap_or_else(|e| panic!("kicad-cli DRC: {e:?}"));
    let _ = std::fs::remove_dir_all(&work);
    // the ratsnest's items (`unconnected_items`) are a list of their own in the report
    Some(report.violations.iter().chain(&report.unconnected_items).filter(|v| kinds.contains(&v.kind.as_str()) && !v.excluded).map(|v| format!("{}: {}", v.kind, v.description)).collect())
}

/// R-1: a 0.6 mm clearance on pad R2.1 (`PAD::GetLocalClearance`, "Local override on %s"), where the net class asks 0.2 mm. The straight way from
/// R1.1 to R3.1 passes 0.4 mm from R2.1's copper: the router goes round it at 0.6 mm, and kicad-cli finds no clearance violation.
#[test]
fn a_pad_local_clearance_holds_a_route_off() {
    let (r1, r2, r3) = (p(5.0, 10.0), p(15.0, 11.0), p(25.0, 10.0));
    let (mut design, model) = board(&[("R1", "PAD1", r1), ("R2", "PAD1", r2), ("R3", "PAD1", r3)], &[("SIG", &["R1.1", "R3.1"]), ("GND", &["R2.1"])]);
    design.drawings.as_mut().unwrap().zone_overrides.push(FootprintZoneOverrides { id: "R2".into(), footprint: None, pads: vec![PadZoneOverride { number: "1".into(), clearance: Some(mm(0.6)), ..Default::default() }] });
    let commit = route(&design, &model, r1, r3);
    let gap = gap_to_pad(&commit, r2);
    assert!(gap >= 599_500.0, "the track keeps {gap} nm from R2.1; its local clearance is 0.6 mm: {:?}", commit.tracks);
    // the net class alone would have let it run straight
    let (plain, plain_model) = board(&[("R1", "PAD1", r1), ("R2", "PAD1", r2), ("R3", "PAD1", r3)], &[("SIG", &["R1.1", "R3.1"]), ("GND", &["R2.1"])]);
    let class_only = route(&plain, &plain_model, r1, r3);
    assert!(gap_to_pad(&class_only, r2) < 599_500.0);
    if let Some(found) = kicad_violations(&apply(&design, &commit), &model, &["clearance"]) {
        assert!(found.is_empty(), "{found:#?}");
        // and kicad-cli does see the pad's clearance: the route the net class alone gives is a violation on this board
        assert!(!kicad_violations(&apply(&design, &class_only), &model, &["clearance"]).unwrap().is_empty());
    }
}

/// R-1: the same, from a footprint's own clearance (`FOOTPRINT::GetLocalClearance`, which a pad without one inherits).
#[test]
fn a_footprint_clearance_holds_a_route_off() {
    let (r1, r2, r3) = (p(5.0, 10.0), p(15.0, 11.0), p(25.0, 10.0));
    let (mut design, model) = board(&[("R1", "PAD1", r1), ("R2", "PAD1", r2), ("R3", "PAD1", r3)], &[("SIG", &["R1.1", "R3.1"]), ("GND", &["R2.1"])]);
    design.drawings.as_mut().unwrap().zone_overrides.push(FootprintZoneOverrides { id: "R2".into(), footprint: Some(eda_model::ir::FootprintZoneFacts { zone_connection: None, clearance: Some(mm(0.6)) }), pads: vec![] });
    let commit = route(&design, &model, r1, r3);
    let gap = gap_to_pad(&commit, r2);
    assert!(gap >= 599_500.0, "{gap}: {:?}", commit.tracks);
    if let Some(found) = kicad_violations(&apply(&design, &commit), &model, &["clearance"]) {
        assert!(found.is_empty(), "{found:#?}");
        let (plain, plain_model) = board(&[("R1", "PAD1", r1), ("R2", "PAD1", r2), ("R3", "PAD1", r3)], &[("SIG", &["R1.1", "R3.1"]), ("GND", &["R2.1"])]);
        let class_only = route(&plain, &plain_model, r1, r3);
        assert!(!kicad_violations(&apply(&design, &class_only), &model, &["clearance"]).unwrap().is_empty(), "kicad-cli sees the footprint's clearance");
    }
}

/// R-1: a custom rule (`.kicad_dru`): `(rule hv (constraint clearance (min 1mm)) (condition "A.NetName == 'HV'"))`. R2.1 is on HV; the
/// route keeps 1 mm from it, and kicad-cli, which reads the same rules, finds nothing.
#[test]
fn a_custom_rule_holds_a_route_off() {
    let (r1, r2, r3) = (p(5.0, 10.0), p(15.0, 11.2), p(25.0, 10.0));
    let (design, mut model) = board(&[("R1", "PAD1", r1), ("R2", "PAD1", r2), ("R3", "PAD1", r3)], &[("SIG", &["R1.1", "R3.1"]), ("HV", &["R2.1"])]);
    model.board.custom_rules_text = Some("(version 1)\n(rule hv\n  (constraint clearance (min 1mm))\n  (condition \"A.NetName == 'HV'\"))\n".into());
    let commit = route(&design, &model, r1, r3);
    let gap = gap_to_pad(&commit, r2);
    assert!(gap >= 999_500.0, "{gap}: {:?}", commit.tracks);
    if let Some(found) = kicad_violations(&apply(&design, &commit), &model, &["clearance"]) {
        assert!(found.is_empty(), "{found:#?}");
        let (_, plain_model) = board(&[("R1", "PAD1", r1), ("R2", "PAD1", r2), ("R3", "PAD1", r3)], &[("SIG", &["R1.1", "R3.1"]), ("HV", &["R2.1"])]);
        let class_only = route(&design, &plain_model, r1, r3);
        assert!(gap_to_pad(&class_only, r2) < 999_500.0);
        assert!(!kicad_violations(&apply(&design, &class_only), &model, &["clearance"]).unwrap().is_empty(), "kicad-cli reads the rule");
    }
}

/// R5-D1: a custom rule keyed on the footprint's sheet, or on a component class the project's assignment rule gives it for a field of it
/// (`memberOfSheet`, `hasComponentClass`; the rule `FOOTPRINT_FIELD Voltage = 400V` is `A.getField('Voltage') == '400V'` on the footprint). R2 is on
/// sheet `/HV/` with the field `Voltage=400V` (its symbol's, as Update PCB from Schematic gives them: the derived board writes `(sheetname "/HV/")` and
/// the field, and the project the assignment rule), and its pad on GND. Each rule asks 1 mm: the route keeps 1 mm from R2.1, and kicad-cli finds
/// nothing; the route the net class alone gives is what kicad-cli flags. (`getField` itself answers only for a footprint, `getFieldFunc`: a pad's is
/// empty, so a clearance rule on it does not reach a pad.)
#[test]
fn a_rule_on_the_sheet_or_a_component_class_holds_a_route_off() {
    let (r1, r2, r3) = (p(5.0, 10.0), p(15.0, 11.2), p(25.0, 10.0));
    let nets: &[(&str, &[&str])] = &[("SIG", &["R1.1", "R3.1"]), ("GND", &["R2.1"])];
    for condition in ["A.memberOfSheet('/HV/')", "A.hasComponentClass('HV')"] {
        let (design, mut model) = board(&[("R1", "PAD1", r1), ("R2", "PAD1", r2), ("R3", "PAD1", r3)], nets);
        model.symbol_links.insert("R2".into(), eda_model::SymbolLink { path: "/00000000-0000-0000-0000-0000000000a1/00000000-0000-0000-0000-0000000000a2".into(), sheetname: "/HV/".into(), sheetfile: "hv.kicad_sch".into(), fields: vec![("Voltage".into(), "400V".into())], ..Default::default() });
        model.board.component_classes.assignments.push(eda_model::component_classes::ClassAssignment {
            class: "HV".into(),
            all: true,
            conditions: vec![eda_model::component_classes::ClassCondition { kind: eda_model::component_classes::ConditionKind::FootprintField, primary: "Voltage".into(), secondary: "400V".into() }],
        });
        let plain_model = model.clone();
        model.board.custom_rules_text = Some(format!("(version 1)\n(rule hv\n  (constraint clearance (min 1mm))\n  (condition \"{condition}\"))\n"));
        let commit = route(&design, &model, r1, r3);
        let gap = gap_to_pad(&commit, r2);
        assert!(gap >= 999_500.0, "{condition}: {gap}: {:?}", commit.tracks);
        let class_only = route(&design, &plain_model, r1, r3);
        assert!(gap_to_pad(&class_only, r2) < 999_500.0, "{condition}");
        if let Some(found) = kicad_violations(&apply(&design, &commit), &model, &["clearance"]) {
            assert!(found.is_empty(), "{condition}: {found:#?}");
            assert!(!kicad_violations(&apply(&design, &class_only), &model, &["clearance"]).unwrap().is_empty(), "{condition}: kicad-cli reads the rule");
        }
    }
}

/// R6-D1: a rule on `A.Orientation` (the pad's, `PAD::GetOrientationDegrees`) or on a component class with a Rotation condition (`getRotationExpr`:
/// `( A.Orientation == 90 deg )` on the footprint, `FOOTPRINT::GetOrientationDegrees`) reads KiCad's angle, counter-clockwise. R2 at the model's 270
/// (clockwise) is KiCad's `(at x y 90)`: the rule holds the route 1 mm off it, and kicad-cli, which reads the derived file, finds nothing (and flags the
/// route the net class alone gives). R2 at the model's 90 is KiCad's -90 (its pad at 270): no rule, the route runs straight, and kicad-cli agrees.
#[test]
fn a_rule_on_the_orientation_reads_kicads_angle() {
    let (r1, r2, r3) = (p(5.0, 10.0), p(15.0, 11.2), p(25.0, 10.0));
    let nets: &[(&str, &[&str])] = &[("SIG", &["R1.1", "R3.1"]), ("GND", &["R2.1"])];
    for condition in ["A.Type == 'Pad' && A.Orientation == 90 deg", "A.hasComponentClass('TURNED')"] {
        for (rot, applies) in [(270_000, true), (90_000, false)] {
            let (mut design, mut model) = board(&[("R1", "PAD1", r1), ("R2", "PAD1", r2), ("R3", "PAD1", r3)], nets);
            design.placement.as_mut().unwrap().footprints[1].rot = rot;
            model.board.component_classes.assignments.push(eda_model::component_classes::ClassAssignment {
                class: "TURNED".into(),
                all: true,
                conditions: vec![eda_model::component_classes::ClassCondition { kind: eda_model::component_classes::ConditionKind::Rotation, primary: "90".into(), secondary: String::new() }],
            });
            let plain_model = model.clone();
            model.board.custom_rules_text = Some(format!("(version 1)\n(rule turned\n  (constraint clearance (min 1mm))\n  (condition \"{condition}\"))\n"));
            let commit = route(&design, &model, r1, r3);
            let gap = gap_to_pad(&commit, r2);
            assert_eq!(gap >= 999_500.0, applies, "{condition} at {rot}: {gap}: {:?}", commit.tracks);
            if let Some(found) = kicad_violations(&apply(&design, &commit), &model, &["clearance"]) {
                assert!(found.is_empty(), "{condition} at {rot}: {found:#?}");
                if applies {
                    let class_only = route(&design, &plain_model, r1, r3);
                    assert!(!kicad_violations(&apply(&design, &class_only), &model, &["clearance"]).unwrap().is_empty(), "{condition}: kicad-cli reads the rule");
                }
            }
        }
    }
}

/// The least gap from the committed tracks' copper to the polygon `pts` (its inside counts as 0).
fn gap_to_box(commit: &RouteCommit, pts: &[Point]) -> f64 {
    let area = Shape::Polygon { pts: pts.to_vec() };
    commit.tracks.iter().flat_map(|t| t.pts.windows(2).map(|w| Shape::Stadium { a: w[0], b: w[1], r: t.width / 2 }.gap_to(&area)).collect::<Vec<_>>()).fold(f64::MAX, f64::min)
}

/// R5-D2 (`syncBarcode`: `solid->SetParent( aBarcode )`, so `A.Type` is "Barcode"; `DRC_ENGINE::loadImplicitRules`' "barcode visual separation default",
/// a 1 mm `physical_clearance` on `A.Type == 'Barcode'`): a 4 mm QR code on F.Cu 0.5 mm below the straight way from R1.1 to R3.1. The route keeps 1 mm
/// (less the epsilon) from it, and kicad-cli finds nothing; a straight track there is what kicad-cli flags.
#[test]
fn a_copper_barcode_keeps_its_1mm_physical_clearance() {
    let (r1, r3) = (p(5.0, 10.0), p(25.0, 10.0));
    let (mut design, model) = board(&[("R1", "PAD1", r1), ("R3", "PAD1", r3)], &[("SIG", &["R1.1", "R3.1"])]);
    let barcode = eda_model::barcode::Barcode {
        id: "bc1".into(),
        at: p(15.0, 12.6),
        angle: 0,
        layer: "F.Cu".into(),
        width_nm: mm(4.0),
        height_nm: mm(4.0),
        text: "R5-D2".into(),
        text_height_nm: mm(1.0),
        kind: Default::default(),
        ecc: Default::default(),
        show_text: false,
        knockout: false,
        margin_x_nm: Nm::ZERO,
        margin_y_nm: Nm::ZERO,
    };
    design.drawings.as_mut().unwrap().barcodes.push(barcode);
    let hull = [p(13.0, 10.6), p(17.0, 10.6), p(17.0, 14.6), p(13.0, 14.6)];
    let commit = route(&design, &model, r1, r3);
    let gap = gap_to_box(&commit, &hull);
    assert!(gap >= 999_000.0, "the track keeps {gap} nm from the barcode: {:?}", commit.tracks);
    let straight = RouteCommit { tracks: vec![eda_model::ir::Track { id: String::new(), net: "SIG".into(), pins: vec![], layer: "F.Cu".into(), width: mm(0.2), pts: vec![r1, r3], arc_mid_offset: None }], ..commit.clone() };
    let kinds = ["clearance", "physical_clearance"];
    if let Some(found) = kicad_violations(&apply(&design, &commit), &model, &kinds) {
        assert!(found.is_empty(), "{found:#?}");
        assert!(!kicad_violations(&apply(&design, &straight), &model, &kinds).unwrap().is_empty(), "kicad-cli holds a track 1 mm off a barcode");
    }
}

/// R5-D2 (`syncGraphicalItem` of a `PCB_TEXTBOX`: `solid->SetParent( aItem )`, so `A.Type` is "Text Box"): a custom rule `A.Type == 'Text Box'`
/// asking 1 mm keeps the route that far from a copper text box below the straight way, and kicad-cli finds nothing.
#[test]
fn a_rule_on_a_text_box_holds_a_route_off() {
    let (r1, r3) = (p(5.0, 10.0), p(25.0, 10.0));
    let (mut design, mut model) = board(&[("R1", "PAD1", r1), ("R3", "PAD1", r3)], &[("SIG", &["R1.1", "R3.1"])]);
    let tb = eda_model::pcb_items::TextBox::new("F.Cu", p(13.0, 10.6), p(17.0, 13.0), mm(1.0), mm(0.1));
    design.drawings.as_mut().unwrap().board_items.text_boxes.push(eda_model::pcb_items::TextBox { id: "tb1".into(), ..tb });
    model.board.custom_rules_text = Some("(version 1)\n(rule tb\n  (constraint clearance (min 1mm))\n  (condition \"A.Type == 'Text Box'\"))\n".into());
    let commit = route(&design, &model, r1, r3);
    // the border is a 0.1 mm stroke along the box's edge: its copper reaches 0.05 mm out
    let gap = gap_to_box(&commit, &[p(12.95, 10.55), p(17.05, 10.55), p(17.05, 13.05), p(12.95, 13.05)]);
    assert!(gap >= 999_000.0, "{gap}: {:?}", commit.tracks);
    if let Some(found) = kicad_violations(&apply(&design, &commit), &model, &["clearance"]) {
        assert!(found.is_empty(), "{found:#?}");
    }
}

/// R-1: a net tie. T1 is a `TIE2` net tie (`net_tie_pad_groups "1,2"`) whose pad 1 is on SIG and pad 2 on GND, the two touching at x = 15.5.
/// A SIG track that comes down to pad 1 next to the edge they share runs within 0.2 mm of pad 2, but every point of pad 2 it is near is on pad
/// 1 too (`IsNetTieExclusion`): KiCad's router lets it, and so does its DRC. Without the tie the track is held off pad 2. (The track runs 0.2 mm
/// left of the shared edge: its copper is 0.1 mm from pad 2, inside the 0.2 mm clearance, without touching it.)
#[test]
fn a_net_tie_lets_a_track_touch_the_other_pad() {
    let (t1, r1) = (p(15.0, 10.0), p(15.3, 4.0));
    let (mut design, model) = board(&[("T1", "TIE2", t1), ("R1", "PAD1", r1)], &[("SIG", &["T1.1", "R1.1"]), ("GND", &["T1.2"])]);
    design.drawings.as_mut().unwrap().footprint_extras.push(FootprintExtra { id: "T1".into(), net_tie_pad_groups: vec!["1,2".into()], ..Default::default() });
    // from R1 straight down to pad 1, 0.2 mm left of the pads' shared edge
    let to = p(15.3, 10.0);
    let tied = route(&design, &model, r1, to);
    let pad2 = p(16.0, 10.0);
    let gap = gap_to_pad(&tied, pad2);
    assert!(gap < 150_000.0, "the track runs {gap} nm from pad 2, inside the 0.2 mm clearance the tie waives: {:?}", tied.tracks);
    // the same footprint without the tie: pad 2 is an ordinary GND pad, and the route keeps the clearance from it
    let (plain, plain_model) = board(&[("T1", "TIE2", t1), ("R1", "PAD1", r1)], &[("SIG", &["T1.1", "R1.1"]), ("GND", &["T1.2"])]);
    let mut router = Router::new(&plain, &plain_model);
    router.settings.mode = Mode::Walkaround;
    router.start(r1, "F.Cu", mm(0.2)).unwrap();
    let pv = router.preview(to).unwrap();
    let held = RouteCommit { tracks: vec![eda_model::ir::Track { id: String::new(), net: "SIG".into(), pins: vec![], layer: "F.Cu".into(), width: mm(0.2), pts: pv.head.pts.clone(), arc_mid_offset: None }], ..Default::default() };
    assert!(pv.colliding || gap_to_pad(&held, pad2) >= 199_500.0, "without the tie pad 2 holds the track off: {:?}", pv.head.pts);
    if let Some(found) = kicad_violations(&apply(&design, &tied), &model, &["clearance", "shorting_items", "tracks_crossing"]) {
        assert!(found.is_empty(), "{found:#?}");
        // the same track on the board without the tie is a clearance violation to kicad-cli
        assert!(!kicad_violations(&apply(&plain, &tied), &plain_model, &["clearance"]).unwrap().is_empty());
    }
}

fn rule_area(id: &str, outline: Vec<Point>, tracks: bool, vias: bool) -> Zone {
    Zone { id: id.into(), net: String::new(), layer: "F.Cu".into(), outline, is_rule_area: true, keepout_tracks: tracks, keepout_vias: vias, ..Default::default() }
}

/// R-2: a rule area that keeps out tracks (`syncZone`'s triangles, `IsKeepout`'s exact boundary) across the straight way between two SIG pads:
/// the route goes round it, and kicad-cli finds no `items_not_allowed`. Without the area the route is straight.
#[test]
fn a_keepout_rule_area_blocks_tracks() {
    let (r1, r2) = (p(5.0, 10.0), p(25.0, 10.0));
    let (mut design, model) = board(&[("R1", "PAD1", r1), ("R2", "PAD1", r2)], &[("SIG", &["R1.1", "R2.1"])]);
    let area = vec![p(13.0, 7.0), p(17.0, 7.0), p(17.0, 13.0), p(13.0, 13.0)];
    design.routing.as_mut().unwrap().zones.push(rule_area("ko1", area.clone(), true, false));
    let commit = route(&design, &model, r1, r2);
    let keepout = Shape::Polygon { pts: area };
    for t in &commit.tracks {
        for w in t.pts.windows(2) {
            assert!(Shape::Stadium { a: w[0], b: w[1], r: t.width / 2 }.collides(&keepout, Nm::ZERO).is_none(), "{w:?} is in the keepout: {:?}", commit.tracks);
        }
    }
    let (open, open_model) = board(&[("R1", "PAD1", r1), ("R2", "PAD1", r2)], &[("SIG", &["R1.1", "R2.1"])]);
    let straight = route(&open, &open_model, r1, r2);
    assert!(straight.tracks.iter().all(|t| t.pts.iter().all(|q| q.y == mm(10.0))), "{:?}", straight.tracks);
    if let Some(found) = kicad_violations(&apply(&design, &commit), &model, &["items_not_allowed", "clearance"]) {
        assert!(found.is_empty(), "{found:#?}");
        // the straight route through the area is what kicad-cli would flag
        assert!(!kicad_violations(&apply(&design, &straight), &model, &["items_not_allowed"]).unwrap().is_empty());
    }
}

/// No committed track of `commit` crosses the polygon `area`.
fn assert_outside(commit: &RouteCommit, area: &[Point]) {
    let keepout = Shape::Polygon { pts: area.to_vec() };
    for t in &commit.tracks {
        for w in t.pts.windows(2) {
            assert!(Shape::Stadium { a: w[0], b: w[1], r: t.width / 2 }.collides(&keepout, Nm::ZERO).is_none(), "{w:?} is in the keepout: {:?}", commit.tracks);
        }
    }
}

/// R3-1 (`syncZone` adds the triangles on each copper layer of `GetLayerSet()`): a rule area on F.Cu and B.Cu keeps a route on B.Cu out as
/// well. Two through-hole pads, the area across the straight way between them, the route on B.Cu: it goes round, and kicad-cli finds no
/// `items_not_allowed`; the straight route through it on B.Cu is what kicad-cli flags.
#[test]
fn a_keepout_on_both_copper_layers_blocks_a_route_on_the_back() {
    let (r1, r2) = (p(5.0, 10.0), p(25.0, 10.0));
    let (mut design, model) = board(&[("J1", "TH1", r1), ("J2", "TH1", r2)], &[("SIG", &["J1.1", "J2.1"])]);
    let area = vec![p(13.0, 7.0), p(17.0, 7.0), p(17.0, 13.0), p(13.0, 13.0)];
    let mut zone = rule_area("ko3", area.clone(), true, false);
    zone.set_layer_set(&["F.Cu", "B.Cu"]);
    design.routing.as_mut().unwrap().zones.push(zone);
    let commit = route_on(&design, &model, r1, r2, "B.Cu");
    assert!(commit.tracks.iter().all(|t| t.layer == "B.Cu"), "{:?}", commit.tracks);
    assert_outside(&commit, &area);
    if let Some(found) = kicad_violations(&apply(&design, &commit), &model, &["items_not_allowed", "clearance"]) {
        assert!(found.is_empty(), "{found:#?}");
        let straight = RouteCommit { tracks: vec![eda_model::ir::Track { id: String::new(), net: "SIG".into(), pins: vec![], layer: "B.Cu".into(), width: mm(0.2), pts: vec![r1, r2], arc_mid_offset: None }], ..Default::default() };
        assert!(!kicad_violations(&apply(&design, &straight), &model, &["items_not_allowed"]).unwrap().is_empty(), "kicad-cli keeps B.Cu out too");
    }
}

/// R3-5 (`CacheTriangulation` of the outline with its holes): a 10 x 10 mm keepout of tracks with a 4 x 4 mm hole, two pads in the hole and one
/// outside it: the route between the two pads in the hole is straight, and kicad-cli finds nothing; a track from the pad outside it across the
/// area's body, outside the hole, is flagged. (The outside pad anchors that track's net, so `PropagateNets` cannot absorb it into the area.)
#[test]
fn a_route_may_cross_the_hole_of_a_keepout() {
    let (r1, r2, r3) = (p(13.0, 10.0), p(17.0, 10.0), p(13.0, 6.0));
    let (mut design, model) = board(&[("R1", "PAD1", r1), ("R2", "PAD1", r2), ("R3", "PAD1", r3)], &[("SIG", &["R1.1", "R2.1", "R3.1"])]);
    let mut zone = rule_area("ko4", vec![p(10.0, 5.0), p(20.0, 5.0), p(20.0, 15.0), p(10.0, 15.0)], true, false);
    zone.holes = vec![vec![p(12.0, 8.0), p(18.0, 8.0), p(18.0, 12.0), p(12.0, 12.0)]];
    design.routing.as_mut().unwrap().zones.push(zone);
    let commit = route(&design, &model, r1, r2);
    assert!(commit.tracks.iter().all(|t| t.pts.iter().all(|q| q.y == mm(10.0))), "straight across the hole: {:?}", commit.tracks);
    if let Some(found) = kicad_violations(&apply(&design, &commit), &model, &["items_not_allowed", "clearance"]) {
        assert!(found.is_empty(), "{found:#?}");
        // the hole is in the derived board: a track across the area's body, outside the hole, is flagged
        let body = RouteCommit { tracks: vec![eda_model::ir::Track { id: String::new(), net: "SIG".into(), pins: vec![], layer: "F.Cu".into(), width: mm(0.2), pts: vec![r3, p(17.0, 6.0)], arc_mid_offset: None }], ..Default::default() };
        assert!(!kicad_violations(&apply(&design, &body), &model, &["items_not_allowed"]).unwrap().is_empty());
    }
}

/// A filled copper polygon on F.Cu, `shape_id`, of the net `net` (none: no net).
fn copper_poly(design: &mut Design, id: &str, pts: Vec<Point>, net: Option<&str>) {
    let d = design.drawings.as_mut().unwrap();
    d.shapes.push(eda_model::ir::Shape::Polygon { id: id.into(), layer: "F.Cu".into(), stroke_width: Nm::ZERO, filled: true, pts });
    if let Some(n) = net {
        d.board_items.set_net(id, Some(n.to_string()));
    }
}

/// The least gap from the committed tracks' copper to the polygon `pts`.
fn gap_to_poly(commit: &RouteCommit, pts: &[Point]) -> f64 {
    let poly = Shape::Polygon { pts: pts.to_vec() };
    commit.tracks.iter().flat_map(|t| t.pts.windows(2).map(|w| Shape::Stadium { a: w[0], b: w[1], r: t.width / 2 }.gap_to(&poly)).collect::<Vec<_>>()).fold(f64::MAX, f64::min)
}

/// R3-2 (`SyncWorld` -> `syncGraphicalItem` for a `PCB_SHAPE` on copper): a filled copper polygon of no net across the straight way between two SIG
/// pads is an obstacle: the route goes round it at the clearance; a SIG track that comes 0.1 mm from the polygon's copper is what kicad-cli flags
/// (`clearance`). (A track run through the no-net polygon is no short: `PropagateNets` gives the polygon the track's net.)
#[test]
fn a_copper_polygon_is_an_obstacle() {
    let (r1, r2) = (p(5.0, 10.0), p(25.0, 10.0));
    let (mut design, model) = board(&[("R1", "PAD1", r1), ("R2", "PAD1", r2)], &[("SIG", &["R1.1", "R2.1"])]);
    let poly = vec![p(13.0, 8.0), p(17.0, 8.0), p(17.0, 12.0), p(13.0, 12.0)];
    copper_poly(&mut design, "shp_block", poly.clone(), None);
    let commit = route(&design, &model, r1, r2);
    let gap = gap_to_poly(&commit, &poly);
    assert!(gap >= 199_500.0, "the track keeps {gap} nm from the polygon: {:?}", commit.tracks);
    if let Some(found) = kicad_violations(&apply(&design, &commit), &model, &["clearance", "shorting_items", "tracks_crossing"]) {
        assert!(found.is_empty(), "{found:#?}");
        // from R1.1, a track whose upper edge runs 0.1 mm below the polygon's y = 8.0 mm edge
        let near = RouteCommit { tracks: vec![eda_model::ir::Track { id: String::new(), net: "SIG".into(), pins: vec![], layer: "F.Cu".into(), width: mm(0.2), pts: vec![r1, p(10.0, 7.8), p(20.0, 7.8)], arc_mid_offset: None }], ..Default::default() };
        assert!(!kicad_violations(&apply(&design, &near), &model, &["clearance"]).unwrap().is_empty(), "kicad-cli sees the polygon's clearance");
    }
}

/// R3-2: a copper polygon of the net GND (`SetNet( aItem->GetNet() )`). A SIG route keeps the clearance from it (kicad-cli: no `clearance`,
/// no `shorting_items`, no `tracks_crossing`), and a GND route from a GND pad may end on it (`SetAnchorPoints( GetConnectionPoints() )`: a filled
/// shape's centre). G1 sits below the polygon so that its route to the centre does not cross the SIG route, which goes above (the two are routed
/// independently); the straight SIG route through the polygon, with G1 anchoring the polygon's net, is the `shorting_items` kicad-cli reports.
#[test]
fn a_copper_shape_with_a_net_is_an_obstacle_to_other_nets_and_an_end_for_its_own() {
    let (r1, r2, g1) = (p(5.0, 10.0), p(25.0, 10.0), p(15.0, 17.0));
    let (mut design, model) = board(&[("R1", "PAD1", r1), ("R2", "PAD1", r2), ("G1", "PAD1", g1)], &[("SIG", &["R1.1", "R2.1"]), ("GND", &["G1.1"])]);
    let poly = vec![p(13.0, 8.0), p(17.0, 8.0), p(17.0, 12.0), p(13.0, 12.0)];
    copper_poly(&mut design, "shp_gnd", poly.clone(), Some("GND"));
    let commit = route(&design, &model, r1, r2);
    assert!(gap_to_poly(&commit, &poly) >= 199_500.0, "{:?}", commit.tracks);
    // the GND route ends on the polygon's centre, its anchor
    let centre = p(15.0, 10.0);
    let mut router = Router::new(&design, &model);
    router.settings.mode = Mode::Walkaround;
    router.start(g1, "F.Cu", mm(0.2)).unwrap();
    let pv = router.preview(centre).unwrap();
    assert!(!pv.colliding, "a GND route may run onto the GND polygon: {:?}", pv.head.pts);
    assert_eq!(pv.head.pts.last(), Some(&centre), "{:?}", pv.head.pts);
    let gnd = router.finish(centre).expect("the route ends on the polygon");
    if let Some(found) = kicad_violations(&apply(&apply(&design, &commit), &gnd), &model, &["clearance", "shorting_items", "tracks_crossing"]) {
        assert!(found.is_empty(), "{found:#?}");
        // the straight SIG route through the GND polygon is a short: the GND route's pad G1.1 anchors the polygon's net against it
        let straight = RouteCommit { tracks: vec![eda_model::ir::Track { id: String::new(), net: "SIG".into(), pins: vec![], layer: "F.Cu".into(), width: mm(0.2), pts: vec![r1, r2], arc_mid_offset: None }], ..Default::default() };
        assert!(!kicad_violations(&apply(&apply(&design, &straight), &gnd), &model, &["shorting_items"]).unwrap().is_empty(), "kicad-cli sees the SIG track short the GND polygon");
    }
}

/// R3-6 (`syncGraphicalItem`'s `Margin`, `isEdge`'s `IsOnLayer( Margin )`): a line on the Margin layer across the straight way between two SIG
/// pads is a board edge: the route goes round it at the copper-to-edge clearance, and kicad-cli (which tests Edge.Cuts and Margin alike,
/// `LSET( { Edge_Cuts, Margin } )`) finds no `copper_edge_clearance`; the straight route is what it flags.
#[test]
fn a_margin_line_holds_a_route_off_as_an_edge() {
    let (r1, r2) = (p(5.0, 10.0), p(25.0, 10.0));
    let (mut design, model) = board(&[("R1", "PAD1", r1), ("R2", "PAD1", r2)], &[("SIG", &["R1.1", "R2.1"])]);
    let (a, b) = (p(15.0, 8.0), p(15.0, 12.0));
    design.drawings.as_mut().unwrap().shapes.push(eda_model::ir::Shape::Segment { id: "shp_margin".into(), layer: "Margin".into(), stroke_width: mm(0.1), filled: false, start: a, end: b });
    let commit = route(&design, &model, r1, r2);
    let edge = eda_drc::constraints::edge_clearance_min(&model.board).as_f64();
    let line = Shape::Stadium { a, b, r: mm(0.05) };
    let gap = commit.tracks.iter().flat_map(|t| t.pts.windows(2).map(|w| Shape::Stadium { a: w[0], b: w[1], r: t.width / 2 }.gap_to(&line)).collect::<Vec<_>>()).fold(f64::MAX, f64::min);
    assert!(gap >= edge - 500.0, "the track keeps {gap} nm from the Margin line; the edge clearance is {edge}: {:?}", commit.tracks);
    if let Some(found) = kicad_violations(&apply(&design, &commit), &model, &["copper_edge_clearance"]) {
        assert!(found.is_empty(), "{found:#?}");
        let straight = RouteCommit { tracks: vec![eda_model::ir::Track { id: String::new(), net: "SIG".into(), pins: vec![], layer: "F.Cu".into(), width: mm(0.2), pts: vec![r1, r2], arc_mid_offset: None }], ..Default::default() };
        assert!(!kicad_violations(&apply(&design, &straight), &model, &["copper_edge_clearance"]).unwrap().is_empty(), "kicad-cli takes the Margin line for an edge");
    }
}

fn class(name: &str, nets: &[&str]) -> eda_model::NetClass {
    eda_model::NetClass { name: name.into(), nets: nets.iter().map(|n| n.to_string()).collect(), track_width: None, clearance: None, via_diameter: None, via_drill: None, microvia_diameter: None, microvia_drill: None, diff_pair_width: None, diff_pair_gap: None, diff_pair_via_gap: None, priority: 0 }
}

/// R3-3 (`ImportSizes`, `UseNetClassTrack()`: `QueryConstraint( CT_WIDTH, &dummyTrack, .. )`): a route that starts on a VBUS pad, VBUS in a
/// `Power` class of 0.5 mm (the Default class 0.25 mm), starts at 0.5 mm, and one on a Default net at 0.25 mm; a `.kicad_dru` rule's
/// `track_width (opt ..)` wins over the class, as in KiCad's rule order. Under `EDA_SLOW_TESTS=1`, with a rule that wants VBUS at least
/// 0.5 mm wide, kicad-cli finds no `track_width` in the route at the imported width, and finds one in the same route at the Default width.
#[test]
fn a_route_takes_the_start_nets_class_width() {
    let (r1, r2, r3, r4) = (p(5.0, 5.0), p(25.0, 5.0), p(5.0, 15.0), p(25.0, 15.0));
    let (design, mut model) = board(&[("R1", "PAD1", r1), ("R2", "PAD1", r2), ("R3", "PAD1", r3), ("R4", "PAD1", r4)], &[("VBUS", &["R1.1", "R2.1"]), ("SIG", &["R3.1", "R4.1"])]);
    model.board.track_width = mm(0.25);
    model.board.net_classes.push(eda_model::NetClass { track_width: Some(mm(0.5)), ..class("Power", &["VBUS"]) });
    let router = Router::new(&design, &model);
    let sizes = router.import_sizes(r1, "F.Cu").unwrap();
    assert_eq!(sizes.track_width, mm(0.5), "{sizes:?}");
    assert_eq!(sizes.width_source, "netclass 'Power'");
    assert_eq!(router.import_sizes(r3, "F.Cu").unwrap().track_width, mm(0.25), "a Default net");
    assert_eq!(router.import_sizes(p(15.0, 10.0), "F.Cu").unwrap().track_width, mm(0.25), "empty space: the current (Default) width");
    // a custom rule's opt
    let mut ruled = model.clone();
    ruled.board.custom_rules_text = Some("(version 1)\n(rule vbus_w\n  (condition \"A.NetName == 'VBUS'\")\n  (constraint track_width (min 0.3mm) (opt 0.6mm)))\n".into());
    let s = Router::new(&design, &ruled).import_sizes(r1, "F.Cu").unwrap();
    assert_eq!((s.track_width, s.width_source.as_str()), (mm(0.6), "vbus_w"));
    // the route at the imported width, and kicad-cli's judgement of it
    let mut router = Router::new(&design, &model);
    router.settings.mode = Mode::Walkaround;
    let w = router.import_sizes(r1, "F.Cu").unwrap().track_width;
    router.start(r1, "F.Cu", w).unwrap();
    assert_eq!(router.current_width(), Some(mm(0.5)));
    router.preview(r2).unwrap();
    let commit = router.finish(r2).unwrap();
    assert!(commit.tracks.iter().all(|t| t.width == mm(0.5)), "{:?}", commit.tracks);
    let mut judged = model.clone();
    judged.board.custom_rules_text = Some("(version 1)\n(rule vbus_min\n  (condition \"A.NetName == 'VBUS'\")\n  (constraint track_width (min 0.5mm)))\n".into());
    if let Some(found) = kicad_violations(&apply(&design, &commit), &judged, &["track_width"]) {
        assert!(found.is_empty(), "{found:#?}");
        let narrow = RouteCommit { tracks: commit.tracks.iter().map(|t| eda_model::ir::Track { width: mm(0.25), ..t.clone() }).collect(), ..Default::default() };
        assert!(!kicad_violations(&apply(&design, &narrow), &judged, &["track_width"]).unwrap().is_empty(), "the Default width is what kicad-cli flags");
    }
}

/// R6-R2 (`ImportSizes`: `std::max( bds.m_TrackMinWidth, GetCurrentTrackWidth() )`): a chosen 0.1 mm on a board whose minimum track width is
/// 0.2 mm routes at 0.2 mm, "board minimum track width", and so does a 0.1 mm chosen while routing (`Router::set_width`). Under `EDA_SLOW_TESTS=1`,
/// kicad-cli's DRC finds no `track_width` in the route, and finds one in the same route at the 0.1 mm the studio used to commit.
#[test]
fn a_chosen_width_below_the_board_minimum_routes_at_the_minimum() {
    let (r1, r2) = (p(5.0, 10.0), p(25.0, 10.0));
    let (design, mut model) = board(&[("R1", "PAD1", r1), ("R2", "PAD1", r2)], &[("SIG", &["R1.1", "R2.1"])]);
    model.board.track_width_min_nm = mm(0.2);
    assert_eq!(eda_pns::settings::chosen_track_width(&model.board, mm(0.1)), (mm(0.2), "board minimum track width".to_string()));
    assert_eq!(eda_pns::settings::chosen_track_width(&model.board, mm(0.2)), (mm(0.2), "user choice".to_string()));
    let mut router = Router::new(&design, &model);
    router.settings.mode = Mode::Walkaround;
    router.start(r1, "F.Cu", eda_pns::settings::chosen_track_width(&model.board, mm(0.1)).0).unwrap();
    assert_eq!(router.set_width(mm(0.1)), Some((mm(0.2), "board minimum track width".to_string())), "a width chosen while routing");
    router.preview(r2).unwrap();
    let commit = router.finish(r2).unwrap();
    assert!(!commit.tracks.is_empty() && commit.tracks.iter().all(|t| t.width == mm(0.2)), "{:?}", commit.tracks);
    if let Some(found) = kicad_violations(&apply(&design, &commit), &model, &["track_width"]) {
        assert!(found.is_empty(), "{found:#?}");
        let narrow = RouteCommit { tracks: commit.tracks.iter().map(|t| eda_model::ir::Track { width: mm(0.1), ..t.clone() }).collect(), ..Default::default() };
        assert!(!kicad_violations(&apply(&design, &narrow), &model, &["track_width"]).unwrap().is_empty(), "the chosen 0.1 mm is what kicad-cli flags");
    }
}

/// R6-R1 (`handleLayerSwitch`: with the net class's via sizes in use, `VIA_DIAMETER_CONSTRAINT` / `HOLE_SIZE_CONSTRAINT` of a dummy via of the
/// route's net): V while routing a `+5V` net of a `Power` class with a 0.8 / 0.4 mm via arms the class's via, not the board's 0.6 / 0.3 mm default
/// the studio used to send. Under `EDA_SLOW_TESTS=1`, with a rule that wants Power's vias at least 0.8 / 0.4 mm, kicad-cli finds no `via_diameter`
/// or `drill_out_of_range` in the route, and flags the same route with the default via.
#[test]
fn a_via_armed_while_routing_has_the_nets_class_size() {
    let (r1, r2, at) = (p(5.0, 10.0), p(25.0, 10.0), p(15.0, 10.0));
    let (design, mut model) = board(&[("R1", "PAD1", r1), ("R2", "TH1", r2)], &[("+5V", &["R1.1", "R2.1"])]);
    model.board.layers = vec!["F.Cu".into(), "B.Cu".into()];
    model.board.net_classes.push(eda_model::NetClass { via_diameter: Some(mm(0.8)), via_drill: Some(mm(0.4)), ..class("Power", &["+5V"]) });
    model.board.custom_rules_text = Some("(version 1)\n(rule power_via\n  (condition \"A.Type == 'Via' && A.NetClass == 'Power'\")\n  (constraint via_diameter (min 0.8mm))\n  (constraint hole_size (min 0.4mm)))\n".into());
    let mut router = Router::new(&design, &model);
    router.settings.mode = Mode::Walkaround;
    router.start(r1, "F.Cu", mm(0.25)).unwrap();
    router.preview(at).unwrap();
    let back = router.layer_index("B.Cu");
    let size = router.net_class_via_size(eda_model::via_extra::ViaKind::Through, None, back).unwrap();
    assert_eq!(size, (mm(0.8), mm(0.4)), "the class's via");
    router.toggle_via(true, size.0, size.1, back);
    router.fix(at).unwrap();
    router.preview(r2).unwrap();
    let commit = router.finish(r2).unwrap();
    assert_eq!(commit.vias.iter().map(|v| (v.diameter, v.drill)).collect::<Vec<_>>(), vec![(mm(0.8), mm(0.4))], "{commit:?}");
    if let Some(found) = kicad_violations(&apply(&design, &commit), &model, &["via_diameter", "drill_out_of_range"]) {
        assert!(found.is_empty(), "{found:#?}");
        let default_via = RouteCommit { vias: commit.vias.iter().map(|v| eda_model::ir::Via { diameter: mm(0.6), drill: mm(0.3), ..v.clone() }).collect(), ..commit.clone() };
        assert!(!kicad_violations(&apply(&design, &default_via), &model, &["via_diameter", "drill_out_of_range"]).unwrap().is_empty(), "the board's default via is what kicad-cli flags");
    }
}

/// R3-4 (`ImportSizes` for a pair, via and holes: `CT_WIDTH` of the track and its coupled one, `CT_DIFF_PAIR_GAP`, `CT_VIA_DIAMETER`,
/// `CT_VIA_HOLE`, `CT_HOLE_TO_HOLE`): a `.kicad_dru` rule for `/USB*` sets the pair's gap and width over the class's 0.25 mm gap, and a via
/// rule the via's size; the hole to hole is the rule's.
#[test]
fn a_custom_rule_sets_the_pairs_gap_and_width_and_the_via() {
    let (p1, n1) = (p(5.0, 10.0), p(5.0, 12.0));
    let (design, mut model) = board(&[("J1", "PAD1", p1), ("J2", "PAD1", n1)], &[("/USB_P", &["J1.1"]), ("/USB_N", &["J2.1"])]);
    model.board.net_classes.push(eda_model::NetClass { diff_pair_gap: Some(mm(0.25)), diff_pair_width: Some(mm(0.3)), ..class("usb", &["/USB_P", "/USB_N"]) });
    let plain = Router::new(&design, &model).import_sizes(p1, "F.Cu").unwrap();
    assert_eq!((plain.diff_pair_gap, plain.diff_pair_width), (mm(0.25), mm(0.3)), "the class's: {plain:?}");
    model.board.custom_rules_text = Some(
        "(version 1)\n(rule usb\n  (condition \"A.inDiffPair('/USB*')\")\n  (constraint diff_pair_gap (min 0.12mm) (opt 0.15mm))\n  (constraint track_width (opt 0.2mm)))\n(rule usb_via\n  (condition \"A.Type == 'Via' && A.NetName == '/USB_P'\")\n  (constraint via_diameter (opt 0.8mm))\n  (constraint hole_size (opt 0.4mm))\n  (constraint hole_to_hole (min 0.4mm)))\n"
            .into(),
    );
    let s = Router::new(&design, &model).import_sizes(p1, "F.Cu").unwrap();
    assert_eq!((s.diff_pair_gap, s.diff_pair_via_gap, s.diff_pair_width), (mm(0.15), mm(0.15), mm(0.2)), "{s:?}");
    assert_eq!((s.via_diameter, s.via_drill), (mm(0.8), mm(0.4)), "{s:?}");
    assert_eq!(s.hole_to_hole, mm(0.4), "{s:?}");
    // and the pair placer starts with them (`DpSizes::import`)
    let (node, _) = eda_pns::from_ir::build_node(&design, &model);
    let start = node.iter().find(|(_, it)| matches!(it, eda_pns::item::Item::Solid(s) if s.source == "J1.1")).map(|(_, it)| it.clone()).unwrap();
    let dp = eda_pns::dp_placer::DpSizes::import(&node, &model.board, &start, 0, "/USB_P", "/USB_N");
    assert_eq!((dp.gap, dp.width, dp.via_diameter, dp.hole_to_hole), (mm(0.15), mm(0.2), mm(0.8), mm(0.4)), "{dp:?}");
}

/// R3-4 against kicad-cli: a pair routed from the `/USB_P` / `/USB_N` pads with the sizes `ImportSizes` gives under a rule of `A.inDiffPair('/USB*')`
/// -- `track_width (min 0.3mm) (opt 0.3mm)`, `diff_pair_gap (min 0.3mm) (opt 0.35mm)` -- is 0.3 mm wide at a 0.35 mm gap, and kicad-cli finds no
/// `track_width`, `diff_pair_gap_out_of_range` or `clearance`; the same pair at the class's 0.2 mm width and 0.25 mm gap is what it flags
/// (`track_width`, and `diff_pair_gap_out_of_range` for the gap under the rule's 0.3 mm minimum).
#[test]
fn a_pair_routed_at_the_rules_sizes_passes_kicad_clis_checks() {
    let (p1, n1, p2, n2) = (p(5.0, 10.0), p(5.0, 11.6), p(25.0, 10.0), p(25.0, 11.6));
    let (design, mut model) = board(&[("J1", "PAD1", p1), ("J2", "PAD1", n1), ("J3", "PAD1", p2), ("J4", "PAD1", n2)], &[("/USB_P", &["J1.1", "J3.1"]), ("/USB_N", &["J2.1", "J4.1"])]);
    model.board.net_classes.push(eda_model::NetClass { diff_pair_gap: Some(mm(0.25)), diff_pair_width: Some(mm(0.2)), ..class("usb", &["/USB_P", "/USB_N"]) });
    model.board.custom_rules_text = Some("(version 1)\n(rule usb\n  (condition \"A.inDiffPair('/USB*')\")\n  (constraint track_width (min 0.3mm) (opt 0.3mm))\n  (constraint diff_pair_gap (min 0.3mm) (opt 0.35mm)))\n".into());
    let pair = |sizes: Option<(Nm, Nm)>| {
        let mut router = Router::new(&design, &model);
        router.settings.mode = Mode::Walkaround;
        router.start_diff_pair(p1, "F.Cu").expect("the pair starts");
        if let Some((w, g)) = sizes {
            router.set_diff_pair_sizes(Some(w), Some(g), Some(g));
        }
        let pv = router.diff_pair_preview(p2).expect("a preview");
        assert!(!pv.colliding, "{pv:?}");
        router.finish_diff_pair(p2).expect("commits")
    };
    let gap_of = |c: &RouteCommit| {
        let (tp, tn) = (c.tracks.iter().find(|t| t.net == "/USB_P").unwrap(), c.tracks.iter().find(|t| t.net == "/USB_N").unwrap());
        tp.pts.windows(2).flat_map(|a| tn.pts.windows(2).map(move |b| Shape::Stadium { a: a[0], b: a[1], r: tp.width / 2 }.gap_to(&Shape::Stadium { a: b[0], b: b[1], r: tn.width / 2 }))).fold(f64::MAX, f64::min)
    };
    let ruled = pair(None);
    assert!(ruled.tracks.iter().all(|t| t.width == mm(0.3)), "{:?}", ruled.tracks);
    assert!((gap_of(&ruled) - 350_000.0).abs() < 2_000.0, "the pair is at the rule's opt gap: {}: {:?}", gap_of(&ruled), ruled.tracks);
    if let Some(found) = kicad_violations(&apply(&design, &ruled), &model, &["track_width", "diff_pair_gap_out_of_range", "clearance"]) {
        assert!(found.is_empty(), "{found:#?}");
        let classed = pair(Some((mm(0.2), mm(0.25))));
        assert!((gap_of(&classed) - 250_000.0).abs() < 2_000.0);
        assert!(!kicad_violations(&apply(&design, &classed), &model, &["track_width"]).unwrap().is_empty(), "the class's width is under the rule's minimum");
        assert!(!kicad_violations(&apply(&design, &classed), &model, &["diff_pair_gap_out_of_range"]).unwrap().is_empty(), "the class's gap is under the rule's minimum");
    }
}

/// R7-R2 (`handleLayerSwitch`: `sizes.SetViaDiameter( bds.GetCurrentViaSize() )` unless the net class's vias are in use; `DIFF_PAIR_PLACER::makeVia`
/// takes `m_sizes.ViaDiameter()`): V while routing a pair with a 0.8 / 0.4 mm via chosen (a Pre-defined Sizes entry or a custom size) places two
/// 0.8 / 0.4 mm vias, not the class's. Under `EDA_SLOW_TESTS=1`, with a rule that wants the pair's vias at least 0.8 / 0.4 mm, kicad-cli finds no
/// `via_diameter` or `drill_out_of_range`, and flags the pair whose V sent no size (the class's 0.6 / 0.3 mm).
#[test]
fn a_pair_via_takes_the_chosen_via_size() {
    let (p1, n1, mid, end) = (p(5.0, 10.0), p(5.0, 11.6), p(15.0, 10.0), p(24.0, 10.0));
    let (design, mut model) = board(&[("J1", "PAD1", p1), ("J2", "PAD1", n1)], &[("/USB_P", &["J1.1"]), ("/USB_N", &["J2.1"])]);
    model.board.layers = vec!["F.Cu".into(), "B.Cu".into()];
    model.board.net_classes.push(eda_model::NetClass { diff_pair_gap: Some(mm(0.25)), diff_pair_width: Some(mm(0.2)), via_diameter: Some(mm(0.6)), via_drill: Some(mm(0.3)), ..class("usb", &["/USB_P", "/USB_N"]) });
    model.board.custom_rules_text = Some("(version 1)\n(rule pair_via\n  (condition \"A.Type == 'Via' && A.inDiffPair('/USB*')\")\n  (constraint via_diameter (min 0.8mm))\n  (constraint hole_size (min 0.4mm)))\n".into());
    let pair = |size: Option<(Nm, Nm)>| {
        let mut router = Router::new(&design, &model);
        router.settings.mode = Mode::Walkaround;
        router.start_diff_pair(p1, "F.Cu").expect("the pair starts");
        router.diff_pair_preview(mid).expect("a preview");
        let back = router.layer_index("B.Cu");
        router.toggle_diff_pair_via(true, size.map(|s| s.0), size.map(|s| s.1), back);
        let pv = router.diff_pair_preview(mid).expect("a preview");
        assert!(!pv.colliding, "{pv:?}");
        assert!(matches!(router.fix_diff_pair(mid), Some(eda_pns::line_placer::FixOutcome::Fixed { .. })));
        router.diff_pair_preview(end).expect("a preview on B.Cu");
        router.finish_diff_pair(end).expect("commits")
    };
    let chosen = pair(Some((mm(0.8), mm(0.4))));
    assert_eq!(chosen.vias.iter().map(|v| (v.diameter, v.drill)).collect::<Vec<_>>(), vec![(mm(0.8), mm(0.4)); 2], "{chosen:?}");
    let classed = pair(None);
    assert_eq!(classed.vias.iter().map(|v| (v.diameter, v.drill)).collect::<Vec<_>>(), vec![(mm(0.6), mm(0.3)); 2], "{classed:?}");
    if let Some(found) = kicad_violations(&apply(&design, &chosen), &model, &["via_diameter", "drill_out_of_range", "clearance", "hole_to_hole"]) {
        assert!(found.is_empty(), "{found:#?}");
        assert!(!kicad_violations(&apply(&design, &classed), &model, &["via_diameter", "drill_out_of_range"]).unwrap().is_empty(), "the class's via is what kicad-cli flags");
    }
}

/// R-2: a rule area that keeps out vias only: a track crosses it as if it were not there, but a via in it collides (`checkKeepout`:
/// `GetDoNotAllowVias() && aOther->Type() == PCB_VIA_T`), and one outside it does not.
#[test]
fn a_vias_only_keepout_lets_tracks_through_but_not_vias() {
    let (r1, r2) = (p(5.0, 10.0), p(25.0, 10.0));
    let (mut design, model) = board(&[("R1", "PAD1", r1), ("R2", "PAD1", r2)], &[("SIG", &["R1.1", "R2.1"])]);
    design.routing.as_mut().unwrap().zones.push(rule_area("ko2", vec![p(13.0, 7.0), p(17.0, 7.0), p(17.0, 13.0), p(13.0, 13.0)], false, true));
    let straight = route(&design, &model, r1, r2);
    assert!(straight.tracks.iter().all(|t| t.pts.iter().all(|q| q.y == mm(10.0))), "the track crosses the area: {:?}", straight.tracks);
    // a via at the end of a head that ends in the area, and one that ends before it
    let via_at = |to: Point| {
        let mut router = Router::new(&design, &model);
        router.settings.mode = Mode::MarkObstacles;
        router.start(r1, "F.Cu", mm(0.2)).unwrap();
        router.toggle_via(true, mm(0.6), mm(0.3), None);
        router.preview(to).unwrap().colliding
    };
    assert!(via_at(p(15.0, 10.0)), "a via in the area collides with it");
    assert!(!via_at(p(10.0, 10.0)), "one outside it does not");
    if let Some(found) = kicad_violations(&apply(&design, &straight), &model, &["items_not_allowed"]) {
        assert!(found.is_empty(), "{found:#?}");
        // a via there is what kicad-cli flags
        let mut with_via = apply(&design, &straight);
        with_via.routing.as_mut().unwrap().vias.push(eda_model::ir::Via { id: String::new(), net: "SIG".into(), at: p(15.0, 10.0), drill: mm(0.3), diameter: mm(0.6), from_layer: "F.Cu".into(), to_layer: "B.Cu".into() });
        with_via.assign_missing_ids();
        assert!(!kicad_violations(&with_via, &model, &["items_not_allowed"]).unwrap().is_empty());
    }
}

/// R-1, hole clearance (`CT_HOLE_CLEARANCE`, which `Clearance` asks of a hole and anything): a 3 mm mounting hole whose copper the net
/// class keeps 0.2 mm from, but whose hole the board keeps 0.25 mm from (`m_HoleClearance`, KiCad's default). The straight way passes
/// 0.22 mm from it: the router goes round at 0.25 mm, and kicad-cli finds no `hole_clearance`.
#[test]
fn a_hole_keeps_the_hole_clearance() {
    let (r1, mh, r3) = (p(5.0, 10.0), p(15.0, 11.82), p(25.0, 10.0));
    let (design, mut model) = board(&[("R1", "PAD1", r1), ("H1", "MH3", mh), ("R3", "PAD1", r3)], &[("SIG", &["R1.1", "R3.1"])]);
    assert_eq!(model.board.hole_clearance_nm, mm(0.25), "KiCad's default hole clearance");
    // the board's constraints written as they are (a board built from an intent writes its class clearance as the hole clearance instead)
    model.board.constraints_explicit = true;
    let commit = route(&design, &model, r1, r3);
    let hole = Shape::Circle { c: mh, r: mm(1.5) };
    let gap = commit.tracks.iter().flat_map(|t| t.pts.windows(2).map(|w| Shape::Stadium { a: w[0], b: w[1], r: t.width / 2 }.gap_to(&hole)).collect::<Vec<_>>()).fold(f64::MAX, f64::min);
    assert!(gap >= 249_500.0, "the track keeps {gap} nm from the hole: {:?}", commit.tracks);
    if let Some(found) = kicad_violations(&apply(&design, &commit), &model, &["hole_clearance", "clearance"]) {
        assert!(found.is_empty(), "{found:#?}");
        // the straight track kicad-cli flags
        let straight = RouteCommit { tracks: vec![eda_model::ir::Track { id: String::new(), net: "SIG".into(), pins: vec![], layer: "F.Cu".into(), width: mm(0.2), pts: vec![r1, r3], arc_mid_offset: None }], ..Default::default() };
        assert!(!kicad_violations(&apply(&design, &straight), &model, &["hole_clearance"]).unwrap().is_empty());
    }
}

/// R-1, hole to hole (`CT_HOLE_TO_HOLE`, whatever the nets: "Hole-to-hole collisions don't have anything to do with nets"): a via next to a via
/// of its own net collides when their holes are nearer than the board's 0.25 mm, and not when they are not; the same via in the same place
/// is its own copy, not a collision (`shouldWeConsiderHoleCollisions`).
#[test]
fn a_via_keeps_the_hole_to_hole_distance_from_a_via_of_its_own_net() {
    let (mut design, model) = board(&[], &[("SIG", &[])]);
    design.routing.as_mut().unwrap().vias.push(eda_model::ir::Via { id: "v1".into(), net: "SIG".into(), at: p(10.0, 10.0), drill: mm(0.3), diameter: mm(0.6), from_layer: "F.Cu".into(), to_layer: "B.Cu".into() });
    let (node, layers) = eda_pns::from_ir::build_node(&design, &model);
    let via = |x: f64| eda_pns::item::Via { net: eda_pns::item::net_of("SIG"), layers: layers.all(), pos: p(x, 10.0), diameter: mm(0.6), drill: mm(0.3), source_via: None, locked: false, layer_diameters: Vec::new(), is_virtual: false };
    let hits = |x: f64| node.via_colliding(&via(x), &model.board, &[], eda_pns::node::QueryOpts::default()).len();
    assert_eq!(hits(10.5), 1, "holes 0.2 mm apart");
    assert_eq!(hits(10.56), 0, "holes 0.26 mm apart");
    assert_eq!(hits(10.0), 0, "the via's own copy");
}

/// The rule resolver answers a pair of plain items -- tracks, vias, their holes, pads with no clearance of their own, the board edge -- on a
/// board whose clearance rules are its board setup's and its net classes' without asking the engine (`RuleResolver::clearance`'s plain
/// answer). Held here to the engine's own answer (`engine_clearance`, `EvalRules`) for every pair of a sample of the items of KiCad's QA
/// boards (the router's regression boards, and three boards of net classes, one of them composite), with and without the epsilon.
#[test]
fn the_plain_answer_is_the_engines_on_kicads_boards() {
    let Some(data) = std::env::var_os("KICAD_QA_DATA").map(std::path::PathBuf::from).or_else(|| std::env::var_os("KICAD_SRC_DIR").map(|s| std::path::PathBuf::from(s).join("qa/data"))) else {
        eprintln!("KiCad QA corpus not found: skipping");
        return;
    };
    if std::env::var_os("EDA_SLOW_TESTS").is_none() {
        eprintln!("EDA_SLOW_TESTS not set: skipping");
        return;
    }
    let pcbnew = data.join("pcbnew");
    let mut boards: Vec<std::path::PathBuf> = std::fs::read_dir(pcbnew.join("pns_regressions/boards")).unwrap().filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.extension().is_some_and(|x| x == "kicad_pcb")).collect();
    boards.sort();
    boards.extend(["issue16566", "issue6879", "multinetclasses_drc"].iter().map(|n| pcbnew.join(format!("{n}.kicad_pcb"))));
    let mut compared = 0usize;
    for path in boards {
        let text = std::fs::read_to_string(&path).unwrap();
        let (mut design, mut model, _) = eda_kicad::import_kicad_pcb(&text).unwrap_or_else(|e| panic!("{}: {e:?}", path.display()));
        if let Ok(pro) = std::fs::read_to_string(path.with_extension("kicad_pro")) {
            eda_kicad::merge_project_net_classes(&mut model, &pro);
            eda_kicad::merge_project_design_rules(&mut model, &pro);
        }
        model.board.custom_rules_text = None;
        design.assign_missing_ids();
        let (node, layers) = eda_pns::from_ir::build_node(&design, &model);
        let r = node.rule_resolver().expect("a world from the IR has its rules");
        let items: Vec<&eda_pns::item::Item> = node.iter().map(|(_, it)| it).collect();
        let step = (items.len() / 120).max(1);
        let sample: Vec<&eda_pns::item::Item> = items.iter().step_by(step).copied().collect();
        // and heads of every net of the sample, a track on each layer and a via
        let nets: Vec<eda_pns::item::Net> = sample.iter().map(|it| it.net().clone()).collect();
        let vias: Vec<eda_pns::item::Via> = nets.iter().map(|n| eda_pns::item::Via { net: n.clone(), layers: layers.all(), pos: p(1.0, 1.0), diameter: mm(0.6), drill: mm(0.3), source_via: None, locked: false, layer_diameters: Vec::new(), is_virtual: false }).collect();
        let mut sides: Vec<eda_pns::node::Side> = sample.iter().map(|it| eda_pns::node::Side::Item(it)).collect();
        for it in &sample {
            if let eda_pns::item::Item::Solid(s) = it {
                if r.pad_hole(s).is_some() {
                    sides.push(eda_pns::node::Side::PadHole(s));
                }
            }
        }
        for (n, v) in nets.iter().zip(&vias).step_by(4) {
            sides.push(eda_pns::node::Side::track(n, 0));
            sides.push(eda_pns::node::Side::track(n, layers.count() as i32 - 1));
            sides.push(eda_pns::node::Side::via(v));
            sides.push(eda_pns::node::Side::via_hole(v));
        }
        for (i, a) in sides.iter().enumerate() {
            for b in sides.iter().skip(i + 1).step_by(3) {
                for eps in [false, true] {
                    assert_eq!(r.clearance(a, b, eps), r.engine_clearance(a, b, eps), "{}: {a:?} / {b:?} (epsilon {eps})", path.display());
                    compared += 1;
                }
            }
        }
        eprintln!("{}: plain {}, {} sides", path.display(), r.is_plain(), sides.len());
    }
    assert!(compared > 10_000, "{compared} pairs compared");
}

/// R3-2 on KiCad's own boards: every board of `qa/data/pcbnew` that draws a graphic on a copper layer (a `gr_line`, `gr_poly`, `gr_rect`,
/// `gr_circle` or `gr_arc` there, or a footprint's `fp_*` shape) has the graphic in the router's world, and the world builds.
#[test]
fn kicads_boards_with_copper_graphics_have_them_in_the_router_world() {
    let Some(data) = std::env::var_os("KICAD_QA_DATA").map(std::path::PathBuf::from).or_else(|| std::env::var_os("KICAD_SRC_DIR").map(|s| std::path::PathBuf::from(s).join("qa/data"))) else {
        eprintln!("KiCad QA corpus not found: skipping");
        return;
    };
    if std::env::var_os("EDA_SLOW_TESTS").is_none() {
        eprintln!("EDA_SLOW_TESTS not set: skipping");
        return;
    }
    let mut boards: Vec<std::path::PathBuf> = std::fs::read_dir(data.join("pcbnew")).unwrap().filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.extension().is_some_and(|x| x == "kicad_pcb")).collect();
    boards.sort();
    // a `(gr_* ..)` or `(fp_* ..)` shape whose own `(layer ..)` is F.Cu or B.Cu
    let on_copper = |text: &str| {
        let b = text.as_bytes();
        ["(gr_line", "(gr_poly", "(gr_rect", "(gr_circle", "(gr_arc", "(fp_line", "(fp_poly", "(fp_rect", "(fp_circle", "(fp_arc"].iter().any(|g| {
            text.match_indices(g).any(|(start, _)| {
                let (mut depth, mut end) = (0i32, start);
                for (i, &c) in b[start..].iter().enumerate() {
                    match c {
                        b'(' => depth += 1,
                        b')' => {
                            depth -= 1;
                            if depth == 0 {
                                end = start + i;
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                let block = &text[start..=end];
                ["(layer \"F.Cu\")", "(layer \"B.Cu\")", "(layer F.Cu)", "(layer B.Cu)"].iter().any(|l| block.contains(l))
            })
        })
    };
    let mut seen = Vec::new();
    for path in boards {
        let text = std::fs::read_to_string(&path).unwrap();
        if !on_copper(&text) {
            continue;
        }
        let Ok((mut design, model, _)) = eda_kicad::import_kicad_pcb(&text) else { continue };
        design.assign_missing_ids();
        let (node, _) = eda_pns::from_ir::build_node(&design, &model);
        let graphics = node.iter().filter(|(_, it)| matches!(it, eda_pns::item::Item::Solid(s) if s.is_graphic())).count();
        assert!(graphics > 0, "{}: no copper graphic in the router's world", path.display());
        seen.push(path.file_name().unwrap().to_string_lossy().to_string());
    }
    eprintln!("{} boards: {seen:?}", seen.len());
    assert!(seen.len() >= 20, "{seen:?}");
}

/// r3 R3-10 (`getBoardItem`: `m_dummyVias[aIdx].SetLayer( aBoardLayer )`, so a rule's `A.Layer` of the head's via is the layer being asked about):
/// a rule for vias on B.Cu holds a via 1 mm off a through-hole pad there, and one for vias on In1.Cu (a layer this board has not) does not.
#[test]
fn a_rule_on_a_vias_layer_reads_the_layer_asked_about() {
    let j1 = p(10.0, 10.0);
    let (design, mut model) = board(&[("J1", "TH1", j1)], &[("GND", &["J1.1"]), ("SIG", &[])]);
    let via = |node: &eda_pns::node::Node, layers: &eda_pns::layer::LayerMap, rules: &eda_model::BoardRules| {
        let v = eda_pns::item::Via { net: eda_pns::item::net_of("SIG"), layers: layers.all(), pos: p(11.6, 10.0), diameter: mm(0.6), drill: mm(0.3), source_via: None, locked: false, layer_diameters: Vec::new(), is_virtual: false };
        node.via_colliding(&v, rules, &[], eda_pns::node::QueryOpts::default()).len()
    };
    // the via's copper is 0.5 mm from the pad's: clear at the class's 0.2 mm
    let (node, layers) = eda_pns::from_ir::build_node(&design, &model);
    assert_eq!(via(&node, &layers, &model.board), 0);
    model.board.custom_rules_text = Some("(version 1)\n(rule bvia\n  (condition \"A.Type == 'Via' && A.Layer == 'B.Cu'\")\n  (constraint clearance (min 1mm)))\n".into());
    let (node, layers) = eda_pns::from_ir::build_node(&design, &model);
    assert_eq!(via(&node, &layers, &model.board), 1, "the rule holds on B.Cu");
    model.board.custom_rules_text = Some("(version 1)\n(rule ivia\n  (condition \"A.Type == 'Via' && A.Layer == 'In1.Cu'\")\n  (constraint clearance (min 1mm)))\n".into());
    let (node, layers) = eda_pns::from_ir::build_node(&design, &model);
    assert_eq!(via(&node, &layers, &model.board), 0);
}

/// r3 R3-7 (`collideSimple`: `!iface->IsFlashedOnLayer( this, aHead->Layers() )` gives the copper `clearance = -1`; the via's hole collides on
/// its own, at `max( HOLE_CLEARANCE, CLEARANCE )`; `VIA::Hull` is `HullForHole` there): a 0.6 / 0.3 mm via of SIG that removes its unused
/// layers, joined on F.Cu and B.Cu only, on a four-layer board with a 0.2 mm clearance and a 0.25 mm hole clearance. On In1.Cu a GND track
/// may come to 0.4 mm of its centre (the hole's 0.15 mm and 0.25 mm), not to the 0.5 mm its ring would ask; on F.Cu the ring is there.
#[test]
fn an_unflashed_via_is_its_hole_on_that_layer() {
    let (design, mut model) = {
        let (mut d, mut m) = board(&[], &[("SIG", &[]), ("GND", &[])]);
        m.board.layers = vec!["F.Cu".into(), "In1.Cu".into(), "In2.Cu".into(), "B.Cu".into()];
        m.board.constraints_explicit = true;
        let at = p(10.0, 10.0);
        let rt = d.routing.as_mut().unwrap();
        rt.vias.push(eda_model::ir::Via { id: "v1".into(), net: "SIG".into(), at, drill: mm(0.3), diameter: mm(0.6), from_layer: "F.Cu".into(), to_layer: "B.Cu".into() });
        for layer in ["F.Cu", "B.Cu"] {
            rt.tracks.push(eda_model::ir::Track { id: format!("t_{layer}"), net: "SIG".into(), pins: vec![], layer: layer.into(), width: mm(0.2), pts: vec![at, p(5.0, 10.0)], arc_mid_offset: None });
        }
        d.drawings.as_mut().unwrap().via_extras.push(eda_model::via_extra::ViaExtra { id: "v1".into(), tokens: vec!["(remove_unused_layers yes)".into(), "(keep_end_layers no)".into()], ..Default::default() });
        (d, m)
    };
    assert_eq!((model.board.clearance, model.board.hole_clearance_nm), (mm(0.2), mm(0.25)));
    model.board.min_clearance_nm = model.board.min_clearance_nm.min(mm(0.2));
    let (node, layers) = eda_pns::from_ir::build_node(&design, &model);
    let (f, in1) = (layers.index_of("F.Cu").unwrap(), layers.index_of("In1.Cu").unwrap());
    // a 0.2 mm GND track passing above the via, its edge `edge` from the via's centre
    let hits = |layer: i32, edge: f64| {
        let y = mm(10.0) - mm(edge) - mm(0.1);
        node.first_colliding(&Shape::Stadium { a: Point { x: mm(8.0), y }, b: Point { x: mm(12.0), y }, r: mm(0.1) }, &eda_pns::item::net_of("GND"), eda_pns::layer::LayerRange::single(layer), &model.board, &[]).is_some()
    };
    assert!(hits(f, 0.45), "on F.Cu the ring keeps the track 0.5 mm off");
    assert!(!hits(in1, 0.45), "on In1.Cu the via is its hole: 0.15 + 0.25 mm");
    assert!(hits(in1, 0.38), "and the hole keeps its clearance");
}

/// r3 R3-11 (`DRC_ENGINE::IsNetTieExclusion`: `aTrackNetCode == pad->GetNetCode()`, net codes): a head of no net is excused at a net tie's pad of
/// no net, as a SIG head is at its SIG pad.
#[test]
fn a_no_net_head_is_excused_at_a_no_net_pad_of_a_net_tie() {
    let t1 = p(15.0, 10.0);
    let (mut design, model) = board(&[("T1", "TIE2", t1)], &[("GND", &["T1.2"])]);
    // (a board file's record: the importer keeps the footprint's name, `FootprintExtra::is_board_files`; a no-net pad of a file stays on no net)
    design.drawings.as_mut().unwrap().footprint_extras.push(FootprintExtra { id: "T1".into(), source_name: "TIE2".into(), net_tie_pad_groups: vec!["1,2".into()], ..Default::default() });
    let (node, _) = eda_pns::from_ir::build_node(&design, &model);
    let r = node.rule_resolver().unwrap();
    let pad2 = node.iter().find(|(_, it)| matches!(it, eda_pns::item::Item::Solid(s) if s.source == "T1.2")).map(|(_, it)| it).unwrap();
    assert!(r.is_in_net_tie(pad2));
    // the collision with pad 2 at a point on pad 1 (no net), for a head of no net
    assert!(r.is_net_tie_exclusion(&None, 0, p(15.4, 10.0), pad2));
    assert!(!r.is_net_tie_exclusion(&eda_pns::item::net_of("SIG"), 0, p(15.4, 10.0), pad2), "a SIG head is not pad 1's net");
}

/// r4 R4-1 (`ImportSizes`: `if( bds.m_UseConnectedTrackWidth && !bds.m_TempOverrideTrackWidth && aStartItem != nullptr ) found =
/// inheritTrackWidth( .. )`, source "existing track"; `inheritTrackWidth` covers a pad or via too): SIG's pad R1.1 has a 0.15 mm stub, SIG is
/// in Default at 0.25 mm. A route started on the pad starts at 0.15 mm, with "Use Starting Track Width" on (KiCad's project default) and
/// with a width of the user's choice too; off, at the class's 0.25 mm. Two GND pads leave a 0.6 mm channel on the straight way to R2.1: at
/// 0.15 mm the route goes through it, and kicad-cli finds no `clearance`; the straight track at 0.25 mm is what it flags.
#[test]
fn a_route_started_on_a_pad_takes_the_width_of_its_stub() {
    let (r1, r2, g1, g2) = (p(5.0, 10.0), p(25.0, 10.0), p(15.0, 9.2), p(15.0, 10.8));
    let (mut design, mut model) = board(&[("R1", "PAD1", r1), ("R2", "PAD1", r2), ("G1", "PAD1", g1), ("G2", "PAD1", g2)], &[("SIG", &["R1.1", "R2.1"]), ("GND", &["G1.1", "G2.1"])]);
    model.board.track_width = mm(0.25);
    assert_eq!(model.board.clearance, mm(0.2));
    let track = |id: &str, w: f64, pts: Vec<Point>| eda_model::ir::Track { id: id.into(), net: "SIG".into(), pins: vec![], layer: "F.Cu".into(), width: mm(w), pts, arc_mid_offset: None };
    design.routing.as_mut().unwrap().tracks.push(track("stub", 0.15, vec![r1, p(7.0, 10.0)]));
    let mut router = Router::new(&design, &model);
    let s = router.import_sizes(r1, "F.Cu").unwrap();
    assert_eq!((s.track_width, s.width_source.as_str()), (mm(0.15), "existing track"), "{s:?}");
    assert_eq!(router.connected_track_width(p(5.3, 10.0), "F.Cu"), Some(mm(0.15)), "a width of the user's choice gives way too");
    router.use_connected_track_width = false;
    let s = router.import_sizes(r1, "F.Cu").unwrap();
    assert_eq!((s.track_width, s.width_source.as_str()), (mm(0.25), "netclass 'Default'"), "{s:?}");
    assert_eq!(router.connected_track_width(r1, "F.Cu"), None);
    // a via with a stub, and a pad with two: the one whose far end is nearer the cursor, else the narrowest on the layer
    {
        let mut d = design.clone();
        let rt = d.routing.as_mut().unwrap();
        rt.vias.push(eda_model::ir::Via { id: "v1".into(), net: "SIG".into(), at: p(10.0, 15.0), drill: mm(0.3), diameter: mm(0.6), from_layer: "F.Cu".into(), to_layer: "B.Cu".into() });
        rt.tracks.push(track("vstub", 0.18, vec![p(10.0, 15.0), p(12.0, 15.0)]));
        rt.tracks.push(track("wide", 0.3, vec![r1, p(3.0, 10.0)]));
        let router = Router::new(&d, &model);
        assert_eq!(router.import_sizes(p(10.0, 15.0), "F.Cu").unwrap().track_width, mm(0.18), "the via's stub");
        assert_eq!(router.connected_track_width(p(4.9, 10.0), "F.Cu"), Some(mm(0.3)), "the cursor towards the left stub");
        assert_eq!(router.connected_track_width(p(5.1, 10.0), "F.Cu"), Some(mm(0.15)), "the cursor towards the right one");
    }
    // the route at the stub's width goes through the channel
    let mut router = Router::new(&design, &model);
    router.settings.mode = Mode::Walkaround;
    let w = router.connected_track_width(r1, "F.Cu").unwrap();
    router.start(r1, "F.Cu", w).unwrap();
    router.preview(r2).unwrap();
    let commit = router.finish(r2).unwrap();
    assert!(commit.tracks.iter().all(|t| t.width == mm(0.15)), "{:?}", commit.tracks);
    assert!(commit.tracks.iter().flat_map(|t| t.pts.iter()).all(|q| q.y == mm(10.0)), "straight through the channel: {:?}", commit.tracks);
    assert!(gap_to_pad(&commit, g1).min(gap_to_pad(&commit, g2)) >= 199_500.0);
    if let Some(found) = kicad_violations(&apply(&design, &commit), &model, &["clearance", "shorting_items", "tracks_crossing"]) {
        assert!(found.is_empty(), "{found:#?}");
        let wide = RouteCommit { tracks: vec![track("", 0.25, vec![p(7.0, 10.0), r2])], ..Default::default() };
        assert!(!kicad_violations(&apply(&design, &wide), &model, &["clearance"]).unwrap().is_empty(), "the class's width is what kicad-cli flags");
    }
}

/// The four-layer board of r4 R4-2: a 0.6 / 0.3 mm via `v1` of SIG at (10, 10) joined on F.Cu (to pad R1.1) and on B.Cu, that removes its
/// unconnected layers when `unflashed`; a 0.2 mm GND track on In1.Cu from (12, y) to the through-hole pad H1.1 at (20, y), its edge `edge`
/// above the line y = 10. A 0.2 mm clearance and a 0.25 mm hole clearance.
fn unflashed_via_board(edge: f64, unflashed: bool) -> (Design, ConstraintModel) {
    let y = 10.0 - edge - 0.1;
    let (mut d, mut m) = board(&[("R1", "PAD1", p(5.0, 10.0)), ("H1", "TH1", p(20.0, y))], &[("SIG", &["R1.1"]), ("GND", &["H1.1"])]);
    m.board.layers = vec!["F.Cu".into(), "In1.Cu".into(), "In2.Cu".into(), "B.Cu".into()];
    m.board.constraints_explicit = true;
    m.board.min_clearance_nm = m.board.min_clearance_nm.min(mm(0.2));
    let at = p(10.0, 10.0);
    let rt = d.routing.as_mut().unwrap();
    rt.vias.push(eda_model::ir::Via { id: "v1".into(), net: "SIG".into(), at, drill: mm(0.3), diameter: mm(0.6), from_layer: "F.Cu".into(), to_layer: "B.Cu".into() });
    for layer in ["F.Cu", "B.Cu"] {
        rt.tracks.push(eda_model::ir::Track { id: format!("t_{layer}"), net: "SIG".into(), pins: vec![], layer: layer.into(), width: mm(0.2), pts: vec![at, p(5.0, 10.0)], arc_mid_offset: None });
    }
    rt.tracks.push(eda_model::ir::Track { id: "gnd".into(), net: "GND".into(), pins: vec![], layer: "In1.Cu".into(), width: mm(0.2), pts: vec![p(12.0, y), p(20.0, y)], arc_mid_offset: None });
    if unflashed {
        d.drawings.as_mut().unwrap().via_extras.push(eda_model::via_extra::ViaExtra { id: "v1".into(), tokens: vec!["(remove_unused_layers yes)".into(), "(keep_end_layers no)".into()], ..Default::default() });
    }
    (d, m)
}

/// r4 R4-2 (`ITEM::collideSimple`: `else if( iface && !iface->IsFlashedOnLayer( aHead, Layers() ) ) clearance = -1;`, the head's side): the
/// board's via `v1`, which removes its unconnected layers, taken to (15, 10) as a drag or a shove takes it, has no copper on In1.Cu, so the
/// GND track there may come to its hole's 0.15 + 0.25 mm and not only to its ring's 0.3 + 0.2 mm; a via of the router's own (no board via
/// behind it) has its ring there. Dragged along to (15, 10) in Walk around mode, it gets there, keeps its id (and so its
/// `remove_unused_layers`), and kicad-cli finds no `clearance` or `hole_clearance`; the same via flashed on every layer is what it flags.
#[test]
fn an_unflashed_head_via_collides_by_its_hole_only() {
    let (design, model) = unflashed_via_board(0.45, true);
    let (node, layers) = eda_pns::from_ir::build_node(&design, &model);
    let own = node.iter().find(|(_, it)| matches!(it, eda_pns::item::Item::Via(v) if v.source_via.as_deref() == Some("v1"))).map(|(id, _)| id).unwrap();
    let head = |x: f64, y: f64, source: Option<&str>| eda_pns::item::Via { net: eda_pns::item::net_of("SIG"), layers: layers.all(), pos: p(x, y), diameter: mm(0.6), drill: mm(0.3), source_via: source.map(str::to_string), locked: false, layer_diameters: Vec::new(), is_virtual: false };
    let hits = |v: &eda_pns::item::Via| node.via_colliding(v, &model.board, &[own], eda_pns::node::QueryOpts::default()).len();
    assert_eq!(hits(&head(15.0, 10.0, Some("v1"))), 0, "0.45 mm from the track's edge: the hole's 0.4 mm is kept");
    assert_eq!(hits(&head(15.0, 9.93, Some("v1"))), 1, "0.38 mm: the hole is too near");
    assert_eq!(hits(&head(15.0, 10.0, None)), 1, "a via of the router's own has its ring on In1.Cu");
    // dragged there
    let mut router = Router::new(&design, &model);
    router.settings.mode = Mode::Walkaround;
    router.drag_start(p(10.0, 10.0), "F.Cu").expect("the via can be grabbed");
    router.drag_preview(p(15.0, 10.0)).expect("a drag");
    let commit = router.drag_finish(p(15.0, 10.0)).expect("commits");
    assert_eq!(commit.vias.iter().map(|v| (v.id.as_str(), v.at)).collect::<Vec<_>>(), vec![("v1", p(15.0, 10.0))], "{commit:?}");
    let moved = |design: &Design| {
        let mut d = apply(design, &commit);
        let rt = d.routing.as_mut().unwrap();
        rt.vias.retain(|v| !(v.id == "v1" && v.at == p(10.0, 10.0)));
        d
    };
    if let Some(found) = kicad_violations(&moved(&design), &model, &["clearance", "hole_clearance", "shorting_items", "tracks_crossing"]) {
        assert!(found.is_empty(), "{found:#?}");
        let (flashed, model) = unflashed_via_board(0.45, false);
        assert!(!kicad_violations(&moved(&flashed), &model, &["clearance"]).unwrap().is_empty(), "the via's ring on In1.Cu is what kicad-cli flags");
    }
}

/// r4 R4-4 (`ROUTER::isStartingPointRoutable`: `if( aStartItem->OfKind( ITEM::SEGMENT_T | ITEM::ARC_T ) )`, the start-gap check; the pair's
/// width `inheritTrackWidth( aStartItem, .. )`, which takes `ARC_T` too): a pair started at the end of two concentric 0.2 mm arcs of
/// `/USB_P` and `/USB_N` at a 0.5 mm pitch, the class 0.25 / 0.15 mm (clearance 0.15 mm), is refused (0.2 + 0.15 is not 0.5 to 10 %); at a 0.35 mm pitch it starts, at the
/// arcs' 0.2 mm and not the class's 0.25 mm.
#[test]
fn a_pair_started_on_arcs_checks_the_gap() {
    let start = |pitch: f64| {
        let (mut design, mut model) = board(&[("J1", "PAD1", p(25.0, 5.0)), ("J2", "PAD1", p(25.0, 15.0))], &[("/USB_P", &["J1.1"]), ("/USB_N", &["J2.1"])]);
        model.board.net_classes.push(eda_model::NetClass { diff_pair_gap: Some(mm(0.15)), diff_pair_width: Some(mm(0.25)), clearance: Some(mm(0.15)), ..class("usb", &["/USB_P", "/USB_N"]) });
        model.board.min_clearance_nm = mm(0.1);
        // concentric half circles about (7.5, 15), of radius 5 mm (P) and 5 mm + `pitch` (N): their ends on y = 15 are `pitch` apart
        let arc = |net: &str, r: f64| {
            let mut t = eda_model::ir::Track::new_arc(net.into(), "F.Cu".into(), mm(0.2), p(7.5 - r, 15.0), p(7.5, 15.0 - r), p(7.5 + r, 15.0));
            t.id = format!("arc_{net}");
            t
        };
        design.routing.as_mut().unwrap().tracks.extend([arc("/USB_P", 5.0), arc("/USB_N", 5.0 + pitch)]);
        let mut router = Router::new(&design, &model);
        router.start_diff_pair(p(12.5, 15.0), "F.Cu").map(|()| router.diff_pair_preview(p(12.7, 18.0)).unwrap().width)
    };
    assert_eq!(
        start(0.5),
        Err("The differential pair gap at the start point does not match the configured gap. This can occur in neckdown areas where tracks have narrower width and spacing. Adjust the differential pair settings or start from a location with the correct gap.".into())
    );
    assert_eq!(start(0.35), Ok(mm(0.2)));
}

/// r5 R5-4 (`prepareInteractive`: `ImportSizes` then `UpdateSizes` before `StartRouting`; `ImportSizes`' `else` branch takes
/// `GetCurrentDiffPairWidth/Gap/ViaGap()` while custom dimensions are on, over the inherited width too): the same arcs at a 0.5 mm pitch, which
/// the class refuses, start a pair routed at a custom 0.3 / 0.2 mm, at the custom width; and a custom gap under the board's minimum clearance is
/// refused although the class's is not.
#[test]
fn a_pair_with_custom_dimensions_is_checked_with_them_at_the_start() {
    let start = |user: Option<eda_pns::dp_placer::UserDpSizes>| {
        let (mut design, mut model) = board(&[("J1", "PAD1", p(25.0, 5.0)), ("J2", "PAD1", p(25.0, 15.0))], &[("/USB_P", &["J1.1"]), ("/USB_N", &["J2.1"])]);
        model.board.net_classes.push(eda_model::NetClass { diff_pair_gap: Some(mm(0.15)), diff_pair_width: Some(mm(0.25)), clearance: Some(mm(0.15)), ..class("usb", &["/USB_P", "/USB_N"]) });
        model.board.min_clearance_nm = mm(0.1);
        let arc = |net: &str, r: f64| {
            let mut t = eda_model::ir::Track::new_arc(net.into(), "F.Cu".into(), mm(0.2), p(7.5 - r, 15.0), p(7.5, 15.0 - r), p(7.5 + r, 15.0));
            t.id = format!("arc_{net}");
            t
        };
        design.routing.as_mut().unwrap().tracks.extend([arc("/USB_P", 5.0), arc("/USB_N", 5.5)]);
        let mut router = Router::new(&design, &model);
        router.user_diff_pair = user;
        router.start_diff_pair(p(12.5, 15.0), "F.Cu").map(|()| router.diff_pair_preview(p(12.7, 18.0)).unwrap().width)
    };
    assert!(start(None).unwrap_err().starts_with("The differential pair gap at the start point does not match the configured gap."));
    let custom = |w: f64, g: f64| Some(eda_pns::dp_placer::UserDpSizes { width: Some(mm(w)), gap: Some(mm(g)), via_gap: Some(mm(g)) });
    assert_eq!(start(custom(0.3, 0.2)), Ok(mm(0.3)), "0.3 + 0.2 is the 0.5 mm pitch; the custom width is routed");
    assert_eq!(start(custom(0.45, 0.05)), Err("Diff pair gap is less than board minimum clearance.".into()));
}

/// r4 R4-5 (`ImportSizes` asks `CT_HOLE_TO_HOLE` of `&dummyVia, &dummyVia, UNDEFINED_LAYER` outside `if( aStartItem )`): a route started in
/// empty space, under a rule for vias of no net, has the rule's hole to hole, not the board's minimum.
#[test]
fn hole_to_hole_is_asked_with_no_start_item_too() {
    let (design, mut model) = board(&[("R1", "PAD1", p(5.0, 5.0))], &[("SIG", &["R1.1"])]);
    let plain = Router::new(&design, &model).import_sizes(p(15.0, 10.0), "F.Cu").unwrap().hole_to_hole;
    assert_eq!(plain, model.board.hole_to_hole_min_nm);
    model.board.custom_rules_text = Some("(version 1)\n(rule h2h\n  (condition \"A.Type == 'Via' && A.NetName == ''\")\n  (constraint hole_to_hole (min 0.5mm)))\n".into());
    let s = Router::new(&design, &model).import_sizes(p(15.0, 10.0), "F.Cu").unwrap();
    assert_eq!((s.hole_to_hole, s.diff_pair_hole_to_hole), (mm(0.5), mm(0.5)), "{s:?}");
}

/// r5 R5-1: with F.Cu active, a route started on a pad of a bottom-side footprint starts on B.Cu with the pad's net (`pickSingleItem` on every
/// layer, `ROUTER_TOOL::getStartLayer`), and the route to the other bottom-side pad connects the two for kicad-cli: no unconnected item, no
/// clearance, short or crossing. Before, it started on F.Cu with no net and left R1.1 and R2.1 unconnected.
#[test]
fn a_route_started_on_a_bottom_pad_with_the_top_layer_active_connects_on_the_bottom() {
    let (r1, r2) = (p(5.0, 10.0), p(25.0, 10.0));
    let (mut design, model) = board(&[("R1", "PAD1", r1), ("R2", "PAD1", r2)], &[("SIG", &["R1.1", "R2.1"])]);
    for f in &mut design.placement.as_mut().unwrap().footprints {
        f.side = Side::Bottom;
    }
    let commit = route_on(&design, &model, r1, r2, "F.Cu");
    assert!(!commit.tracks.is_empty());
    assert!(commit.tracks.iter().all(|t| t.layer == "B.Cu" && t.net == "SIG"), "{:?}", commit.tracks);
    if let Some(found) = kicad_violations(&apply(&design, &commit), &model, &["unconnected_items", "clearance", "shorting_items", "tracks_crossing"]) {
        assert!(found.is_empty(), "{found:#?}");
        // the control: the board without the route has R1.1 and R2.1 unconnected
        assert!(!kicad_violations(&design, &model, &["unconnected_items"]).unwrap().is_empty());
    }
}
