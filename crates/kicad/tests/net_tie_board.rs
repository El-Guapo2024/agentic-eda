//! A library footprint put on the board from the schematic keeps what it says of itself (dog_power_supply's 14 net ties, `NetTie:NetTie-2_SMD_Pad0.5mm`): KiCad's
//! board footprint is the library's clone (`BOARD_NETLIST_UPDATER::addNewFootprint`), and `PCB_IO_KICAD_SEXPR::format( const FOOTPRINT* )` writes its `(attr ..)`,
//! `(net_tie_pad_groups ..)`, overrides, private layers and jumper settings, and each pad's own layer set. Before, the board wrote the tie with `(attr smd)`, no net
//! ties, its pads on paste and mask and a made-up courtyard: kicad-cli's DRC reported the tie's copper bridge as a `<no net>` short of both nets (and the clearance and
//! solder mask bridges that come with it), a courtyard overlap with the shunt it sits on, and the ties went to the position file.
//!
//! The fast tests read the written board; the slow one (`EDA_SLOW_TESTS=1`) asks kicad-cli.
use std::path::{Path, PathBuf};
use std::process::Command;

use eda_kicad::{export_kicad_pcb, parse_footprint_file, ExportMeta};
use eda_model::footprint::{Footprint, Pad, PadKind, PadShape};
use eda_model::fp_edit::{FootprintAttrs, FootprintKind};
use eda_model::ir::{Design, FootprintInstance, PlacementSection, Point, Provenance, Side};
use eda_model::units::{mm, Nm};
use eda_model::{ConstraintModel, Net, Part, Pin, PinKind};

/// `NetTie-2_SMD_Pad0.5mm.kicad_mod` as KiCad's footprint library ships it (10.0), its fields' uuids aside.
const NET_TIE: &str = r#"(footprint "NetTie-2_SMD_Pad0.5mm"
	(version 20260206)
	(generator "pcbnew")
	(generator_version "10.0")
	(layer "F.Cu")
	(descr "Net tie, 2 pin, 0.5mm square SMD pads")
	(tags "net tie")
	(property "Reference" "REF**" (at 0 -1.2 0) (layer "F.SilkS") (hide yes) (effects (font (size 1 1) (thickness 0.15))))
	(property "Value" "NetTie-2_SMD_Pad0.5mm" (at 0 1.2 0) (layer "F.Fab") (hide yes) (effects (font (size 1 1) (thickness 0.15))))
	(attr exclude_from_pos_files exclude_from_bom allow_missing_courtyard)
	(net_tie_pad_groups "1, 2")
	(duplicate_pad_numbers_are_jumpers no)
	(fp_poly (pts (xy -0.5 -0.25) (xy 0.5 -0.25) (xy 0.5 0.25) (xy -0.5 0.25)) (stroke (width 0) (type solid)) (fill yes) (layer "F.Cu") (uuid "4c587801-35de-4fc4-895b-9942aca7f89f"))
	(pad "1" smd circle (at -0.5 0) (size 0.5 0.5) (layers "F.Cu") (uuid "1745e8e7-cb05-4e0c-be57-60ff31465fb9"))
	(pad "2" smd circle (at 0.5 0) (size 0.5 0.5) (layers "F.Cu") (uuid "b531e0f4-5d47-4a72-8a54-a3eaafb85b86"))
	(embedded_fonts no)
)"#;

const TIE: &str = "NetTie:NetTie-2_SMD_Pad0.5mm";

fn part(reference: &str, footprint: &str) -> Part {
    Part { reference: reference.into(), mpn: None, lcsc: None, value: None, package: None, footprint: Some(footprint.into()), symbol: None, datasheet: None, pins: ["1", "2"].iter().map(|n| Pin { number: (*n).into(), name: None, kind: PinKind::Passive }).collect(), body_nm: None, edge: None }
}

