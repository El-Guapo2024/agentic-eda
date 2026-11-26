//! A footprint whose origin is pin 1 has its courtyard off the origin, and the placement verbs keep that courtyard where KiCad has it
//! (`FOOTPRINT::GetCourtyard`, `eda_model::footprint::placed_courtyard`), not in the box symmetric about the origin that holds it -- up to twice
//! the real one. `Connector_IDC:IDC-Header_2x20_P2.54mm_Vertical` (F.CrtYd x -4.68..6.22, y -5.6..53.86) is 10.9 x 59.46 mm; the symmetric box
//! is 12.44 x 107.72, which fits no 100 mm board: `place_at`, `place_edge` and `place_region` refused it everywhere on the user's 160x100 board.

use super::{Board, Cmd, Dir, Region};
use eda_model::footprint::{Footprint, Pad, PadKind, PadShape};
use eda_model::ir::Side;
use eda_model::units::{mm, Nm};
use eda_model::{CheckStatus, ConstraintModel, Part, Pin, PinKind};

/// The IDC 2x20's pads and courtyard (origin at pin 1, pads running +x and +y). `courtyard` is the symmetric box the board reader makes of the
/// same graphics (`footprint_courtyard_half`).
fn idc_2x20() -> Footprint {
    let pad = |i: usize| Pad { number: (i + 1).to_string(), at: (mm(2.54 * (i % 2) as f64), mm(2.54 * (i / 2) as f64)), size: (mm(1.7), mm(1.7)), shape: PadShape::Circle, kind: PadKind::ThroughHole, drill: Some(mm(1.0)), drill_slot: None, rot: 0, roundrect_ratio: None, opposite_side: false, ext: Default::default() };
    let (x0, y0, x1, y1) = (mm(-4.68), mm(-5.6), mm(6.22), mm(53.86));
    Footprint { name: "Connector_IDC:IDC-Header_2x20_P2.54mm_Vertical".into(), pads: (0..40).map(pad).collect(), courtyard: Some((x1, y1)), courtyard_outlines: vec![vec![(x0, y0), (x1, y0), (x1, y1), (x0, y1)]], ..Default::default() }
}

fn model() -> ConstraintModel {
    let j1 = Part {
        reference: "J1".into(),
        mpn: None,
        lcsc: None,
        value: None,
        package: None,
        footprint: Some("Connector_IDC:IDC-Header_2x20_P2.54mm_Vertical".into()),
        pins: (1..=40).map(|i| Pin { number: i.to_string(), name: None, kind: PinKind::Passive }).collect(),
        body_nm: None,
        symbol: None,
        datasheet: None,
        edge: None,
    };
    ConstraintModel { parts: vec![j1], footprints: vec![idc_2x20()], ..Default::default() }
}

/// The 100 x 100 mm board of the other tests.
fn board(m: &ConstraintModel) -> Board<'_> {
    Board::new(crate::tests::empty_design(), m, mm(0.1), mm(0.3))
}

fn outside(b: &Board) -> bool {
    b.checks().iter().any(|c| c.check == "placement_within_outline" && c.status == CheckStatus::Fail)
}

fn place_at(m: &ConstraintModel, x: f64, y: f64) -> Result<Board<'_>, String> {
    let mut b = board(m);
    b.apply(&Cmd::PlaceAt { part: "J1".into(), x: mm(x), y: mm(y) }).map(|_| b).map_err(|e| e[0].check.clone())
}

#[test]
fn place_at_takes_the_real_courtyard_to_the_board_edge() {
    let m = model();
    // y: the courtyard runs from y - 5.6 to y + 53.86, so anywhere strictly between 5.6 and 46.14 fits; the symmetric box (y ± 53.86) fitted nowhere
    assert!(place_at(&m, 50.0, 20.0).is_ok());
    assert!(place_at(&m, 50.0, 5.7).is_ok());
    assert!(place_at(&m, 50.0, 46.0).is_ok());
    assert_eq!(place_at(&m, 50.0, 5.5).err().as_deref(), Some("ops_outside_board"), "the courtyard's top past y = 0");
    assert_eq!(place_at(&m, 50.0, 46.2).err().as_deref(), Some("ops_outside_board"), "its bottom past y = 100");
    // x: from x - 4.68 to x + 6.22
    assert!(place_at(&m, 4.8, 20.0).is_ok());
    assert!(place_at(&m, 93.7, 20.0).is_ok());
    assert_eq!(place_at(&m, 4.6, 20.0).err().as_deref(), Some("ops_outside_board"));
    assert_eq!(place_at(&m, 93.8, 20.0).err().as_deref(), Some("ops_outside_board"));
}

