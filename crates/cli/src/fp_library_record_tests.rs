//! A library footprint on the board whole (UI-LEFT PP5, PP14, FF4), through a board directory and its library tables: Place Footprint, Update Footprint from Library
//! and Change Footprint give the board's footprint the library's pads' layer sets, die lengths and properties, its description, tags, private layers, jumper groups and
//! margins, its pad with no copper, its dimension, table and zone, so the board file says what the library's does and Compare with Library finds nothing; the dimension,
//! the table and the zone are drawn and moved, turned and flipped with the footprint; Ctrl+E's copy shows all of it and Update Footprint on Board puts back what was
//! drawn or edited there.

use super::tests::scratch;
use super::{load, step};
use eda_model::ir::{BoardFootprintCopy, Point};
use eda_model::units::{mm, Nm};
use eda_ops::fp_editor::FpEditorCmd;
use eda_ops::fp_items::{FpItem, FpItemCmd};
use eda_ops::{Cmd, ExchangeOptions, FlipDirection};
use std::path::{Path, PathBuf};

/// `Lib:Kept`: what a board footprint used to lose of its library's -- an SMD pad with no paste, a pad with a die length and a fabrication property, a paste-only pad,
/// the description, tags, a Datasheet, private layers, jumper groups and margins, a dimension, a table and a keepout.
const KEPT: &str = r#"(footprint "Kept" (version 20241229) (generator "pcbnew") (layer "F.Cu")
  (descr "a kept footprint") (tags "kept test")
  (property "Reference" "REF**" (at 0 -3 0) (layer "F.SilkS") (effects (font (size 1 1) (thickness 0.15))))
  (property "Value" "Kept" (at 0 3 0) (layer "F.Fab") (effects (font (size 1 1) (thickness 0.15))))
  (property "Datasheet" "kept.pdf" (at 0 0 0) (layer "F.Fab") (hide yes) (effects (font (size 1.27 1.27))))
  (attr smd)
  (private_layers "User.1")
  (jumper_pad_groups ("1" "2"))
  (solder_mask_margin 0.05) (solder_paste_margin -0.03) (clearance 0.3)
  (fp_line (start -2 -2) (end 2 -2) (stroke (width 0.12) (type solid)) (layer "F.SilkS"))
  (fp_rect (start -2.5 -2.5) (end 2.5 2.5) (stroke (width 0.05) (type solid)) (fill none) (layer "F.CrtYd"))
  (dimension (type aligned) (layer "F.Fab") (pts (xy -1 2) (xy 1 2)) (height 1) (format (prefix "") (suffix "") (units 2) (units_format 1) (precision 2)) (style (thickness 0.1) (arrow_length 1.27) (text_position_mode 0) (extension_height 0.58642) (extension_offset 0.5) keep_text_aligned))
  (table (column_count 1) (layer "F.Fab") (border (external yes) (header yes) (stroke (width 0.1) (type solid))) (separators (rows yes) (cols yes) (stroke (width 0.1) (type solid))) (column_widths 3) (row_heights 1.5)
    (cells (table_cell "T" (start -1.5 -1) (end 1.5 0.5) (margins 0.2 0.2 0.2 0.2) (span 1 1) (layer "F.Fab") (effects (font (size 1 1) (thickness 0.15)) (justify left top)))))
  (pad "1" smd roundrect (at -1 0) (size 1 1) (layers "F.Cu" "F.Mask") (roundrect_rratio 0.25) (property pad_prop_heatsink) (die_length 0.5))
  (pad "2" smd rect (at 1 0) (size 1 1) (layers "F.Cu" "F.Paste" "F.Mask"))
  (pad "" smd rect (at 0 1) (size 0.5 0.5) (layers "F.Paste"))
  (zone (net 0) (net_name "") (layer "F.Cu") (hatch edge 0.5) (connect_pads (clearance 0)) (min_thickness 0.25) (keepout (tracks not_allowed) (vias not_allowed) (pads allowed) (copperpour not_allowed) (footprints allowed)) (fill (thermal_gap 0.5) (thermal_bridge_width 0.5)) (polygon (pts (xy -3 3) (xy 3 3) (xy 3 4) (xy -3 4))))
)"#;

/// A board of one footprint, U1 (`Lib:Logo`, two plain pads) at (50, 40), imported as a KiCad board is; the library `Lib` in its tables holds `Logo` and `Kept`.
fn board(name: &str) -> PathBuf {
    let dir = scratch(name);
    let text = r#"(kicad_pcb (version 20241229) (generator "pcbnew") (generator_version "9.0")
  (general (thickness 1.6) (legacy_teardrops no))
  (paper "A4")
  (layers (0 "F.Cu" signal) (2 "B.Cu" signal) (1 "F.Mask" user) (3 "B.Mask" user) (13 "F.Paste" user) (15 "B.Paste" user) (5 "F.SilkS" user) (7 "B.SilkS" user) (35 "F.Fab" user) (37 "B.Fab" user) (31 "F.CrtYd" user) (29 "B.CrtYd" user) (25 "Edge.Cuts" user) (39 "User.1" user))
  (setup (pad_to_mask_clearance 0))
  (net 0 "")
  (gr_rect (start 0 0) (end 100 80) (stroke (width 0.1) (type solid)) (fill no) (layer "Edge.Cuts") (uuid "00000000-0000-0000-0000-0000000000e1"))
  (footprint "Lib:Logo" (layer "F.Cu") (uuid "00000000-0000-0000-0000-000000000011") (at 50 40 0)
    (property "Reference" "U1" (at 0 -6 0) (layer "F.SilkS") (uuid "00000000-0000-0000-0000-000000000012") (effects (font (size 1 1) (thickness 0.15))))
    (property "Value" "Logo" (at 0 6 0) (layer "F.Fab") (uuid "00000000-0000-0000-0000-000000000013") (effects (font (size 1 1) (thickness 0.15))))
    (attr smd)
    (pad "1" smd rect (at -1 0) (size 1 1) (layers "F.Cu" "F.Paste" "F.Mask") (uuid "00000000-0000-0000-0000-000000000019"))
    (pad "2" smd rect (at 1 0) (size 1 1) (layers "F.Cu" "F.Paste" "F.Mask") (uuid "00000000-0000-0000-0000-00000000001a"))
  )
)"#;
    let file = dir.join("logo.kicad_pcb");
    std::fs::write(&file, text).unwrap();
    let out = dir.join("board");
    crate::import_kicad::run(&[file.display().to_string(), "-o".into(), out.display().to_string()]).unwrap();
    let lib = out.join("libs").join("Lib.pretty");
    std::fs::create_dir_all(&lib).unwrap();
    std::fs::write(lib.join("Kept.kicad_mod"), KEPT).unwrap();
    // `Logo` as the library has it now: the pads, the dimension, the table and the keepout of `Kept` (an update brings them)
    std::fs::write(lib.join("Logo.kicad_mod"), KEPT.replace("(footprint \"Kept\"", "(footprint \"Logo\"").replace("\"Value\" \"Kept\"", "\"Value\" \"Logo\"")).unwrap();
    assert_eq!(crate::library_tables::add_library(&out, br#"{"kind":"footprint","path":"${KIPRJMOD}/libs/Lib.pretty"}"#)["ok"], true);
    out
}

/// The derived board file.
fn pcb(dir: &Path) -> String {
    let (_, design, model) = load(dir).unwrap();
    eda_kicad::export_kicad_pcb(&design, &model, &eda_kicad::ExportMeta { date: "2026-11-06", title: "kept" }).unwrap()
}

/// The `(footprint ..)` of `reference` in the board file `pcb`.
fn footprint_of<'a>(pcb: &'a str, reference: &str) -> &'a str {
    let at = pcb.find(&format!("(property \"Reference\" \"{reference}\"")).expect("the footprint");
    let start = pcb[..at].rfind("(footprint ").unwrap();
    let mut depth = 0i32;
    let mut in_str = false;
    let mut prev = ' ';
    for (i, c) in pcb[start..].char_indices() {
        match c {
            '"' if prev != '\\' => in_str = !in_str,
            '(' if !in_str => depth += 1,
            ')' if !in_str => {
                depth -= 1;
                if depth == 0 {
                    return &pcb[start..start + i + 1];
                }
            }
            _ => {}
        }
        prev = c;
    }
    &pcb[start..]
}

/// What the board file says of the footprint that the library's says too.
fn assert_library_kept(fp: &str, what: &str) {
    let pad1 = fp.split("(pad ").find(|p| p.starts_with("\"1\"")).expect("pad 1");
    assert!(pad1.contains("(layers \"F.Cu\" \"F.Mask\")"), "{what}: a pad with no paste is written with none: {pad1}");
    assert!(pad1.contains("(property pad_prop_heatsink)") && pad1.contains("(die_length 0.5)"), "{what}: the pad's fabrication property and die length: {pad1}");
    assert!(fp.contains("(layers \"F.Paste\")"), "{what}: the paste-only pad");
    for form in ["(descr \"a kept footprint\")", "(tags \"kept test\")", "(private_layers \"User.1\")", "(jumper_pad_groups", "(solder_mask_margin 0.05)", "(solder_paste_margin -0.03)", "(clearance 0.3)"] {
        assert!(fp.contains(form), "{what}: {form}\n{fp}");
    }
    assert_eq!((fp.matches("(dimension").count(), fp.matches("(table ").count(), fp.matches("(zone").count() - fp.matches("(zone_connect").count()), (1, 1, 1), "{what}: the dimension, the table and the keepout\n{fp}");
}

