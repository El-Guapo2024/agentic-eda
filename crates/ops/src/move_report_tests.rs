//! The courtyard conflicts a move leaves are reported, not refused, as KiCad's move tool shows them (`DRC_INTERACTIVE_COURTYARD_CLEARANCE`,
//! dog-board-todo item 5), and Move Exactly's rotation turns a part by the angle given (dog-board-todo "To reproduce" item 2).

use super::{Board, Cmd};
use eda_model::footprint::{Footprint, Pad, PadKind, PadShape};
use eda_model::ir::{Point, Side};
use eda_model::units::{mm, Nm};
use eda_model::{ConstraintModel, Part, Pin, PinKind};

fn pad(n: &str, x: Nm, y: Nm) -> Pad {
    Pad { number: n.into(), at: (x, y), size: (mm(0.8), mm(0.8)), shape: PadShape::Rect, kind: PadKind::Smd, drill: None, drill_slot: None, rot: 0, roundrect_ratio: None, opposite_side: false, ext: Default::default() }
}

/// J1: the IDC 2x20's courtyard (origin at pin 1, F.CrtYd x -4.68..6.22, y -5.6..53.86); C1, C2: a 2 x 1 mm chip, courtyard symmetric.
fn model() -> ConstraintModel {
    let (x0, y0, x1, y1) = (mm(-4.68), mm(-5.6), mm(6.22), mm(53.86));
    let idc = Footprint { name: "T:IDC".into(), pads: vec![pad("1", Nm::ZERO, Nm::ZERO), pad("2", mm(2.54), Nm::ZERO)], courtyard: Some((x1, y1)), courtyard_outlines: vec![vec![(x0, y0), (x1, y0), (x1, y1), (x0, y1)]], ..Default::default() };
    let chip = Footprint { name: "T:C".into(), pads: vec![pad("1", mm(-0.5), Nm::ZERO), pad("2", mm(0.5), Nm::ZERO)], courtyard: Some((mm(1.0), mm(0.5))), ..Default::default() };
    let part = |r: &str, f: &str| Part {
        reference: r.into(),
        mpn: None,
        lcsc: None,
        value: None,
        package: None,
        footprint: Some(f.into()),
        pins: vec![Pin { number: "1".into(), name: None, kind: PinKind::Passive }, Pin { number: "2".into(), name: None, kind: PinKind::Passive }],
        body_nm: None,
        symbol: None,
        datasheet: None,
        edge: None,
    };
    ConstraintModel { parts: vec![part("J1", "T:IDC"), part("C1", "T:C"), part("C2", "T:C")], footprints: vec![idc, chip], ..Default::default() }
}

/// J1 at (50, 20) (its courtyard x 45.32..56.22, y 14.4..73.86), C1 at (20, 20), C2 at (80, 80), on the 100 x 100 mm board.
fn board(m: &ConstraintModel) -> Board<'_> {
    let mut b = Board::new(crate::tests::empty_design(), m, mm(0.1), mm(0.3));
    for (r, x, y) in [("J1", 50.0, 20.0), ("C1", 20.0, 20.0), ("C2", 80.0, 80.0)] {
        b.apply(&Cmd::PlaceAt { part: r.into(), x: mm(x), y: mm(y) }).unwrap();
    }
    b
}

fn conflicts(b: &Board, parts: &[&str]) -> Vec<(String, Vec<String>)> {
    b.courtyard_overlaps(parts)
}

#[test]
fn a_move_onto_another_parts_courtyard_is_made_and_its_conflict_reported() {
    let m = model();
    let mut b = board(&m);
    assert!(conflicts(&b, &["J1", "C1", "C2"]).is_empty());

    // C1 into J1's courtyard: the move is made (nothing refuses it with Strict off) and the conflict is there for both
    let mv = Cmd::MoveTo { part: "C1".into(), x: mm(51.0), y: mm(40.0) };
    assert_eq!(mv.moved_footprints(), ["C1"]);
    b.apply(&mv).unwrap();
    assert_eq!(b.design().placement.as_ref().unwrap().footprints.iter().find(|f| f.id == "C1").unwrap().at, Point { x: mm(51.0), y: mm(40.0) });
    assert_eq!(conflicts(&b, &["C1"]), [("C1".to_string(), vec!["J1".to_string()])]);
    assert_eq!(conflicts(&b, &["J1"]), [("J1".to_string(), vec!["C1".to_string()])]);

    // C2 over C1 as well: each lists the others it overlaps, sorted
    b.apply(&Cmd::MoveTo { part: "C2".into(), x: mm(51.5), y: mm(40.0) }).unwrap();
    assert_eq!(conflicts(&b, &["C2"]), [("C2".to_string(), vec!["C1".to_string(), "J1".to_string()])]);

    // the real (off-centre) courtyard decides: just left of J1's courtyard (x 45.32) is clear, though the box symmetric about its origin (x 43.78..) is not
    b.apply(&Cmd::MoveTo { part: "C1".into(), x: mm(44.0), y: mm(20.0) }).unwrap();
    assert!(conflicts(&b, &["C1"]).is_empty());

    // a part on the other side has its courtyard on B.CrtYd: no conflict with a front courtyard (`GetCourtyard( F_CrtYd )` vs `B_CrtYd`)
    b.apply(&Cmd::MoveTo { part: "C1".into(), x: mm(51.0), y: mm(30.0) }).unwrap();
    b.apply(&Cmd::Flip { part: "C1".into() }).unwrap();
    assert_eq!(b.design().placement.as_ref().unwrap().footprints.iter().find(|f| f.id == "C1").unwrap().side, Side::Bottom);
    assert!(conflicts(&b, &["C1"]).is_empty());
}