/// A 2 x 3 mm-pad shunt R1 (nets SHUNT_HI, SHUNT_LO) and the net tie NT1 on it: its pad 1 on R1's pad 1, its pad 2 (the sense net SENSE) clear of R1's copper.
fn board() -> (Design, ConstraintModel) {
    let tie = parse_footprint_file(NET_TIE, TIE).unwrap();
    let smd = |n: &str, x: f64| Pad { number: n.into(), at: (mm(x), Nm::ZERO), size: (mm(2.0), mm(3.0)), shape: PadShape::Rect, kind: PadKind::Smd, drill: None, drill_slot: None, rot: 0, roundrect_ratio: None, opposite_side: false, ext: Default::default() };
    let shunt = Footprint { name: "SHUNT".into(), pads: vec![smd("1", -2.5), smd("2", 2.5)], courtyard: Some((mm(4.0), mm(2.0))), ..Default::default() };
    let model = ConstraintModel {
        parts: vec![part("NT1", TIE), part("R1", "SHUNT")],
        nets: vec![
            Net { name: "SHUNT_HI".into(), pins: vec!["R1.1".into(), "NT1.1".into()] },
            Net { name: "SENSE".into(), pins: vec!["NT1.2".into()] },
            Net { name: "SHUNT_LO".into(), pins: vec!["R1.2".into()] },
        ],
        footprints: vec![tie, shunt],
        ..Default::default()
    };
    let at = |x: f64, y: f64| Point { x: mm(x), y: mm(y) };
    let design = Design {
        schema: eda_model::ir::SCHEMA_VERSION,
        provenance: Provenance { engine_version: "0".into(), intent_hash: "net_tie".into(), seed: 0, stage_hashes: vec![] },
        schematic: None,
        nets: None,
        placement: Some(PlacementSection {
            outline: vec![at(0.0, 0.0), at(40.0, 0.0), at(40.0, 40.0), at(0.0, 40.0)],
            // R1's pad 1 spans x 16.5 .. 18.5; NT1's pad 1 (at x - 0.5) is on it, its pad 2 (at x + 0.5, 0.25 round) 0.45 mm clear of it
            footprints: vec![
                FootprintInstance { id: "NT1".into(), at: at(18.7, 20.0), rot: 0, side: Side::Top, label: Default::default() },
                FootprintInstance { id: "R1".into(), at: at(20.0, 20.0), rot: 0, side: Side::Top, label: Default::default() },
            ],
            modules: vec![],
        }),
        routing: None,
        drawings: None,
        footprint_library: None,
        sheet_contents: None,
        bus_aliases: vec![],
        symbol_library: None,
    };
    (design, model)
}

/// The `(footprint ..)` block of `reference` in the written board.
fn block<'a>(text: &'a str, reference: &str) -> &'a str {
    let at = text.find(&format!("(property \"Reference\" \"{reference}\"")).expect("footprint");
    let begin = text[..at].rfind("\t(footprint ").unwrap();
    let end = text[at..].find("\n\t(footprint ").map_or(text.len(), |i| at + i);
    &text[begin..end]
}

#[test]
fn the_library_footprints_settings_are_read_with_it() {
    let fp = parse_footprint_file(NET_TIE, TIE).unwrap();
    let lib = fp.library.as_deref().expect("a library file's footprint carries its settings");
    let a = lib.attributes.expect("(attr ..)");
    assert!(!a.smd && !a.through_hole && a.exclude_from_position_files && a.exclude_from_bom && a.allow_missing_courtyard, "{a:?}");
    assert_eq!(lib.settings.net_tie_pad_groups, vec!["1, 2".to_string()]);
    assert!(lib.is_net_tie() && lib.no_courtyard && !lib.settings.duplicate_pad_numbers_are_jumpers);
    assert_eq!(lib.pads.len(), 2);
    assert!(lib.pads.iter().all(|p| p.no_paste && p.no_mask), "the tie's pads are on F.Cu alone: {:?}", lib.pads);
    // the attributes the board's footprint has unless edited: the library's (`FOOTPRINT::GetAttributes` of the clone); DNP and Exclude from BOM also from the symbol
    assert_eq!(FootprintAttrs::derived(&fp, false, false), FootprintAttrs { kind: FootprintKind::Unspecified, board_only: false, exclude_from_pos_files: true, exclude_from_bom: true, dnp: false, allow_missing_courtyard: true });
    assert!(FootprintAttrs::derived(&fp, true, false).dnp);
    // and the Footprint Editor's copy of it says the same (`LibraryFootprint::from_engine_footprint` / `to_engine_footprint`)
    let copy = eda_model::ir::LibraryFootprint::from_engine_footprint(&fp);
    assert!(copy.attributes.exclude_from_bom && copy.attributes.allow_missing_courtyard && copy.settings.is_net_tie());
    assert_eq!(copy.to_engine_footprint().library.as_deref().and_then(|l| l.attributes), lib.attributes);
}