/// Compare with Library's lines for `reference` (`/api/exchange_plan` of an update).
fn differences(dir: &Path, reference: &str) -> Vec<String> {
    let plan = crate::fp_assign_api::exchange_plan(dir, format!(r#"{{"references":["{reference}"],"footprint":null}}"#).as_bytes());
    plan["entries"][0]["lines"].as_array().map(|a| a.iter().map(|l| l.as_str().unwrap_or_default().to_string()).collect()).unwrap_or_else(|| panic!("{plan}"))
}

/// The first point of the outline of `reference`'s zone on the board.
fn zone_corner(dir: &Path, reference: &str) -> Point {
    let (_, design, _) = load(dir).unwrap();
    let z = design.routing.as_ref().unwrap().zones.iter().find(|z| z.parent_footprint.as_deref() == Some(reference)).expect("the footprint's zone");
    z.outline[0]
}

#[test]
fn a_footprint_placed_from_a_library_keeps_what_the_library_says_and_its_zone_follows_it() {
    let dir = board("pp5_place");
    step(&dir, Cmd::PlaceFootprint { footprint: "Lib:Kept".into(), at: Point { x: mm(70.0), y: mm(40.0) }, reference: "K1".into(), value: String::new(), definition: None }, false, "test").unwrap();
    let text = pcb(&dir);
    assert_library_kept(footprint_of(&text, "K1"), "placed");
    let pad1 = footprint_of(&text, "K1").split("(pad ").find(|p| p.starts_with("\"1\"")).unwrap().to_string();
    assert!(pad1.contains("(pintype \"passive\")"), "the pad takes its pin's type, as a footprint made here does: {pad1}");
    assert_eq!(differences(&dir, "K1"), Vec::<String>::new(), "Compare with Library finds nothing");

    // the state draws the dimension and the table with the footprint, in board space
    let job: std::sync::Arc<std::sync::Mutex<String>> = Default::default();
    let state = crate::studio::state(&dir, &job, crate::text_vars_json::clock_of("/api/state")).unwrap();
    let items = state["parts"].as_array().unwrap().iter().find(|p| p["ref"] == "K1").unwrap()["items"].clone();
    assert_eq!((items["dimensions"].as_array().map(Vec::len), items["tables"].as_array().map(Vec::len)), (Some(1), Some(1)), "{items}");
    assert_eq!(items["dimensions"][0]["start"][0], mm(69.0).get(), "at the footprint's place");
    assert!(items["tables"][0]["id"].as_str().unwrap().starts_with("K1~tbl_"));

    // the keepout is where the footprint puts it, and goes with it: a move, a turn, a flip
    assert_eq!(zone_corner(&dir, "K1"), Point { x: mm(67.0), y: mm(43.0) });
    step(&dir, Cmd::MoveItems { ids: vec!["K1".into()], dx: mm(5.0), dy: mm(0.0) }, false, "test").unwrap();
    assert_eq!(zone_corner(&dir, "K1"), Point { x: mm(72.0), y: mm(43.0) });
    step(&dir, Cmd::RotateItems { ids: vec!["K1".into()], pivot: Point { x: mm(75.0), y: mm(40.0) }, angle_millideg: 90_000 }, false, "test").unwrap();
    assert_eq!(zone_corner(&dir, "K1"), Point { x: mm(72.0), y: mm(37.0) }, "a quarter turn clockwise on the screen about the footprint");
    step(&dir, Cmd::FlipItems { ids: vec!["K1".into()], pivot: Point { x: mm(75.0), y: mm(40.0) }, direction: FlipDirection::LeftRight }, false, "test").unwrap();
    let (_, design, _) = load(&dir).unwrap();
    let z = design.routing.as_ref().unwrap().zones.iter().find(|z| z.parent_footprint.as_deref() == Some("K1")).unwrap();
    assert_eq!((z.outline[0], z.layer.as_str()), (Point { x: mm(78.0), y: mm(37.0) }, "B.Cu"), "mirrored and on the back");
    // the file has the turned and flipped footprint's dimension and table, and kicad's pads still have no paste where the library has none
    let text = pcb(&dir);
    let fp = footprint_of(&text, "K1");
    assert!(fp.contains("(layers \"B.Cu\" \"B.Mask\")"), "{fp}");
    assert_eq!(differences(&dir, "K1"), Vec::<String>::new(), "flipped and turned, still the library's");
}

#[test]
fn update_and_change_footprint_take_the_librarys_pads_record_items_and_zone() {
    let dir = board("pp5_exchange");
    // the board's Logo has paste on both pads and none of the rest: Compare with Library says so
    let before = differences(&dir, "U1");
    assert!(before.iter().any(|l| l.contains("layers differ")), "{before:?}");
    step(&dir, Cmd::ExchangeFootprints { references: vec!["U1".into()], footprint: None, options: ExchangeOptions::update(), library: Default::default(), library_items: Default::default() }, false, "test").unwrap();
    assert_library_kept(footprint_of(&pcb(&dir), "U1"), "updated");
    assert_eq!(differences(&dir, "U1"), Vec::<String>::new(), "after the update Compare with Library finds nothing");
    assert_eq!(zone_corner(&dir, "U1"), Point { x: mm(47.0), y: mm(43.0) });

    // Change Footprint to Kept: the same, the zone the new footprint's (one, not two)
    step(&dir, Cmd::ExchangeFootprints { references: vec!["U1".into()], footprint: Some("Lib:Kept".into()), options: ExchangeOptions::change(), library: Default::default(), library_items: Default::default() }, false, "test").unwrap();
    assert_library_kept(footprint_of(&pcb(&dir), "U1"), "changed");
    let (_, design, _) = load(&dir).unwrap();
    assert_eq!(design.routing.as_ref().unwrap().zones.iter().filter(|z| z.parent_footprint.as_deref() == Some("U1")).count(), 1);
}

#[test]
fn ctrl_e_shows_the_footprints_record_and_items_and_update_on_board_puts_back_what_was_drawn_and_edited() {
    let dir = board("ff4_copy");
    step(&dir, Cmd::PlaceFootprint { footprint: "Lib:Kept".into(), at: Point { x: mm(70.0), y: mm(40.0) }, reference: "K1".into(), value: String::new(), definition: None }, false, "test").unwrap();
    step(&dir, Cmd::FpEditor(FpEditorCmd::OpenFromBoard { reference: "K1".into() }), false, "test").unwrap();
    let key = BoardFootprintCopy::key_of("K1");
    let (_, design, _) = load(&dir).unwrap();
    let copy = design.footprint_library.as_ref().unwrap().by_name(&key).unwrap().clone();
    assert_eq!((copy.items.dimensions.len(), copy.items.tables.len(), copy.items.zones.len()), (1, 1, 1), "the copy shows the dimension, the table and the keepout");
    assert_eq!(copy.items.zones[0].outline[0], Point { x: mm(-3.0), y: mm(3.0) }, "in the footprint's frame");
    assert_eq!((copy.description.as_str(), copy.keywords.as_str()), ("a kept footprint", "kept test"));
    assert_eq!(copy.datasheet.as_ref().and_then(|d| d.text.as_deref()), Some("kept.pdf"));
    assert_eq!((copy.settings.private_layers.clone(), copy.settings.jumper_pad_groups.clone()), (vec!["User.1".to_string()], vec![vec!["1".to_string(), "2".to_string()]]));

    // a second dimension and a second keepout drawn in the copy, its description, keywords, Datasheet, private layers and jumper groups edited
    let mut dim = copy.items.dimensions[0].clone();
    dim.id = String::new();
    dim.start.y = mm(-1.5);
    dim.end.y = mm(-1.5);
    step(&dir, Cmd::FpItem(FpItemCmd::Add { footprint: key.clone(), item: FpItem::Dimension(dim) }), false, "test").unwrap();
    let mut zone = copy.items.zones[0].clone();
    zone.id = String::new();
    zone.outline.iter_mut().for_each(|p| p.y = -p.y);
    step(&dir, Cmd::FpItem(FpItemCmd::Add { footprint: key.clone(), item: FpItem::Zone(zone) }), false, "test").unwrap();
    // (Footprint Properties' General tab and its settings, as the dialog sends them: `edit_footprint_properties` and `fp_editor set_settings`)
    let now = load(&dir).unwrap().1.footprint_library.unwrap().by_name(&key).unwrap().clone();
    let mut datasheet = now.datasheet.clone().unwrap();
    datasheet.text = Some("edited.pdf".into());
    let general = Cmd::EditFootprintProperties {
        name: key.clone(),
        description: "edited in the copy".into(),
        keywords: "edited".into(),
        attributes: now.attributes,
        reference_visible: now.reference_visible,
        value_visible: now.value_visible,
        model: now.model.clone(),
        models3d: None,
        zone_connection: now.zone_connection,
        reference: None,
        value: None,
        fields: None,
        datasheet: Some(datasheet),
        description_field: None,
    };
    let settings = eda_model::fp_settings::FootprintSettings { private_layers: vec!["User.2".into()], jumper_pad_groups: Vec::new(), ..now.settings.clone() };
    step(&dir, Cmd::Batch { cmds: vec![general, Cmd::FpEditor(FpEditorCmd::SetSettings { footprint: key.clone(), settings })] }, false, "test").unwrap();
    step(&dir, Cmd::FpEditor(FpEditorCmd::SaveToBoard { footprint: key }), false, "test").unwrap();

    let text = pcb(&dir);
    let fp = footprint_of(&text, "K1");
    assert_eq!((fp.matches("(dimension").count(), fp.matches("(table ").count(), fp.matches("(zone").count() - fp.matches("(zone_connect").count()), (2, 1, 2), "{fp}");
    for form in ["(descr \"edited in the copy\")", "(tags \"edited\")", "(private_layers \"User.2\")", "(property \"Datasheet\" \"edited.pdf\""] {
        assert!(fp.contains(form), "{form}\n{fp}");
    }
    assert!(!fp.contains("(jumper_pad_groups") && !fp.contains("kept.pdf"), "{fp}");
    let pad1 = fp.split("(pad ").find(|p| p.starts_with("\"1\"")).unwrap();
    assert!(pad1.contains("(layers \"F.Cu\" \"F.Mask\")"), "the pads' facts stay: {pad1}");
}

/// UI-LEFT-3 F3-11: Ctrl+E of a footprint on the back, turned, brings everything to the front at no angle (`LoadFootprintFromBoard`: `Flip` when it is not on F.Cu,
/// then `SetOrientation( ANGLE_0 )`), its zones with the rest: the copy is the library footprint's frame, item for item.
#[test]
fn ctrl_e_of_a_turned_footprint_on_the_back_shows_its_zones_at_the_front_with_the_rest() {
    let dir = board("f311_back");
    step(&dir, Cmd::PlaceFootprint { footprint: "Lib:Kept".into(), at: Point { x: mm(70.0), y: mm(40.0) }, reference: "K1".into(), value: String::new(), definition: None }, false, "test").unwrap();
    step(&dir, Cmd::RotateItems { ids: vec!["K1".into()], pivot: Point { x: mm(70.0), y: mm(40.0) }, angle_millideg: 30_000 }, false, "test").unwrap();
    step(&dir, Cmd::FlipItems { ids: vec!["K1".into()], pivot: Point { x: mm(70.0), y: mm(40.0) }, direction: FlipDirection::LeftRight }, false, "test").unwrap();
    let (_, design, _) = load(&dir).unwrap();
    let z = design.routing.as_ref().unwrap().zones.iter().find(|z| z.parent_footprint.as_deref() == Some("K1")).unwrap();
    assert_eq!(z.layer, "B.Cu", "the keepout went to the back with the footprint");
    step(&dir, Cmd::FpEditor(FpEditorCmd::OpenFromBoard { reference: "K1".into() }), false, "test").unwrap();
    let key = BoardFootprintCopy::key_of("K1");
    let (_, design, _) = load(&dir).unwrap();
    let copy = design.footprint_library.as_ref().unwrap().by_name(&key).unwrap().clone();
    let near = |a: Point, b: Point| (a.x.get() - b.x.get()).abs() <= 2 && (a.y.get() - b.y.get()).abs() <= 2;
    let zone = &copy.items.zones[0];
    assert_eq!(zone.layer, "F.Cu", "the keepout at the front, as the footprint");
    let want = [(-3.0, 3.0), (3.0, 3.0), (3.0, 4.0), (-3.0, 4.0)].map(|(x, y)| Point { x: mm(x), y: mm(y) });
    assert!(zone.outline.iter().zip(want).all(|(a, b)| near(*a, b)), "the library's outline: {:?}", zone.outline);
    let pad1 = copy.pads.iter().find(|p| p.number == "1").unwrap();
    assert!(near(pad1.at, Point { x: mm(-1.0), y: mm(0.0) }), "pad 1 where the library has it: {:?}", pad1.at);
    let dim = &copy.items.dimensions[0];
    assert!(near(dim.start, Point { x: mm(-1.0), y: mm(2.0) }) && dim.layer == "F.Fab", "the dimension too: {:?} {}", dim.start, dim.layer);
}

/// UI-LEFT-3 F3-11: a footprint group holding a field (`PCB_FIELD` is groupable) keeps it in Ctrl+E's copy, and Update Footprint on Board writes it back in the group.
#[test]
fn a_footprint_group_keeps_its_field_through_ctrl_e_and_update_on_board() {
    let dir = scratch("f311_group_field");
    let text = r#"(kicad_pcb (version 20241229) (generator "pcbnew") (generator_version "9.0")
  (general (thickness 1.6) (legacy_teardrops no))
  (paper "A4")
  (layers (0 "F.Cu" signal) (2 "B.Cu" signal) (1 "F.Mask" user) (3 "B.Mask" user) (5 "F.SilkS" user) (7 "B.SilkS" user) (35 "F.Fab" user) (37 "B.Fab" user) (31 "F.CrtYd" user) (29 "B.CrtYd" user) (25 "Edge.Cuts" user))
  (setup (pad_to_mask_clearance 0))
  (net 0 "")
  (gr_rect (start 0 0) (end 100 80) (stroke (width 0.1) (type solid)) (fill no) (layer "Edge.Cuts") (uuid "00000000-0000-0000-0000-0000000000e1"))
  (footprint "Lib:Logo" (layer "F.Cu") (uuid "00000000-0000-0000-0000-000000000011") (at 50 40 0)
    (property "Reference" "U1" (at 0 -6 0) (layer "F.SilkS") (uuid "00000000-0000-0000-0000-000000000012") (effects (font (size 1 1) (thickness 0.15))))
    (property "Value" "Logo" (at 0 6 0) (layer "F.Fab") (uuid "00000000-0000-0000-0000-000000000013") (effects (font (size 1 1) (thickness 0.15))))
    (attr smd)
    (fp_line (start -2 -2) (end 2 -2) (stroke (width 0.12) (type solid)) (layer "F.SilkS") (uuid "00000000-0000-0000-0000-000000000014"))
    (pad "1" smd rect (at -1 0) (size 1 1) (layers "F.Cu" "F.Paste" "F.Mask") (uuid "00000000-0000-0000-0000-000000000019"))
    (pad "2" smd rect (at 1 0) (size 1 1) (layers "F.Cu" "F.Paste" "F.Mask") (uuid "00000000-0000-0000-0000-00000000001a"))
    (group "G" (uuid "00000000-0000-0000-0000-0000000000f1") (members "00000000-0000-0000-0000-000000000012" "00000000-0000-0000-0000-000000000014" "00000000-0000-0000-0000-000000000019"))
  )
)"#;
    let file = dir.join("group.kicad_pcb");
    std::fs::write(&file, text).unwrap();
    let out = dir.join("board");
    crate::import_kicad::run(&[file.display().to_string(), "-o".into(), out.display().to_string()]).unwrap();
    step(&out, Cmd::FpEditor(FpEditorCmd::OpenFromBoard { reference: "U1".into() }), false, "test").unwrap();
    let key = BoardFootprintCopy::key_of("U1");
    let (_, design, _) = load(&out).unwrap();
    let copy = design.footprint_library.as_ref().unwrap().by_name(&key).unwrap().clone();
    assert_eq!(copy.items.groups.len(), 1, "{:?}", copy.items.groups);
    let members = &copy.items.groups[0].member_ids;
    assert!(members.iter().any(|m| m == "field:Reference"), "the Reference stays in the group: {members:?}");
    assert_eq!(members.len(), 3, "the field, the line and the pad: {members:?}");
    // nothing edited: Update Footprint on Board writes the group back with its three members
    step(&out, Cmd::FpEditor(FpEditorCmd::SaveToBoard { footprint: key }), false, "test").unwrap();
    let text = pcb(&out);
    let fp = footprint_of(&text, "U1");
    let group = &fp[fp.find("(group").expect("the group")..];
    let reference = &fp[fp.find("(property \"Reference\"").unwrap()..];
    let uuid = &reference[reference.find("(uuid \"").unwrap() + 7..];
    let uuid = &uuid[..uuid.find('"').unwrap()];
    assert!(group.contains(uuid), "the Reference's uuid ({uuid}) among the members: {group}");
    let members_text = &group[group.find("(members").unwrap()..];
    assert_eq!(members_text[..members_text.find(')').unwrap()].matches('"').count(), 6, "three members: {members_text}");
}

/// UI-LEFT-3 F3-12: a library footprint's zone drawn with an arc keeps it on the board (the board's footprint is a clone of the library's), where the footprint puts it
/// and as it turns and flips; Ctrl+E's copy has it in the footprint's frame, the copy's Move takes it along, and Update Footprint on Board puts it back.
#[test]
fn a_footprint_zones_arc_goes_onto_the_board_into_ctrl_e_and_back() {
    let dir = board("f312_arcs");
    let arcs = KEPT
        .replace("(footprint \"Kept\"", "(footprint \"Arcs\"")
        .replace("(polygon (pts (xy -3 3) (xy 3 3) (xy 3 4) (xy -3 4)))", "(polygon (pts (xy -3 3) (xy 3 3) (arc (start 3 4) (mid 0 5) (end -3 4))))");
    std::fs::write(dir.join("libs").join("Lib.pretty").join("Arcs.kicad_mod"), arcs).unwrap();
    step(&dir, Cmd::PlaceFootprint { footprint: "Lib:Arcs".into(), at: Point { x: mm(70.0), y: mm(40.0) }, reference: "K1".into(), value: String::new(), definition: None }, false, "test").unwrap();
    let fp = pcb(&dir);
    assert!(footprint_of(&fp, "K1").contains("(arc (start 73 44) (mid 70 45) (end 67 44))"), "the arc where the footprint puts it: {}", footprint_of(&fp, "K1"));
    step(&dir, Cmd::RotateItems { ids: vec!["K1".into()], pivot: Point { x: mm(70.0), y: mm(40.0) }, angle_millideg: 90_000 }, false, "test").unwrap();
    step(&dir, Cmd::FlipItems { ids: vec!["K1".into()], pivot: Point { x: mm(70.0), y: mm(40.0) }, direction: FlipDirection::LeftRight }, false, "test").unwrap();
    let fp = pcb(&dir);
    assert!(footprint_of(&fp, "K1").contains("(arc "), "turned and flipped, the arc stays: {}", footprint_of(&fp, "K1"));
    step(&dir, Cmd::FpEditor(FpEditorCmd::OpenFromBoard { reference: "K1".into() }), false, "test").unwrap();
    let key = BoardFootprintCopy::key_of("K1");
    let copy = load(&dir).unwrap().1.footprint_library.unwrap().by_name(&key).unwrap().clone();
    let lib_text = eda_kicad::export_kicad_mod(&copy);
    assert!(lib_text.contains("(arc (start 3 4) (mid 0 5) (end -3 4))"), "the copy's zone has the library's arc, in its frame: {lib_text}");
    // the copy's zone moved: its arc with it; then put back on the board
    let zid = copy.items.zones[0].id.clone();
    step(&dir, Cmd::FpItem(FpItemCmd::Move { footprint: key.clone(), ids: vec![zid], dx: mm(1.0), dy: mm(0.0) }), false, "test").unwrap();
    let moved = load(&dir).unwrap().1.footprint_library.unwrap().by_name(&key).unwrap().clone();
    assert!(eda_kicad::export_kicad_mod(&moved).contains("(arc (start 4 4) (mid 1 5) (end -2 4))"), "{}", eda_kicad::export_kicad_mod(&moved));
    step(&dir, Cmd::FpEditor(FpEditorCmd::SaveToBoard { footprint: key }), false, "test").unwrap();
    let fp = pcb(&dir);
    assert!(footprint_of(&fp, "K1").contains("(arc "), "Update Footprint on Board keeps it: {}", footprint_of(&fp, "K1"));
}

/// A board of one footprint with one of each kind of child, every one with a uuid of its own: what `uuid_diff` follows through Ctrl+E and Update Footprint on Board.
const UUID_BOARD: &str = r#"(kicad_pcb (version 20241229) (generator "pcbnew") (generator_version "9.0")
  (general (thickness 1.6) (legacy_teardrops no))
  (paper "A4")
  (layers (0 "F.Cu" signal) (2 "B.Cu" signal) (1 "F.Mask" user) (3 "B.Mask" user) (13 "F.Paste" user) (15 "B.Paste" user) (5 "F.SilkS" user) (7 "B.SilkS" user) (35 "F.Fab" user) (37 "B.Fab" user) (31 "F.CrtYd" user) (29 "B.CrtYd" user) (25 "Edge.Cuts" user))
  (setup (pad_to_mask_clearance 0))
  (net 0 "")
  (gr_rect (start 0 0) (end 100 80) (stroke (width 0.1) (type solid)) (fill no) (layer "Edge.Cuts") (uuid "00000000-0000-0000-0000-0000000000e1"))
  (footprint "Lib:Logo" (layer "F.Cu") (uuid "00000000-0000-0000-0000-000000000011") (at 50 40 0)
    (property "Reference" "U1" (at 0 -6 0) (layer "F.SilkS") (uuid "00000000-0000-0000-0000-000000000012") (effects (font (size 1 1) (thickness 0.15))))
    (property "Value" "Logo" (at 0 6 0) (layer "F.Fab") (uuid "00000000-0000-0000-0000-000000000013") (effects (font (size 1 1) (thickness 0.15))))
    (property "Vendor" "ACME" (at 0 7 0) (layer "F.Fab") (hide yes) (uuid "00000000-0000-0000-0000-000000000016") (effects (font (size 1 1) (thickness 0.15))))
    (attr smd)
    (fp_line (start -2 -2) (end 2 -2) (stroke (width 0.12) (type solid)) (layer "F.SilkS") (uuid "00000000-0000-0000-0000-000000000014"))
    (fp_line (start -2 2) (end 2 2) (stroke (width 0.12) (type solid)) (layer "F.SilkS") (uuid "00000000-0000-0000-0000-000000000015"))
    (fp_rect (start -3 -3) (end 3 3) (stroke (width 0.05) (type solid)) (fill no) (layer "F.CrtYd") (uuid "00000000-0000-0000-0000-000000000017"))
    (fp_text user "${REFERENCE}" (at 0 1 0) (layer "F.Fab") (uuid "00000000-0000-0000-0000-000000000018") (effects (font (size 1 1) (thickness 0.15))))
    (fp_text_box "box" (start -1 3.5) (end 1 4.5) (margins 0.1 0.1 0.1 0.1) (layer "F.Fab") (uuid "00000000-0000-0000-0000-00000000001c") (effects (font (size 0.5 0.5) (thickness 0.075))) (border yes) (stroke (width 0.1) (type solid)))
    (pad "1" smd rect (at -1 0) (size 1 1) (layers "F.Cu" "F.Paste" "F.Mask") (uuid "00000000-0000-0000-0000-000000000019"))
    (pad "2" smd rect (at 1 0) (size 1 1) (layers "F.Cu" "F.Paste" "F.Mask") (uuid "00000000-0000-0000-0000-00000000001a"))
    (zone (net 0) (net_name "") (layer "F.Cu") (uuid "00000000-0000-0000-0000-00000000001b") (hatch edge 0.5) (connect_pads (clearance 0)) (min_thickness 0.25) (keepout (tracks not_allowed) (vias not_allowed) (pads allowed) (copperpour not_allowed) (footprints allowed)) (fill (thermal_gap 0.5) (thermal_bridge_width 0.5)) (polygon (pts (xy -3 4) (xy 3 4) (xy 3 5) (xy -3 5))))
    (group "G" (uuid "00000000-0000-0000-0000-0000000000f1") (members "00000000-0000-0000-0000-000000000014" "00000000-0000-0000-0000-000000000019" "00000000-0000-0000-0000-000000000017"))
  )
)"#;

