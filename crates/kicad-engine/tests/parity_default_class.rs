//! The DRC's "Test for parity between PCB and schematic" judges the board by the board's own Default class (dog-board-todo 19). The parity test writes the
//! schematic, and with it the project file's net classes (`project_net_classes`); KiCad keeps one project file for both, so the Default class there carries the
//! board's clearance, and a gap the board allows stays allowed. Skipped when kicad-cli is not installed.

use eda_kicad::import_kicad_pcb;
use eda_kicad_engine::{drc_with, find_cli, DrcOptions};
use eda_model::ir::{Nm, SchematicSection};
use eda_model::NetClass;

/// Two 0.15 mm tracks of two nets, their edges 0.17 mm apart: inside KiCad's own Default clearance (0.2 mm), outside a 0.15 mm one.
const BOARD: &str = r#"(kicad_pcb (version 20241229) (generator "pcbnew") (generator_version "9.0")
  (general (thickness 1.6) (legacy_teardrops no))
  (paper "A4")
  (layers (0 "F.Cu" signal) (2 "B.Cu" signal) (1 "F.Mask" user) (3 "B.Mask" user) (25 "Edge.Cuts" user))
  (setup (pad_to_mask_clearance 0))
  (net 0 "")
  (net 1 "A")
  (net 2 "B")
  (gr_rect (start 0 0) (end 30 20) (stroke (width 0.1) (type solid)) (fill no) (layer "Edge.Cuts") (uuid "00000000-0000-0000-0000-0000000000e1"))
  (segment (start 5 10) (end 25 10) (width 0.15) (layer "F.Cu") (net 1) (uuid "00000000-0000-0000-0000-0000000000a1"))
  (segment (start 5 10.32) (end 25 10.32) (width 0.15) (layer "F.Cu") (net 2) (uuid "00000000-0000-0000-0000-0000000000a2"))
)"#;

/// The DRC of `design` with and without the parity test: no clearance error, and the schematic's project carries the board's Default numbers.
fn holds_with_and_without_parity(design: &eda_model::ir::Design, model: &eda_model::ConstraintModel, work: &std::path::Path, what: &str) {
    for parity in [false, true] {
        let report = drc_with(design, model, work, DrcOptions { schematic_parity: parity, ..Default::default() }).expect("kicad-cli runs the DRC");
        let clearance: Vec<&str> = report.violations.iter().filter(|v| v.kind == "clearance").map(|v| v.description.as_str()).collect();
        assert!(clearance.is_empty(), "{what}, parity {parity}: the board's 0.15 mm Default class allows a 0.17 mm gap, kicad-cli said {clearance:?}");
        if parity {
            let pro: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(work.join("board.kicad_pro")).unwrap()).unwrap();
            let default = pro["net_settings"]["classes"].as_array().and_then(|c| c.iter().find(|c| c["name"] == "Default")).cloned().expect("the schematic's project names the Default class");
            assert_eq!((default["clearance"].as_f64(), default["track_width"].as_f64()), (Some(0.15), Some(0.15)), "{what}: the board's numbers: {default}");
        }
    }
}

#[test]
fn a_015_mm_default_class_holds_with_and_without_the_parity_test() {
    if find_cli().is_none() {
        eprintln!("kicad-cli not found; skipping");
        return;
    }
    let (mut design, mut model, _) = import_kicad_pcb(BOARD).expect("import");
    model.board.clearance = Nm::new(150_000);
    model.board.track_width = Nm::new(150_000);
    // the parity test needs a schematic to write beside the board
    design.schematic = Some(SchematicSection::default());
    let work = std::env::temp_dir().join(format!("eda_parity_default_class_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    // the classes in the board file (`(net_class ..)` blocks)
    holds_with_and_without_parity(&design, &model, &work, "classes in the board file");
    // the classes in the project file only (a net in two classes, `net_classes_in_project`), as on the dog board: the board file's Default block is gone, and
    // the Default numbers are the project's alone
    let class = |name: &str| NetClass { name: name.into(), nets: vec!["A".into()], track_width: None, clearance: None, via_diameter: None, via_drill: None, microvia_diameter: None, microvia_drill: None, diff_pair_width: None, diff_pair_gap: None, diff_pair_via_gap: None, priority: 0 };
    model.board.net_classes = vec![class("first"), class("second")];
    holds_with_and_without_parity(&design, &model, &work, "classes in the project file");
    // and the board is judged at all: at KiCad's own 0.2 mm the gap is an error
    model.board.clearance = Nm::new(200_000);
    let report = drc_with(&design, &model, &work, DrcOptions { schematic_parity: true, ..Default::default() }).expect("kicad-cli runs the DRC");
    assert!(report.violations.iter().any(|v| v.kind == "clearance"), "a 0.2 mm Default class: {:?}", report.violations.iter().map(|v| &v.kind).collect::<Vec<_>>());
    let _ = std::fs::remove_dir_all(&work);
}