#[test]
fn a_net_tie_put_on_the_board_from_the_schematic_keeps_its_attributes_net_ties_pad_layers_and_no_courtyard() {
    let (design, model) = board();
    let text = export_kicad_pcb(&design, &model, &ExportMeta { date: "2026-01-01", title: "net_tie" }).unwrap();
    let nt = block(&text, "NT1");
    assert!(nt.contains("(attr exclude_from_pos_files exclude_from_bom allow_missing_courtyard)"), "{nt}");
    assert!(!nt.contains("(attr smd"), "{nt}");
    assert!(nt.contains("(net_tie_pad_groups \"1, 2\")"), "{nt}");
    assert_eq!(nt.matches("(layers \"F.Cu\")").count(), 2, "both pads on F.Cu alone, no paste and no mask opening: {nt}");
    assert!(!nt.contains("CrtYd"), "no courtyard is made up for a footprint that draws none: {nt}");
    // the shunt, no library behind it, is as before: its type from its pads and the courtyard box the placer keeps clear
    let r1 = block(&text, "R1");
    assert!(r1.contains("(attr smd)") && r1.contains("(layer \"F.CrtYd\")") && r1.contains("(layers \"F.Cu\" \"F.Paste\" \"F.Mask\")"), "{r1}");
    assert!(!r1.contains("net_tie_pad_groups"), "{r1}");
}

/// A footprint whose record came from a board file is written as the file had it, not with the library's settings (`library_facts_in_effect`): the record of the
/// footprint itself holds them, an edit of them included.
#[test]
fn a_record_of_the_footprints_own_file_wins_over_the_library() {
    let (mut design, model) = board();
    let mut record: eda_model::ir::FootprintExtra = serde_json::from_value(serde_json::json!({ "id": "NT1", "source_name": TIE })).unwrap();
    record.net_tie_pad_groups = vec!["1, 2".into()];
    design.drawings.get_or_insert_with(Default::default).footprint_extras.push(record);
    let text = export_kicad_pcb(&design, &model, &ExportMeta { date: "2026-01-01", title: "net_tie" }).unwrap();
    let nt = block(&text, "NT1");
    assert_eq!(nt.matches("(net_tie_pad_groups").count(), 1, "written once: {nt}");
}

fn kicad_cli() -> Option<PathBuf> {
    let out = Command::new("which").arg("kicad-cli").output().ok()?;
    let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !p.is_empty()).then(|| PathBuf::from(p))
}

fn drc(cli: &Path, pcb: &Path) -> serde_json::Value {
    let report = pcb.with_extension("drc.json");
    let out = Command::new(cli).args(["pcb", "drc", "--format", "json", "--severity-all", "-o"]).arg(&report).arg(pcb).output().expect("kicad-cli runs");
    assert!(report.exists(), "kicad-cli pcb drc wrote no report: {}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_str(&std::fs::read_to_string(&report).unwrap()).unwrap()
}

/// Slow tier (`EDA_SLOW_TESTS=1`, kicad-cli): kicad-cli's DRC finds no short, clearance, solder mask bridge or courtyard overlap at the net tie, and its position file
/// leaves the tie out.
#[test]
fn kicad_cli_takes_the_net_tie_as_one_and_leaves_it_out_of_the_position_file() {
    if std::env::var_os("EDA_SLOW_TESTS").is_none() {
        eprintln!("skipped: slow test; set EDA_SLOW_TESTS=1 to run it");
        return;
    }
    let Some(cli) = kicad_cli() else {
        eprintln!("kicad-cli not found; skipping");
        return;
    };
    let (design, model) = board();
    let text = export_kicad_pcb(&design, &model, &ExportMeta { date: "2026-01-01", title: "net_tie" }).unwrap();
    let dir = std::env::temp_dir().join(format!("eda_net_tie_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let pcb = dir.join("net_tie.kicad_pcb");
    std::fs::write(&pcb, &text).unwrap();

    let report = drc(&cli, &pcb);
    let found: Vec<(String, String)> = report["violations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| (v["type"].as_str().unwrap_or_default().to_string(), v["description"].as_str().unwrap_or_default().to_string()))
        .filter(|(t, _)| ["shorting_items", "clearance", "solder_mask_bridge", "courtyards_overlap", "missing_courtyard", "net_conflict"].contains(&t.as_str()))
        .collect();
    assert!(found.is_empty(), "kicad-cli reports at the net tie: {found:?}");

    let pos = dir.join("net_tie.csv");
    let out = Command::new(&cli).args(["pcb", "export", "pos", "--format", "csv", "--units", "mm", "-o"]).arg(&pos).arg(&pcb).output().unwrap();
    let listed = std::fs::read_to_string(&pos).unwrap_or_else(|_| panic!("no position file: {}", String::from_utf8_lossy(&out.stderr)));
    assert!(listed.contains("\"R1\"") && !listed.contains("\"NT1\""), "the tie is excluded from the position file:\n{listed}");
    let _ = std::fs::remove_dir_all(&dir);
}