/// Every `(uuid "..")` of footprint `reference` in the board file of `dir`, in file order.
fn uuids_of(dir: &Path, reference: &str) -> Vec<String> {
    let text = pcb(dir);
    let fp = footprint_of(&text, reference).to_string();
    fp.split("(uuid \"").skip(1).map(|r| r[..r.find('"').unwrap()].to_string()).collect()
}

/// `UUID_BOARD` imported as a KiCad board is, and the uuids of U1's children as the board writes them.
fn uuid_board(name: &str) -> (PathBuf, Vec<String>) {
    let dir = scratch(name);
    let file = dir.join("u.kicad_pcb");
    std::fs::write(&file, UUID_BOARD).unwrap();
    let out = dir.join("board");
    crate::import_kicad::run(&[file.display().to_string(), "-o".into(), out.display().to_string()]).unwrap();
    let before = uuids_of(&out, "U1");
    (out, before)
}

/// The copy of U1 Edit Footprint (Ctrl+E) holds.
fn copy_of_u1(dir: &Path) -> eda_model::ir::LibraryFootprint {
    let (_, design, _) = load(dir).unwrap();
    design.footprint_library.as_ref().unwrap().by_name(&BoardFootprintCopy::key_of("U1")).unwrap().clone()
}

/// The uuid of the first `(<tag> ..)` line of U1 in the board file that contains `needle`.
fn uuid_of_line(dir: &Path, needle: &str) -> String {
    let text = pcb(dir);
    let fp = footprint_of(&text, "U1").to_string();
    let at = fp.find(needle).unwrap_or_else(|| panic!("{needle} in {fp}"));
    let rest = &fp[at..];
    let u = &rest[rest.find("(uuid \"").unwrap() + 7..];
    u[..u.find('"').unwrap()].to_string()
}