#[test]
fn the_outline_gate_turns_and_flips_the_real_courtyard() {
    let m = model();
    // At (60, 30): turned 0 the courtyard is x 55.32..66.22, y 24.4..83.86; 90 takes (x, y) to (-y, x): x 6.14..65.6, y 25.32..36.22; 180: y
    // -23.86..35.6 (off the top); 270: x 54.4..113.86 (off the right).
    let mut b = place_at(&m, 60.0, 30.0).unwrap();
    assert!(!outside(&b), "turned 0 it is on the board");
    for (turn, off) in [(90_000, false), (180_000, true), (270_000, true), (0, false)] {
        b.apply(&Cmd::Rotate { part: "J1".into(), quarter_turns: 1 }).unwrap();
        assert_eq!(b.pose_of("J1").unwrap().rot, turn);
        assert_eq!(outside(&b), off, "turned {turn}");
    }
    // At (5, 30) on the front its courtyard starts at x 0.32; on the back x mirrors (-6.22..4.68), so it starts at -1.22, off the board.
    let mut b = place_at(&m, 5.0, 30.0).unwrap();
    assert!(!outside(&b));
    b.apply(&Cmd::Flip { part: "J1".into() }).unwrap();
    assert_eq!(b.pose_of("J1").unwrap().side, Side::Bottom);
    assert!(outside(&b), "flipped, the courtyard's long side is on the other side of the origin");
}

#[test]
fn place_edge_and_place_region_find_a_pose_where_only_the_real_courtyard_fits() {
    let m = model();
    for edge in [Dir::West, Dir::East, Dir::North, Dir::South] {
        let mut b = board(&m);
        b.apply(&Cmd::PlaceEdge { part: "J1".into(), edge, fraction: 0.5 }).unwrap_or_else(|e| panic!("{edge:?}: {e:?}"));
        assert!(!outside(&b), "{edge:?}: {:?}", b.pose_of("J1"));
        // flush on the edge it was given: the courtyard's near side within a few snap steps of it
        let c = eda_model::footprint::placed_courtyard(&m, &m.parts[0], &b.pose_of("J1").unwrap()).unwrap();
        let gap = match edge {
            Dir::West => c.0,
            Dir::North => c.1,
            Dir::East => mm(100.0) - c.2,
            Dir::South => mm(100.0) - c.3,
        };
        assert!(gap > Nm::ZERO && gap <= mm(1.5), "{edge:?}: the courtyard {c:?} sits {gap:?} from its edge");
    }
    for region in [Region::Centre, Region::West, Region::North] {
        let mut b = board(&m);
        b.apply(&Cmd::PlaceRegion { part: "J1".into(), region }).unwrap_or_else(|e| panic!("{region:?}: {e:?}"));
        assert!(!outside(&b), "{region:?}");
    }
    // beside a placed part the courtyard (not the origin) stands off it and lines up with it: a 0603 at (30, 50), J1 east of it
    let mut m2 = model();
    m2.parts.push(Part { reference: "R1".into(), package: Some("0603".into()), footprint: None, pins: (1..=2).map(|i| Pin { number: i.to_string(), name: None, kind: PinKind::Passive }).collect(), ..m2.parts[0].clone() });
    let mut b = board(&m2);
    b.apply(&Cmd::PlaceAt { part: "R1".into(), x: mm(30.0), y: mm(50.0) }).unwrap();
    b.apply(&Cmd::Place { part: "J1".into(), anchor: "R1".into(), side: Dir::East }).unwrap();
    let r1 = eda_model::footprint::placed_courtyard(&m2, &m2.parts[1], &b.pose_of("R1").unwrap()).unwrap();
    let j1 = eda_model::footprint::placed_courtyard(&m2, &m2.parts[0], &b.pose_of("J1").unwrap()).unwrap();
    assert!(j1.0 > r1.2 && j1.0 - r1.2 < mm(2.0), "J1's courtyard {j1:?} just east of R1's {r1:?}");
    // (on R1's keepout, which its refdes label above lifts by half a millimetre; the origin, 24 mm above the courtyard's centre, is not)
    assert!(((j1.1 + j1.3) / 2 - mm(50.0)).abs() <= mm(1.0), "J1's courtyard centred on R1: {j1:?}");
    assert!(!outside(&b));
}