#[test]
fn a_turn_and_move_exactly_report_their_conflicts_too() {
    let m = model();
    let mut b = board(&m);
    // J1 turned a quarter about its pin 1 (KiCad's +90 is counter-clockwise on screen): its courtyard swings over to one side of (50, 20). C1 is put first on
    // each side in turn, so one of them holds the conflict and the other does not.
    b.apply(&Cmd::MoveTo { part: "C1".into(), x: mm(80.0), y: mm(18.0) }).unwrap();
    b.apply(&Cmd::MoveTo { part: "C2".into(), x: mm(20.0), y: mm(18.0) }).unwrap();
    assert!(conflicts(&b, &["J1"]).is_empty());
    let turn = Cmd::Rotate { part: "J1".into(), quarter_turns: 1 };
    assert_eq!(turn.moved_footprints(), ["J1"]);
    b.apply(&turn).unwrap();
    let hit = conflicts(&b, &["J1"]);
    assert_eq!(hit.len(), 1, "{hit:?}");
    assert_eq!(hit[0].1.len(), 1, "one of the chips, on the side the courtyard swung to: {hit:?}");

    // Move Exactly of both chips far away clears it; the conflicts are the moved parts'
    let exact = Cmd::MoveExact { parts: vec!["C1".into(), "C2".into()], dx: Nm::ZERO, dy: mm(60.0), rotate_millideg: 0, pivot: None };
    assert_eq!(exact.moved_footprints(), ["C1", "C2"]);
    b.apply(&exact).unwrap();
    assert!(conflicts(&b, &["C1", "C2", "J1"]).is_empty());
    // and back onto it again
    b.apply(&Cmd::MoveExact { parts: vec!["C1".into(), "C2".into()], dx: Nm::ZERO, dy: mm(-60.0), rotate_millideg: 0, pivot: None }).unwrap();
    assert_eq!(conflicts(&b, &["C1", "C2"]).len(), 1);

    // a batch reports every footprint it moved, once; a command that moves no footprint reports none
    let batch = Cmd::Batch { cmds: vec![Cmd::MoveTo { part: "C1".into(), x: mm(1.0), y: mm(1.0) }, Cmd::Rotate { part: "C1".into(), quarter_turns: 1 }, Cmd::Nudge { part: "C2".into(), dir: crate::Dir::East, steps: 1 }] };
    assert_eq!(batch.moved_footprints(), ["C1", "C2"]);
    assert!(Cmd::AddNet { name: "N".into() }.moved_footprints().is_empty());
    // an id that is no placed footprint is skipped
    assert!(conflicts(&b, &["shp_1", "R99"]).is_empty());
}

fn pose(b: &Board, r: &str) -> (Point, u32) {
    let f = b.design().placement.as_ref().unwrap().footprints.iter().find(|f| f.id == r).unwrap();
    (f.at, f.rot)
}

#[test]
fn move_exactly_turns_a_part_half_a_turn_about_its_own_origin_and_about_a_pivot() {
    // dog-board-todo "To reproduce" 2: `move_exact` with `rotate_millideg` once left C3 at rot 0 instead of 180. Not reproduced: the angle is added to the
    // part's own (`EDIT_TOOL::MoveExact`: `boardItem->Rotate( .., angle )`, relative like KiCad's dialog), so a part already at 180 ends at 0.
    let m = model();
    let mut b = board(&m);
    let half = |parts: &[&str], pivot: Option<Point>| Cmd::MoveExact { parts: parts.iter().map(|p| p.to_string()).collect(), dx: Nm::ZERO, dy: Nm::ZERO, rotate_millideg: 180_000, pivot };

    // about its own origin: the position stays, the rotation goes 0 -> 180
    b.apply(&half(&["C1"], None)).unwrap();
    assert_eq!(pose(&b, "C1"), (Point { x: mm(20.0), y: mm(20.0) }, 180_000));
    // the same call again adds another half turn: back to 0
    b.apply(&half(&["C1"], None)).unwrap();
    assert_eq!(pose(&b, "C1"), (Point { x: mm(20.0), y: mm(20.0) }, 0));

    // about a pivot: the position goes round it, the rotation goes 0 -> 180
    b.apply(&half(&["C2"], Some(Point { x: mm(70.0), y: mm(70.0) }))).unwrap();
    assert_eq!(pose(&b, "C2"), (Point { x: mm(60.0), y: mm(60.0) }, 180_000));

    // with a move as well, and from a quarter turn: 90 -> 270
    b.apply(&Cmd::Rotate { part: "C1".into(), quarter_turns: 1 }).unwrap();
    b.apply(&Cmd::MoveExact { parts: vec!["C1".into()], dx: mm(1.0), dy: mm(2.0), rotate_millideg: 180_000, pivot: None }).unwrap();
    assert_eq!(pose(&b, "C1"), (Point { x: mm(21.0), y: mm(22.0) }, 270_000));

    // read from the studio's JSON (`/api/cmd`'s `cmd`), as the placement script sent it
    let cmd: Cmd = serde_json::from_value(serde_json::json!({ "op": "move_exact", "parts": ["C2"], "dx": 0, "dy": 0, "rotate_millideg": 180000, "pivot": null })).unwrap();
    b.apply(&cmd).unwrap();
    assert_eq!(pose(&b, "C2").1, 0, "180 + 180");
    b.apply(&cmd).unwrap();
    assert_eq!(pose(&b, "C2"), (Point { x: mm(60.0), y: mm(60.0) }, 180_000));
}