/// `SaveFootprintToBoard`'s `fixUuid` (PARITY-fpedit section 30's left): Update Footprint on Board gives each child of Edit Footprint's copy the uuid of the board item it
/// was cloned from (`m_boardFootprintUuids`) and a child the copy added a new one -- a line whose place in the footprint moved, a moved pad, an edited zone keep theirs --
/// so the board file's diff is what was edited.
#[test]
fn update_footprint_on_board_gives_the_copys_children_their_board_uuids_back() {
    let (dir, before) = uuid_board("fpedit_uuids");
    let line2 = uuid_of_line(&dir, "(fp_line (start -2 2)");
    let pad1 = uuid_of_line(&dir, "(pad \"1\"");
    let group = uuid_of_line(&dir, "(group");
    step(&dir, Cmd::FpEditor(FpEditorCmd::OpenFromBoard { reference: "U1".into() }), false, "test").unwrap();
    let key = BoardFootprintCopy::key_of("U1");
    let copy = copy_of_u1(&dir);
    let (_, design, _) = load(&dir).unwrap();
    let board_uuids = &design.footprint_library.as_ref().unwrap().board_copy(&key).unwrap().board_uuids;
    assert!(board_uuids.values().any(|u| *u == line2) && board_uuids.values().any(|u| *u == pad1), "the copy records the board's uuids: {board_uuids:?}");
    // the first line deleted (the second is the footprint's first now), pad 1 moved, the keepout moved, a line added
    let first_line = copy.graphics.iter().find(|g| g.layer() == "F.SilkS" && g.points().first().is_some_and(|p| p.y == mm(-2.0))).unwrap().id().to_string();
    let pad = copy.pads.iter().find(|p| p.number == "1").unwrap().id.clone();
    let zone = copy.items.zones[0].id.clone();
    step(&dir, Cmd::FpItem(FpItemCmd::Delete { footprint: key.clone(), ids: vec![first_line] }), false, "test").unwrap();
    step(&dir, Cmd::FpItem(FpItemCmd::Move { footprint: key.clone(), ids: vec![pad, zone], dx: mm(-0.5), dy: Nm::ZERO }), false, "test").unwrap();
    let line = eda_model::ir::Shape::Segment { id: String::new(), layer: "F.SilkS".into(), stroke_width: mm(0.12), filled: false, start: Point { x: mm(-2.0), y: mm(2.5) }, end: Point { x: mm(2.0), y: mm(2.5) } };
    step(&dir, Cmd::AddFootprintGraphic { footprint: key.clone(), shape: line }, false, "test").unwrap();
    step(&dir, Cmd::FpEditor(FpEditorCmd::SaveToBoard { footprint: key }), false, "test").unwrap();

    assert_eq!(uuid_of_line(&dir, "(fp_line (start -2 2)"), line2, "the line that is now the first keeps its uuid");
    assert_eq!(uuid_of_line(&dir, "(pad \"1\""), pad1, "the moved pad keeps its uuid");
    assert!(pcb(&dir).contains("(at -1.5 0"), "pad 1 moved");
    assert_eq!(uuid_of_line(&dir, "(zone"), "00000000-0000-0000-0000-00000000001b", "the moved keepout keeps its uuid");
    assert_eq!(uuid_of_line(&dir, "(group"), group);
    let added = uuid_of_line(&dir, "(fp_line (start -2 2.5)");
    assert!(!before.contains(&added), "the line the copy added has a new uuid");
    let after = uuids_of(&dir, "U1");
    let unique: std::collections::BTreeSet<&String> = after.iter().collect();
    assert_eq!(unique.len(), after.len(), "no uuid twice: {after:?}");
    // every child but the deleted line kept its uuid
    let gone = before.iter().filter(|u| !after.contains(u)).count();
    assert_eq!(gone, 1, "only the deleted line's uuid is gone: {before:?} -> {after:?}");
    // kicad-cli reads them all as they are: no uuid it had to make anew, the group's members found
    if let Some(theirs) = kicad_cli_rewrite(&dir, "uuids") {
        let fp = footprint_of(&theirs, "U1");
        for u in &after {
            assert!(fp.contains(u.as_str()), "kicad-cli keeps {u}: {fp}");
        }
    }
    // and once more with nothing edited: the same uuids
    step(&dir, Cmd::FpEditor(FpEditorCmd::OpenFromBoard { reference: "U1".into() }), false, "test").unwrap();
    step(&dir, Cmd::FpEditor(FpEditorCmd::SaveToBoard { footprint: BoardFootprintCopy::key_of("U1") }), false, "test").unwrap();
    assert_eq!(uuids_of(&dir, "U1"), after);
}

/// `LoadFootprintFromBoard` clones the courtyard lines with the rest: a courtyard item the board file kept as its text is a graphic of Edit Footprint's copy (and a member
/// of its group), Update Footprint on Board writes it back as it was while the copy left it, and as the copy's graphic -- moved, with its uuid and its group -- when the
/// copy moved it. kicad-cli reads the courtyard where the copy put it.
#[test]
fn a_courtyard_item_kept_as_text_is_a_graphic_of_ctrl_es_copy_and_comes_back() {
    let (dir, _) = uuid_board("fpedit_courtyard");
    let crtyd = "00000000-0000-0000-0000-000000000017";
    step(&dir, Cmd::FpEditor(FpEditorCmd::OpenFromBoard { reference: "U1".into() }), false, "test").unwrap();
    let key = BoardFootprintCopy::key_of("U1");
    let copy = copy_of_u1(&dir);
    let rect = copy.graphics.iter().find(|g| g.layer() == "F.CrtYd").expect("the courtyard rectangle is a graphic of the copy").clone();
    assert!(matches!(rect, eda_model::ir::Shape::Rect { start, end, .. } if start == Point { x: mm(-3.0), y: mm(-3.0) } && end == Point { x: mm(3.0), y: mm(3.0) }), "{rect:?}");
    assert_eq!(copy.items.groups.len(), 1);
    assert!(copy.items.groups[0].member_ids.iter().any(|m| m == rect.id()), "the courtyard item is a member of the copy's group: {:?}", copy.items.groups[0]);
    // nothing edited: the item as the file had it
    step(&dir, Cmd::FpEditor(FpEditorCmd::SaveToBoard { footprint: key.clone() }), false, "test").unwrap();
    let text = pcb(&dir);
    let fp = footprint_of(&text, "U1");
    assert!(fp.contains(&format!("(fp_rect (start -3 -3) (end 3 3) (stroke (width 0.05) (type solid)) (fill no) (layer \"F.CrtYd\") (uuid \"{crtyd}\"))")), "{fp}");
    assert_eq!(fp.matches("F.CrtYd").count(), 1, "{fp}");
    // the courtyard moved in the copy: written as the copy's graphic, moved, with its uuid, still in the group
    step(&dir, Cmd::FpEditor(FpEditorCmd::OpenFromBoard { reference: "U1".into() }), false, "test").unwrap();
    let rect = copy_of_u1(&dir).graphics.iter().find(|g| g.layer() == "F.CrtYd").unwrap().id().to_string();
    step(&dir, Cmd::FpItem(FpItemCmd::Move { footprint: key.clone(), ids: vec![rect], dx: mm(1.0), dy: Nm::ZERO }), false, "test").unwrap();
    step(&dir, Cmd::FpEditor(FpEditorCmd::SaveToBoard { footprint: key }), false, "test").unwrap();
    let text = pcb(&dir);
    let fp = footprint_of(&text, "U1");
    assert_eq!(fp.matches("F.CrtYd").count(), 1, "{fp}");
    assert!(fp.contains("(fp_rect (start -2 -3) (end 4 3)"), "{fp}");
    assert_eq!(uuid_of_line(&dir, "(layer \"F.CrtYd\")"), crtyd);
    let group = &fp[fp.find("(group").unwrap()..];
    assert!(group.contains(crtyd), "{group}");
    if let Some(theirs) = kicad_cli_rewrite(&dir, "courtyard") {
        // kicad-cli reads the moved courtyard rectangle with its uuid, in the group
        let fp = footprint_of(&theirs, "U1");
        assert!(fp.contains("(start -2 -3)") && fp.contains(crtyd), "{fp}");
        let group = &fp[fp.find("(group").unwrap()..];
        assert!(group.contains(crtyd), "{group}");
        // and its DRC finds the courtyard: nothing missing or malformed
        let report = crate::kicad_engine::drc(&dir, false).expect("kicad-cli ran");
        let count = |kind: &str| report["counts"][kind].as_u64().unwrap_or(0);
        assert_eq!((count("missing_courtyard"), count("malformed_courtyard")), (0, 0), "{}", report["violations"]);
    }
}

/// The same of a footprint on the back (read in the library's frame, `FootprintExtra::library_frame`): the copy's courtyard graphic is in the frame of its other
/// drawings -- the silkscreen line drawn along the courtyard's edge in the file is along it in the copy.
#[test]
fn a_courtyard_item_of_a_footprint_on_the_back_is_in_the_frame_of_the_copys_other_drawings() {
    let dir = scratch("fpedit_courtyard_back");
    let text = UUID_BOARD
        .replace("(footprint \"Lib:Logo\" (layer \"F.Cu\")", "(footprint \"Lib:Logo\" (layer \"B.Cu\")")
        .replace("(at 50 40 0)", "(at 50 40 180)")
        .replace("(fp_rect (start -3 -3) (end 3 3) (stroke (width 0.05) (type solid)) (fill no) (layer \"F.CrtYd\")", "(fp_rect (start -3 -2) (end 4 1) (stroke (width 0.05) (type solid)) (fill no) (layer \"B.CrtYd\")")
        .replace("(fp_line (start -2 -2) (end 2 -2) (stroke (width 0.12) (type solid)) (layer \"F.SilkS\")", "(fp_line (start -3 -2) (end 4 -2) (stroke (width 0.12) (type solid)) (layer \"B.SilkS\")");
    let file = dir.join("u.kicad_pcb");
    std::fs::write(&file, text).unwrap();
    let out = dir.join("board");
    crate::import_kicad::run(&[file.display().to_string(), "-o".into(), out.display().to_string()]).unwrap();
    step(&out, Cmd::FpEditor(FpEditorCmd::OpenFromBoard { reference: "U1".into() }), false, "test").unwrap();
    let copy = copy_of_u1(&out);
    let (start, end) = match copy.graphics.iter().find(|g| g.layer() == "F.CrtYd").expect("the courtyard at the front of the copy") {
        eda_model::ir::Shape::Rect { start, end, .. } => (*start, *end),
        other => panic!("{other:?}"),
    };
    let edge = copy.graphics.iter().find(|g| g.layer() == "F.SilkS" && g.points().first().is_some_and(|p| p.x.get().abs() == mm(3.0).get() || p.x.get().abs() == mm(4.0).get())).expect("the line along the edge").points();
    let (x0, x1, y0, y1) = (start.x.min(end.x), start.x.max(end.x), start.y.min(end.y), start.y.max(end.y));
    assert!(edge.iter().all(|p| (p.y == y0 || p.y == y1) && p.x >= x0 && p.x <= x1), "the line {edge:?} along an edge of the courtyard {start:?}-{end:?}");
    // and back unchanged: the item as the file had it
    step(&out, Cmd::FpEditor(FpEditorCmd::SaveToBoard { footprint: BoardFootprintCopy::key_of("U1") }), false, "test").unwrap();
    assert!(pcb(&out).contains("(fp_rect (start -3 -2) (end 4 1) (stroke (width 0.05) (type solid)) (fill no) (layer \"B.CrtYd\")"));
}

/// The numbers of `(tag x y)` in `line`.
fn xy(line: &str, tag: &str) -> (f64, f64) {
    let at = line.find(&format!("({tag} ")).unwrap_or_else(|| panic!("{tag} in {line}")) + tag.len() + 2;
    let v: Vec<f64> = line[at..].split(')').next().unwrap().split_whitespace().map(|t| t.parse().unwrap()).collect();
    (v[0], v[1])
}

/// `FOOTPRINT::Flip` flips every child of the footprint (`for( BOARD_ITEM* item : m_drawings ) item->Flip( .. )`) and keeps its uuid and its groups: a courtyard item kept as
/// the board file's text goes to the back with the footprint, on B.CrtYd with its uuid, still a member of the footprint's group, and along the silkscreen line drawn on its edge
/// (it used to be dropped for the library's courtyard, or a made-up box, and the group lost it). Flipped back, the file's text again; Ctrl+E of the flipped footprint shows it.
#[test]
fn a_flip_keeps_a_courtyard_item_kept_as_text_and_its_group_membership() {
    let dir = scratch("fpedit_courtyard_flip");
    let text = UUID_BOARD
        .replace("(fp_rect (start -3 -3) (end 3 3)", "(fp_rect (start -3 -2) (end 4 1)")
        .replace("(fp_line (start -2 -2) (end 2 -2)", "(fp_line (start -3 -2) (end 4 -2)");
    let file = dir.join("u.kicad_pcb");
    std::fs::write(&file, text).unwrap();
    let out = dir.join("board");
    crate::import_kicad::run(&[file.display().to_string(), "-o".into(), out.display().to_string()]).unwrap();
    let crtyd = "00000000-0000-0000-0000-000000000017";
    let before = pcb(&out);
    step(&out, Cmd::Flip { part: "U1".into() }, false, "test").unwrap();
    let text = pcb(&out);
    let fp = footprint_of(&text, "U1");
    assert_eq!((fp.matches("F.CrtYd").count(), fp.matches("B.CrtYd").count()), (0, 1), "one courtyard item, on the back: {fp}");
    let rect = fp.lines().map(str::trim).find(|l| l.contains("B.CrtYd")).unwrap();
    // (written with the uuid the board wrote in its place before -- the footprint's own courtyard's, `courtyard_items::courtyard_item_uuid` -- as the flipped pads are,
    // known gap D; the group names it by that one)
    let written = rect.rsplit("(uuid \"").next().unwrap().split('"').next().unwrap().to_string();
    assert!(rect.starts_with("(fp_rect ") && written != crtyd, "the item: {rect}");
    let group = &fp[fp.find("(group").unwrap()..];
    assert!(group.contains(&written), "still a member of the group: {group}");
    // along the silkscreen line, as in the file
    // (the line's own uuid is the flip's business: known gap D of dog-board-todo)
    let line = fp.lines().map(str::trim).find(|l| l.contains("(fp_line") && l.contains("B.SilkS")).unwrap_or_else(|| panic!("the line, flipped: {fp}"));
    let ((sx, sy), (ex, ey)) = (xy(rect, "start"), xy(rect, "end"));
    let ((ax, ay), (bx, by)) = (xy(line, "start"), xy(line, "end"));
    let (x0, x1, y0, y1) = (sx.min(ex), sx.max(ex), sy.min(ey), sy.max(ey));
    assert!(ay == by && (ay == y0 || ay == y1) && ax.min(bx) == x0 && ax.max(bx) == x1, "the line {line} along an edge of {rect}");
    // Ctrl+E of the flipped footprint: the item is a graphic of the copy, in the group
    step(&out, Cmd::FpEditor(FpEditorCmd::OpenFromBoard { reference: "U1".into() }), false, "test").unwrap();
    let copy = copy_of_u1(&out);
    let shape = copy.graphics.iter().find(|g| g.layer() == "F.CrtYd").expect("the courtyard item in the copy");
    assert!(copy.items.groups[0].member_ids.iter().any(|m| m == shape.id()), "{:?}", copy.items.groups[0]);
    step(&out, Cmd::FpEditor(FpEditorCmd::SaveToBoard { footprint: BoardFootprintCopy::key_of("U1") }), false, "test").unwrap();
    assert_eq!(footprint_of(&pcb(&out), "U1"), fp, "saved unchanged, the same");
    // flipped back: as the file had it
    step(&out, Cmd::Flip { part: "U1".into() }, false, "test").unwrap();
    assert_eq!(footprint_of(&pcb(&out), "U1"), footprint_of(&before, "U1"), "flipped back");
}

const ODD_COURTYARD_BOARD: &str = r#"(kicad_pcb (version 20241229) (generator "pcbnew") (generator_version "9.0")
  (general (thickness 1.6) (legacy_teardrops no))
  (paper "A4")
  (layers (0 "F.Cu" signal) (2 "B.Cu" signal) (1 "F.Mask" user) (3 "B.Mask" user) (13 "F.Paste" user) (15 "B.Paste" user) (5 "F.SilkS" user) (7 "B.SilkS" user) (35 "F.Fab" user) (37 "B.Fab" user) (31 "F.CrtYd" user) (29 "B.CrtYd" user) (25 "Edge.Cuts" user))
  (setup (pad_to_mask_clearance 0))
  (net 0 "")
  (gr_rect (start 0 0) (end 100 80) (stroke (width 0.1) (type solid)) (fill no) (layer "Edge.Cuts") (uuid "00000000-0000-0000-0000-0000000000e1"))
  (footprint "Lib:Odd" (layer "F.Cu") (uuid "00000000-0000-0000-0000-000000000031") (at 50 40 0)
    (property "Reference" "J1" (at 0 -4 0) (layer "F.SilkS") (uuid "00000000-0000-0000-0000-000000000032") (effects (font (size 1 1) (thickness 0.15))))
    (property "Value" "Odd" (at 0 4 0) (layer "F.Fab") (uuid "00000000-0000-0000-0000-000000000033") (effects (font (size 1 1) (thickness 0.15))))
    (attr smd)
    (fp_poly (pts (xy -3 -2) (xy 4 -2) (xy 4 1) (xy -3 1)) (stroke (width 0.05) (type solid)) (fill no) (layer "F.CrtYd") (uuid "00000000-0000-0000-0000-000000000034"))
    (fp_arc (start -3 1) (mid 0.5 2.5) (end 4 1) (stroke (width 0.05) (type solid)) (locked yes) (layer "F.CrtYd") (uuid "00000000-0000-0000-0000-000000000035"))
    (pad "1" smd rect (at -1 0) (size 1 1) (layers "F.Cu" "F.Paste" "F.Mask") (uuid "00000000-0000-0000-0000-000000000036"))
    (pad "2" smd rect (at 1 0) (size 1 1) (layers "F.Cu" "F.Paste" "F.Mask") (uuid "00000000-0000-0000-0000-000000000037"))
    (group "G" (uuid "00000000-0000-0000-0000-000000000038") (members "00000000-0000-0000-0000-000000000034" "00000000-0000-0000-0000-000000000035" "00000000-0000-0000-0000-000000000036"))
  )
)"#;

/// Every member of every group of the footprint block `fp` is a uuid the block has once, on an item that is not a group's line; and the board `text` has no uuid twice.
fn assert_groups_resolve(text: &str, fp: &str, what: &str) {
    let mut seen = std::collections::BTreeMap::new();
    for u in text.split("(uuid \"").skip(1).map(|r| r[..r.find('"').unwrap()].to_string()) {
        *seen.entry(u).or_insert(0) += 1;
    }
    let twice: Vec<&String> = seen.iter().filter(|(_, n)| **n > 1).map(|(u, _)| u).collect();
    assert!(twice.is_empty(), "{what}: uuids written twice: {twice:?}");
    for g in fp.lines().map(str::trim).filter(|l| l.starts_with("(group ")) {
        let members = &g[g.find("(members").unwrap()..];
        for m in members.split('"').skip(1).step_by(2) {
            let items = fp.lines().map(str::trim).filter(|l| !l.starts_with("(group ") && l.contains(&format!("(uuid \"{m}\")"))).count();
            assert_eq!(items, 1, "{what}: the member {m} is no item of the footprint: {fp}");
        }
    }
}

/// `FOOTPRINT::Flip` flips every child whatever its layer and keeps its lock and its groups: a board file's courtyard of a polygon and an arc (one locked) goes to the
/// back whole, the lock kept, the group's members found; flipped back, the file's text. A courtyard item of the flipped footprint that Edit > Global edit moves to
/// another layer stays on the board, on that layer (it used to be dropped: the flip re-read the items as courtyard shapes only), still locked and in its group.
#[test]
fn a_flip_takes_every_courtyard_item_whole_and_global_edit_of_one_keeps_it() {
    let dir = scratch("fpedit_courtyard_odd");
    let file = dir.join("o.kicad_pcb");
    std::fs::write(&file, ODD_COURTYARD_BOARD).unwrap();
    let out = dir.join("board");
    crate::import_kicad::run(&[file.display().to_string(), "-o".into(), out.display().to_string()]).unwrap();
    let before = pcb(&out);
    assert_groups_resolve(&before, footprint_of(&before, "J1"), "read");
    let flip = || step(&out, Cmd::Flip { part: "J1".into() }, false, "test").unwrap();
    flip();
    let text = pcb(&out);
    let fp = footprint_of(&text, "J1");
    let crtyd: Vec<&str> = fp.lines().map(str::trim).filter(|l| l.contains("CrtYd")).collect();
    assert_eq!(crtyd.len(), 2, "{fp}");
    assert!(crtyd[0].starts_with("(fp_poly ") && crtyd[0].contains("(layer \"B.CrtYd\")") && crtyd[0].contains("(xy 3 -2) (xy -4 -2) (xy -4 1) (xy 3 1)"), "the polygon mirrored: {}", crtyd[0]);
    assert!(crtyd[1].starts_with("(fp_arc ") && crtyd[1].contains("(start 3 1) (mid -0.5 2.5) (end -4 1)") && crtyd[1].contains("(locked yes)") && crtyd[1].contains("(layer \"B.CrtYd\")"), "the arc mirrored, locked: {}", crtyd[1]);
    assert_groups_resolve(&text, fp, "flipped");
    flip();
    assert_eq!(footprint_of(&pcb(&out), "J1"), footprint_of(&before, "J1"), "flipped back, as read");
    // flipped, the arc moved to B.Fab (`edit_text_and_graphics`, the Global edit dialog), then both to B.SilkS
    flip();
    let edit = |ids: &[&str], layer: &str| {
        let cmd: Cmd = serde_json::from_value(serde_json::json!({ "op": "edit_text_and_graphics", "footprint": { "shape_ids": ids }, "layer": layer })).unwrap();
        step(&out, cmd, false, "test").unwrap();
    };
    edit(&["J1~c1"], "B.Fab");
    let text = pcb(&out);
    let fp = footprint_of(&text, "J1");
    let arc = fp.lines().map(str::trim).find(|l| l.starts_with("(fp_arc ")).unwrap_or_else(|| panic!("the arc is still written: {fp}"));
    assert!(arc.contains("(layer \"B.Fab\")") && arc.contains("(locked yes)"), "{arc}");
    assert_eq!(fp.matches("B.CrtYd").count(), 1, "{fp}");
    assert_groups_resolve(&text, fp, "the arc on B.Fab");
    edit(&["J1~c0", "J1~c1"], "B.SilkS");
    let text = pcb(&out);
    let fp = footprint_of(&text, "J1");
    assert!(fp.lines().map(str::trim).any(|l| l.starts_with("(fp_poly ") && l.contains("(layer \"B.SilkS\")")) && fp.lines().map(str::trim).any(|l| l.starts_with("(fp_arc ") && l.contains("(layer \"B.SilkS\")")), "both on B.SilkS: {fp}");
    assert_groups_resolve(&text, fp, "both on B.SilkS");
}

/// A board file's footprint whose courtyard items' points are its pads' places (pads 1..6), on `side` at `at` turned `rot`.
fn pinned_courtyard_footprint(reference: &str, side: char, at: (f64, f64), rot: u32, n: u32) -> String {
    let p = [(-1.0, -0.5), (2.0, -1.5), (1.5, 2.0), (3.0, 0.0), (0.0, 3.0), (2.12132, 2.12132)];
    let pt = |k: usize| format!("{} {}", p[k - 1].0, p[k - 1].1);
    let u = |k: u32| format!("00000000-0000-0000-0000-{:012x}", n * 100 + k);
    let mut s = format!("  (footprint \"Lib:Pinned\" (layer \"{side}.Cu\") (uuid \"{}\") (at {} {} {rot})\n", u(1), at.0, at.1);
    s += &format!("    (property \"Reference\" \"{reference}\" (at 0 -4 {rot}) (layer \"{side}.SilkS\") (uuid \"{}\") (effects (font (size 1 1) (thickness 0.15))))\n", u(2));
    s += &format!("    (property \"Value\" \"P\" (at 0 4 {rot}) (layer \"{side}.Fab\") (uuid \"{}\") (effects (font (size 1 1) (thickness 0.15))))\n    (attr smd)\n", u(3));
    for k in 1..=6 {
        s += &format!("    (pad \"{k}\" smd rect (at {} {rot}) (size 0.3 0.3) (layers \"{side}.Cu\" \"{side}.Paste\" \"{side}.Mask\") (uuid \"{}\"))\n", pt(k), u(10 + k as u32));
    }
    let l = format!("(layer \"{side}.CrtYd\")");
    s += &format!("    (fp_poly (pts (xy {}) (xy {}) (xy {})) (stroke (width 0.05) (type solid)) (fill none) {l} (uuid \"{}\"))\n", pt(1), pt(2), pt(3), u(20));
    s += &format!("    (fp_arc (start {}) (mid {}) (end {}) (stroke (width 0.05) (type solid)) {l} (uuid \"{}\"))\n", pt(4), pt(6), pt(5), u(21));
    s += &format!("    (fp_curve (pts (xy {}) (xy {}) (xy {}) (xy {})) (stroke (width 0.05) (type solid)) {l} (uuid \"{}\"))\n", pt(1), pt(2), pt(3), pt(4), u(22));
    s += &format!("    (fp_circle (center {}) (end {}) (stroke (width 0.05) (type solid)) (fill none) {l} (uuid \"{}\"))\n", pt(2), pt(4), u(23));
    s += &format!("    (fp_line (start {}) (end {}) (stroke (width 0.05) (type solid)) (locked yes) {l} (uuid \"{}\"))\n", pt(1), pt(4), u(24));
    s += &format!("    (fp_rect (start {}) (end {}) (stroke (width 0.05) (type solid)) (fill none) {l} (uuid \"{}\"))\n  )\n", pt(1), pt(3), u(25));
    s
}

/// Each courtyard item's points, in the footprint block `fp`, are the places of the pads they were drawn on (poly 1 2 3, arc 4 6 5, curve 1 2 3 4, circle 2 4,
/// line 1 4, rect 1 3), on the courtyard of the footprint's side, the line still locked.
fn assert_courtyard_on_its_pads(fp: &str, side: char, what: &str) {
    let num = |t: &str| t.parse::<f64>().unwrap();
    let pads: std::collections::BTreeMap<String, (f64, f64)> = fp
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("(pad \""))
        .map(|l| {
            let n = l.split('"').nth(1).unwrap().to_string();
            let at: Vec<&str> = l[l.find("(at ").unwrap() + 4..].split(')').next().unwrap().split_whitespace().collect();
            (n, (num(at[0]), num(at[1])))
        })
        .collect();
    let want: [(&str, &[u32]); 6] = [("(fp_poly", &[1, 2, 3]), ("(fp_arc", &[4, 6, 5]), ("(fp_curve", &[1, 2, 3, 4]), ("(fp_circle", &[2, 4]), ("(fp_line", &[1, 4]), ("(fp_rect", &[1, 3])];
    let items: Vec<&str> = fp.lines().map(str::trim).filter(|l| l.contains("CrtYd\"")).collect();
    assert_eq!(items.len(), 6, "{what}: {fp}");
    for (tag, ks) in want {
        let item = items.iter().find(|l| l.starts_with(tag)).unwrap_or_else(|| panic!("{what}: {tag} in {fp}"));
        assert!(item.contains(&format!("(layer \"{side}.CrtYd\")")), "{what}: {item}");
        let mut pts = Vec::new();
        for part in item.split('(').skip(1) {
            let mut w = part.split_whitespace();
            if matches!(w.next(), Some("start" | "mid" | "end" | "center" | "xy")) {
                pts.push((num(w.next().unwrap()), num(w.next().unwrap().trim_end_matches(')'))));
            }
        }
        let at: Vec<(f64, f64)> = ks.iter().map(|k| pads[&k.to_string()]).collect();
        assert!(pts.len() == at.len() && pts.iter().zip(&at).all(|(a, b)| (a.0 - b.0).abs() < 1e-4 && (a.1 - b.1).abs() < 1e-4), "{what}: {item} on pads {at:?}");
    }
    assert!(items.iter().any(|l| l.starts_with("(fp_line") && l.contains("(locked yes)")), "{what}: the line stays locked");
}

/// `FOOTPRINT::Flip` flips the courtyard items with the pads: on parts turned and not, read on the front and on the back (the back ones held in the library's frame,
/// whose items flip in y), every courtyard point is on the pad it was drawn on after a flip, and after a flip back the footprint is the file's again.
#[test]
fn a_flipped_courtyard_stays_on_its_pads() {
    let dir = scratch("fpedit_courtyard_pinned");
    let fps = [("U1", 'F', (30.0, 40.0), 30), ("U2", 'B', (50.0, 40.0), 45), ("U3", 'F', (70.0, 40.0), 0), ("U4", 'B', (90.0, 40.0), 0)];
    let body: String = fps.iter().enumerate().map(|(i, (r, side, at, rot))| pinned_courtyard_footprint(r, *side, *at, *rot, i as u32 + 1)).collect();
    let text = format!("{}{body})\n", &ODD_COURTYARD_BOARD[..ODD_COURTYARD_BOARD.find("  (footprint ").unwrap()]);
    let file = dir.join("p.kicad_pcb");
    std::fs::write(&file, text).unwrap();
    let out = dir.join("board");
    crate::import_kicad::run(&[file.display().to_string(), "-o".into(), out.display().to_string()]).unwrap();
    let before = pcb(&out);
    for (r, side, _, _) in &fps {
        assert_courtyard_on_its_pads(footprint_of(&before, r), *side, &format!("{r} read"));
        step(&out, Cmd::Flip { part: (*r).into() }, false, "test").unwrap();
    }
    let flipped = pcb(&out);
    for (r, side, _, _) in &fps {
        assert_courtyard_on_its_pads(footprint_of(&flipped, r), if *side == 'F' { 'B' } else { 'F' }, &format!("{r} flipped"));
        step(&out, Cmd::Flip { part: (*r).into() }, false, "test").unwrap();
    }
    let back = pcb(&out);
    for (r, _, _, _) in &fps {
        assert_eq!(footprint_of(&back, r), footprint_of(&before, r), "{r} flipped back");
    }
}

/// A board of KiCad 5 whose footprint's courtyard has an arc in the form of its day (`(fp_arc (start <centre>) (end <first point>) (angle ..))`, no uuid) is written with
/// that arc as a file of this version has it (`(start) (mid) (end)`): written as it was, kicad-cli refused the file ("Expecting 'mid'"). kicad-cli reads the written
/// board when the slow tests run.
#[test]
fn a_kicad_5_boards_courtyard_arc_is_written_in_this_versions_form() {
    let dir = scratch("fpedit_courtyard_kicad5");
    let board = r#"(kicad_pcb (version 20171130) (host pcbnew 5.1.9)
  (general (thickness 1.6))
  (page A4)
  (layers (0 F.Cu signal) (31 B.Cu signal) (36 B.SilkS user) (37 F.SilkS user) (38 B.Mask user) (39 F.Mask user) (44 Edge.Cuts user) (46 B.CrtYd user) (47 F.CrtYd user) (48 B.Fab user) (49 F.Fab user))
  (setup (pad_to_mask_clearance 0))
  (net 0 "")
  (module Lib:Round (layer F.Cu) (tedit 5F000000) (tstamp 5F000001)
    (at 50 40)
    (fp_text reference J1 (at 0 -3) (layer F.SilkS) (effects (font (size 1 1) (thickness 0.15))))
    (fp_text value Round (at 0 3) (layer F.Fab) (effects (font (size 1 1) (thickness 0.15))))
    (fp_arc (start 0 0) (end 2 0) (angle 180) (layer F.CrtYd) (width 0.05))
    (fp_arc (start 0 0) (end -2 0) (angle 180) (layer F.CrtYd) (width 0.05))
    (pad 1 smd rect (at -1 0) (size 1 1) (layers F.Cu F.Paste F.Mask))
    (pad 2 smd rect (at 1 0) (size 1 1) (layers F.Cu F.Paste F.Mask))
  )
  (gr_line (start 0 0) (end 100 0) (layer Edge.Cuts) (width 0.1))
  (gr_line (start 100 0) (end 100 80) (layer Edge.Cuts) (width 0.1))
  (gr_line (start 100 80) (end 0 80) (layer Edge.Cuts) (width 0.1))
  (gr_line (start 0 80) (end 0 0) (layer Edge.Cuts) (width 0.1))
)"#;
    let file = dir.join("k5.kicad_pcb");
    std::fs::write(&file, board).unwrap();
    let out = dir.join("board");
    crate::import_kicad::run(&[file.display().to_string(), "-o".into(), out.display().to_string()]).unwrap();
    let text = pcb(&out);
    let fp = footprint_of(&text, "J1");
    let arcs: Vec<&str> = fp.lines().map(str::trim).filter(|l| l.starts_with("(fp_arc") && l.contains("CrtYd")).collect();
    assert_eq!(arcs, ["(fp_arc (start 2 0) (mid 0 2) (end -2 0) (layer F.CrtYd) (width 0.05))", "(fp_arc (start -2 0) (mid 0 -2) (end 2 0) (layer F.CrtYd) (width 0.05))"], "{fp}");
    // flipped, the same arcs flipped
    step(&out, Cmd::Flip { part: "J1".into() }, false, "test").unwrap();
    let flipped = pcb(&out);
    assert!(footprint_of(&flipped, "J1").lines().filter(|l| l.contains("(fp_arc") && l.contains("(mid ") && l.contains("B.CrtYd")).count() == 2, "{}", footprint_of(&flipped, "J1"));
    if let Some(theirs) = kicad_cli_rewrite(&out, "kicad5_arc") {
        assert!(footprint_of(&theirs, "J1").contains("(mid "), "kicad-cli read it");
    }
}

/// UI-LEFT-3 P3-31: a library footprint's own groups come onto the board with it (KiCad's board footprint is the library's clone, `GetGroups()` with the rest): placed,
/// the board file's footprint has the group with its line and its pad; Update Footprint from Library keeps it.
#[test]
fn a_library_footprints_group_comes_onto_the_board_with_it() {
    let dir = board("p331_groups");
    let grouped = r#"(footprint "Grouped" (version 20241229) (generator "pcbnew") (layer "F.Cu")
  (property "Reference" "REF**" (at 0 -3 0) (layer "F.SilkS") (uuid "00000000-0000-0000-0000-0000000000a1") (effects (font (size 1 1) (thickness 0.15))))
  (property "Value" "Grouped" (at 0 3 0) (layer "F.Fab") (uuid "00000000-0000-0000-0000-0000000000a2") (effects (font (size 1 1) (thickness 0.15))))
  (attr smd)
  (fp_line (start -2 -2) (end 2 -2) (stroke (width 0.12) (type solid)) (layer "F.SilkS") (uuid "00000000-0000-0000-0000-0000000000a3"))
  (fp_line (start -2 2) (end 2 2) (stroke (width 0.12) (type solid)) (layer "F.SilkS") (uuid "00000000-0000-0000-0000-0000000000a4"))
  (pad "1" smd rect (at -1 0) (size 1 1) (layers "F.Cu" "F.Paste" "F.Mask") (uuid "00000000-0000-0000-0000-0000000000a5"))
  (pad "2" smd rect (at 1 0) (size 1 1) (layers "F.Cu" "F.Paste" "F.Mask") (uuid "00000000-0000-0000-0000-0000000000a6"))
  (group "Body" (uuid "00000000-0000-0000-0000-0000000000a7") (members "00000000-0000-0000-0000-0000000000a3" "00000000-0000-0000-0000-0000000000a6"))
)"#;
    std::fs::write(dir.join("libs").join("Lib.pretty").join("Grouped.kicad_mod"), grouped).unwrap();
    step(&dir, Cmd::PlaceFootprint { footprint: "Lib:Grouped".into(), at: Point { x: mm(70.0), y: mm(40.0) }, reference: "G1".into(), value: String::new(), definition: None }, false, "test").unwrap();
    let check = |what: &str| {
        let text = pcb(&dir);
        let fp = footprint_of(&text, "G1").to_string();
        let group = fp.find("(group \"Body\"").map(|i| fp[i..].to_string()).unwrap_or_else(|| panic!("{what}: the group is on the board\n{fp}"));
        let line = uuid_of_line_in(&fp, "(fp_line (start -2 -2)");
        let pad = uuid_of_line_in(&fp, "(pad \"2\"");
        assert!(group.contains(&line) && group.contains(&pad), "{what}: the line and pad 2 are its members: {group}");
        assert_eq!(group[group.find("(members").unwrap()..].split(')').next().unwrap().matches('"').count(), 4, "{what}: two members: {group}");
    };
    check("placed");
    if let Some(theirs) = kicad_cli_rewrite(&dir, "groups") {
        let fp = footprint_of(&theirs, "G1").to_string();
        let group = &fp[fp.find("(group \"Body\"").expect("kicad-cli keeps the group")..];
        assert!(group.contains(&uuid_of_line_in(&fp, "(fp_line")) && group.contains(&uuid_of_line_in(&fp, "(pad \"2\"")), "kicad-cli finds both members: {group}");
    }
    step(&dir, Cmd::ExchangeFootprints { references: vec!["G1".into()], footprint: None, options: ExchangeOptions::update(), library: Default::default(), library_items: Default::default() }, false, "test").unwrap();
    check("updated from the library");
}

/// The uuid of the first line of the footprint text `fp` that contains `needle`.
fn uuid_of_line_in(fp: &str, needle: &str) -> String {
    let at = fp.find(needle).unwrap_or_else(|| panic!("{needle} in {fp}"));
    let rest = &fp[at..];
    let u = &rest[rest.find("(uuid \"").unwrap() + 7..];
    u[..u.find('"').unwrap()].to_string()
}

/// The board file of `dir` as kicad-cli reads and writes it back (`pcb upgrade --force`), when the slow tests run (`EDA_SLOW_TESTS`) and kicad-cli is there: KiCad gives
/// a uuid of its own to an item whose uuid another item has, and drops a group member it cannot find.
fn kicad_cli_rewrite(dir: &Path, name: &str) -> Option<String> {
    if std::env::var_os("EDA_SLOW_TESTS").is_none() {
        return None;
    }
    let cli = eda_kicad_engine::find_cli()?;
    let copy = dir.join(format!("{name}.kicad_pcb"));
    std::fs::write(&copy, pcb(dir)).unwrap();
    let out = eda_kicad_engine::cli_command(&cli, None).args(["pcb", "upgrade", "--force"]).arg(&copy).output().expect("kicad-cli runs");
    assert!(out.status.success(), "pcb upgrade: {}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    Some(std::fs::read_to_string(&copy).unwrap())
}

/// UI-LEFT-3 P3-31: the board's state says which layers of a footprint are its private layers (`GetPrivateLayers`), for the canvas to leave their items undrawn; a
/// footprint with none says nothing.
#[test]
fn the_state_names_a_footprints_private_layers() {
    let dir = board("p331_private");
    step(&dir, Cmd::PlaceFootprint { footprint: "Lib:Kept".into(), at: Point { x: mm(70.0), y: mm(40.0) }, reference: "K1".into(), value: String::new(), definition: None }, false, "test").unwrap();
    let job: std::sync::Arc<std::sync::Mutex<String>> = Default::default();
    let state = crate::studio::state(&dir, &job, crate::text_vars_json::clock_of("/api/state")).unwrap();
    let part = |r: &str| state["parts"].as_array().unwrap().iter().find(|p| p["ref"] == r).unwrap().clone();
    assert_eq!(part("K1")["private_layers"], serde_json::json!(["User.1"]));
    assert!(part("U1").get("private_layers").is_none());
}
