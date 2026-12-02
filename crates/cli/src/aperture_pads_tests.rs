//! A library footprint's pads on no copper layer (`PAD::IsAperturePad`: `Package_TO_SOT_SMD:TDSON-8-1`'s eight paste windows and its drain's mask opening) and its
//! pads' own margins stay with the board's footprint through what KiCad keeps them through (dog-board-todo, the independent review of the aperture-pad fix):
//!
//! * Ctrl+E and Update Footprint on Board (`LoadFootprintFromBoard`, `SaveFootprintToBoard`): the editor's copy is a clone of the board footprint, every pad with it,
//!   and the board's footprint is the copy again;
//! * Update Footprint from Library of a part on the back (`ExchangeFootprint` flips the library's footprint onto the back);
//! * a flip of a footprint read from a board file (`FOOTPRINT::Flip` flips every pad, its layers to the other side).
//!
//! Each written board has every pad once, on the footprint's side, where the same footprint put on that side from the library has it; and reads back the same.

use super::tests::scratch;
use super::{load, step};
use eda_model::ir::{BoardFootprintCopy, Design, FootprintInstance, PlacementSection, Point, Provenance, Side};
use eda_model::units::mm;
use eda_model::{ConstraintModel, Net, Part, Pin, PinKind};
use eda_ops::fp_editor::FpEditorCmd;
use eda_ops::{Cmd, ExchangeOptions};
use std::path::{Path, PathBuf};

const TDSON: &str = include_str!("../../kicad/tests/fixtures/TDSON-8-1.kicad_mod");
const NAME: &str = "Lib:TDSON-8-1";

/// Q1 on the top, Q2 on the bottom turned a quarter, Q3 on the bottom: TDSON-8-1 from the board's project library `Lib`, put on the board from the intent (no record:
/// the board writes the library footprint's own pads).
fn board(name: &str) -> PathBuf {
    board_with(name, &[("Q1", 0, Side::Top), ("Q2", 90_000, Side::Bottom), ("Q3", 0, Side::Bottom)], &[])
}

/// [`board`] with the parts at `poses`, at the places `at` gives (the default row where it gives none).
fn board_with(name: &str, poses: &[(&str, u32, Side)], at_of: &[(&str, Point)]) -> PathBuf {
    let dir = scratch(&format!("aperture_{name}"));
    let lib = dir.join("libs").join("Lib.pretty");
    std::fs::create_dir_all(&lib).unwrap();
    std::fs::write(lib.join("TDSON-8-1.kicad_mod"), TDSON).unwrap();
    assert_eq!(crate::library_tables::add_library(&dir, br#"{"kind":"footprint","path":"${KIPRJMOD}/libs/Lib.pretty"}"#)["ok"], true);
    let part = |r: &str| Part {
        reference: r.into(),
        mpn: None,
        lcsc: None,
        value: Some("BSC028N06LS3".into()),
        package: None,
        footprint: Some(NAME.into()),
        pins: ["1", "2", "3", "4", "5"].iter().map(|n| Pin { number: (*n).into(), name: None, kind: PinKind::Passive }).collect(),
        body_nm: None,
        symbol: None,
        datasheet: None,
        edge: None,
    };
    let mut nets = vec![Net { name: "S".into(), pins: vec![] }, Net { name: "D".into(), pins: vec![] }];
    for (r, _, _) in poses.iter() {
        nets[0].pins.extend(["1", "2", "3"].iter().map(|n| format!("{r}.{n}")));
        nets[1].pins.push(format!("{r}.5"));
    }
    let model = ConstraintModel { parts: poses.iter().map(|(r, _, _)| part(r)).collect(), nets, ..Default::default() };
    let intent = dir.join("intent.yaml");
    std::fs::write(&intent, serde_yaml::to_string(&model).unwrap()).unwrap();
    let at = |x: f64, y: f64| Point { x: mm(x), y: mm(y) };
    let design = Design {
        schema: eda_model::ir::SCHEMA_VERSION,
        provenance: Provenance { engine_version: "t".into(), intent_hash: "aperture".into(), seed: 0, stage_hashes: vec![] },
        schematic: None,
        nets: None,
        placement: Some(PlacementSection {
            outline: vec![at(0.0, 0.0), at(60.0, 0.0), at(60.0, 30.0), at(0.0, 30.0)],
            footprints: poses
                .iter()
                .enumerate()
                .map(|(i, (r, rot, side))| {
                    let place = at_of.iter().find(|(q, _)| q == r).map(|(_, p)| *p).unwrap_or_else(|| at(10.0 + 15.0 * i as f64, 15.0));
                    FootprintInstance { id: (*r).into(), at: place, rot: *rot, side: *side, label: Default::default() }
                })
                .collect(),
            modules: vec![],
        }),
        routing: None,
        drawings: None,
        footprint_library: None,
        sheet_contents: None,
        bus_aliases: vec![],
        symbol_library: None,
    };
    super::save(&dir, &design).unwrap();
    let meta = super::Meta { intent: intent.display().to_string(), snap_nm: mm(0.1), spacing_nm: mm(0.3) };
    std::fs::write(dir.join("board.json"), serde_json::to_string_pretty(&meta).unwrap()).unwrap();
    dir
}

/// The board as written.
fn pcb(dir: &Path) -> String {
    let (_, design, model) = load(dir).unwrap();
    eda_kicad::export_kicad_pcb(&design, &model, &eda_kicad::ExportMeta { date: "2026-12-01", title: "aperture" }).unwrap()
}

/// A board directory read from the board file `text`, as File > Open of a KiCad board makes it.
fn imported(text: &str, name: &str) -> PathBuf {
    let dir = scratch(&format!("aperture_import_{name}"));
    let file = dir.join("board.kicad_pcb");
    std::fs::write(&file, text).unwrap();
    let out = dir.join("board");
    crate::import_kicad::run(&[file.display().to_string(), "-o".into(), out.display().to_string()]).unwrap();
    out
}

/// The `(footprint ..)` of `reference` in the board file `text`.
fn block<'a>(text: &'a str, reference: &str) -> &'a str {
    let at = text.find(&format!("(property \"Reference\" \"{reference}\"")).expect("footprint");
    let begin = text[..at].rfind("\t(footprint ").unwrap();
    let end = text[at..].find("\n\t(footprint ").map_or(text.len(), |i| at + i);
    &text[begin..end]
}

/// The numbers after `(tag ` in `s`.
fn nums(s: &str, tag: &str) -> Vec<f64> {
    let Some(i) = s.find(&format!("({tag} ")) else { return Vec::new() };
    s[i + tag.len() + 2..].split(')').next().unwrap().split_whitespace().filter_map(|t| t.parse().ok()).collect()
}

/// One pad of a footprint as the board has it, in board coordinates (5 um steps): its centre; its outline -- the corners of its rectangle, or of a custom pad's anchor
/// and every point of its primitives -- turned by the pad's angle, sorted; its shape, corner ratio, chamfer and layers. The same pad whichever frame the file writes its
/// footprint in (a back footprint half a turn round in its own frame and back in its orientation, or not, a custom pad's primitives turned or its angle: the same
/// board geometry), and a different one for any mistake of place, angle, mirror or primitives.
type Placed = (i64, i64, Vec<(i64, i64)>, String);

/// The pads numbered `""` of `reference` (the ones on no copper), each as [`Placed`].
fn aperture_pads(text: &str, reference: &str) -> Vec<Placed> {
    let b = block(text, reference);
    let fp_at = nums(b.lines().map(str::trim).find(|l| l.starts_with("(at ")).expect("the footprint's place"), "at");
    let (fx, fy, fa) = (fp_at[0], fp_at[1], fp_at.get(2).copied().unwrap_or(0.0).to_radians());
    // KiCad's `RotatePoint` (y down): any rotation, as long as both files are read alike -- a half turn is the same whichever its sense
    let turn = |(x, y): (f64, f64), a: f64| (x * a.cos() + y * a.sin(), -x * a.sin() + y * a.cos());
    let q = |v: f64| (v * 200.0).round() as i64;
    let mut out: Vec<Placed> = b
        .lines()
        .map(str::trim)
        .filter(|l| is_aperture_line(l))
        .map(|l| {
            let at = nums(l, "at");
            let (dx, dy) = turn((at[0], at[1]), fa);
            let (cx, cy) = (fx + dx, fy + dy);
            // the pad's angle in the file is its angle on the board
            let pa = at.get(2).copied().unwrap_or(0.0).to_radians();
            let size = nums(l, "size");
            let (w, h) = (size[0] / 2.0, size[1] / 2.0);
            let mut local: Vec<(f64, f64)> = vec![(-w, -h), (w, -h), (w, h), (-w, h)];
            if let Some(p) = l.find("(primitives") {
                let prims = &l[p..];
                for tag in ["xy", "start", "end", "mid", "center"] {
                    let mut rest = prims;
                    while let Some(k) = rest.find(&format!("({tag} ")) {
                        let v = nums(&rest[k..], tag);
                        local.push((v[0], v[1]));
                        rest = &rest[k + 1..];
                    }
                }
            }
            let mut outline: Vec<(i64, i64)> = local.into_iter().map(|p| turn(p, pa)).map(|(x, y)| (q(cx + x), q(cy + y))).collect();
            outline.sort();
            let shape = l.split_whitespace().nth(3).unwrap_or("").to_string();
            let token = |t: &str| l.find(&format!("({t} ")).map(|k| l[k..].split(')').next().unwrap().to_string()).unwrap_or_default();
            let layers = token("layers");
            (q(cx), q(cy), outline, format!("{shape} {} {} {layers}", token("roundrect_rratio"), token("chamfer")))
        })
        .collect();
    out.sort();
    out
}

/// A `(pad "" ..)` line on no copper layer.
fn is_aperture_line(l: &str) -> bool {
    l.starts_with("(pad \"\" ") && !l[l.find("(layers ").unwrap()..].split(')').next().unwrap().contains(".Cu\"")
}

/// Every pad uuid of the board file `text`, and the uuids of `reference`'s pads numbered `""` in file order.
fn pad_uuids(text: &str) -> Vec<String> {
    text.lines().map(str::trim).filter(|l| l.starts_with("(pad ")).filter_map(|l| l.split("(uuid \"").nth(1)).map(|u| u.split('"').next().unwrap().to_string()).collect()
}

/// The uuids of `reference`'s pads on no copper, pad by pad in file order (not a set: a swap of two pads' uuids is a difference).
fn aperture_uuids(text: &str, reference: &str) -> Vec<String> {
    block(text, reference).lines().map(str::trim).filter(|l| is_aperture_line(l)).filter_map(|l| l.split("(uuid \"").nth(1)).map(|u| u.split('"').next().unwrap().to_string()).collect()
}

/// `now` is `kept` with `gone` of its pads taken out, the others pad by pad in the same order with the same uuids.
fn assert_kept_pad_by_pad(now: &[String], kept: &[String], gone: usize, what: &str) {
    assert_eq!(now.len() + gone, kept.len(), "{what}: {now:?} vs {kept:?}");
    let mut rest = kept.iter();
    assert!(now.iter().all(|u| rest.any(|k| k == u)), "{what}: the pads left keep their uuids pad by pad: {now:?} vs {kept:?}");
}

/// No two pads of the board share a uuid (KiCad gives each a uuid of its own: `fixUuid`, `KIID()`).
fn assert_unique_pad_uuids(text: &str, what: &str) {
    let all = pad_uuids(text);
    let mut seen = std::collections::BTreeSet::new();
    let dup: Vec<&String> = all.iter().filter(|u| !seen.insert(u.as_str())).collect();
    assert!(dup.is_empty(), "{what}: pads sharing a uuid: {dup:?}");
}

fn pad_line<'a>(text: &'a str, reference: &str, number: &str) -> &'a str {
    block(text, reference).lines().map(str::trim).find(|l| l.starts_with(&format!("(pad \"{number}\" "))).unwrap_or_else(|| panic!("{reference}.{number}"))
}

/// What the board says of `reference` that the library footprint says: its nine pads on no copper on its side, pins 1-4's paste margin, the drain on copper alone.
fn assert_library_pads(text: &str, reference: &str, side: Side, what: &str) {
    let all = aperture_pads(text, reference);
    let (paste, mask, cu) = if side == Side::Top { ("F.Paste", "F.Mask", "F.Cu") } else { ("B.Paste", "B.Mask", "B.Cu") };
    assert_eq!(all.len(), 9, "{what}: {reference} has its nine pads on no copper, once each: {all:#?}\n{}", block(text, reference));
    assert_eq!(all.iter().filter(|p| p.3.ends_with(&format!("(layers \"{paste}\""))).count(), 8, "{what}: {reference}'s paste windows on {paste}: {all:#?}");
    assert_eq!(all.iter().filter(|p| p.3.ends_with(&format!("(layers \"{mask}\""))).count(), 1, "{what}: {reference}'s mask opening on {mask}: {all:#?}");
    for n in ["1", "2", "3", "4"] {
        assert!(pad_line(text, reference, n).contains("(solder_paste_margin -0.05)"), "{what}: {reference}.{n} keeps its paste margin: {}", pad_line(text, reference, n));
    }
    assert!(pad_line(text, reference, "5").contains(&format!("(layers \"{cu}\")")), "{what}: {reference}'s drain on copper alone: {}", pad_line(text, reference, "5"));
}

#[test]
fn ctrl_e_and_update_footprint_on_board_keep_the_aperture_pads_and_the_pads_margins() {
    let dir = board("editor");
    let before = pcb(&dir);
    for (r, side) in [("Q1", Side::Top), ("Q2", Side::Bottom)] {
        assert_library_pads(&before, r, side, "placed");
        step(&dir, Cmd::FpEditor(FpEditorCmd::OpenFromBoard { reference: r.into() }), false, "test").unwrap();
        let key = BoardFootprintCopy::key_of(r);
        let (_, design, _) = load(&dir).unwrap();
        let copy = design.footprint_library.as_ref().unwrap().by_name(&key).unwrap().clone();
        // the clone has every pad: the five on copper, the nine on none, the margins and the layer sets
        let apertures: Vec<_> = copy.pads.iter().filter(|p| p.number.is_empty()).collect();
        assert_eq!(apertures.len(), 9, "{r}: the copy's pads on no copper");
        assert_eq!(apertures.iter().filter(|p| p.layers == ["F.Paste"]).count(), 8, "{r}: in the copy's frame, the front");
        let pad = |n: &str| copy.pads.iter().find(|p| p.number == n).unwrap();
        assert_eq!(pad("1").kicad.solder_paste_margin, Some(mm(-0.05)), "{r}: pin 1's paste margin");
        assert_eq!(pad("5").layers, ["F.Cu"], "{r}: the drain on copper alone");
        // saved to a library, the copy is the library's footprint (`FOOTPRINT_EDIT_FRAME::SaveFootprint`)
        let file = eda_kicad::export_kicad_mod(&copy);
        assert_eq!(file.matches("(pad \"\" ").count(), 9, "{r}: the copy as a .kicad_mod:\n{file}");
        assert_eq!(file.matches("(solder_paste_margin -0.05)").count(), 4, "{r}: the copy as a .kicad_mod:\n{file}");
        // nothing edited: Update Footprint on Board puts back the footprint it was
        step(&dir, Cmd::FpEditor(FpEditorCmd::SaveToBoard { footprint: key }), false, "test").unwrap();
        let after = pcb(&dir);
        assert_library_pads(&after, r, side, "Ctrl+E, Update Footprint on Board");
        assert_eq!(aperture_pads(&after, r), aperture_pads(&before, r), "{r}: where they were");
    }
    // and again, after an edit of the copy that takes a paste window off: the board's footprint is the copy
    step(&dir, Cmd::FpEditor(FpEditorCmd::OpenFromBoard { reference: "Q2".into() }), false, "test").unwrap();
    let key = BoardFootprintCopy::key_of("Q2");
    let (_, design, _) = load(&dir).unwrap();
    let copy = design.footprint_library.as_ref().unwrap().by_name(&key).unwrap().clone();
    let window = copy.pads.iter().find(|p| p.layers == ["F.Paste"]).unwrap().id.clone();
    step(&dir, Cmd::DeletePad { footprint: key.clone(), id: window }, false, "test").unwrap();
    step(&dir, Cmd::FpEditor(FpEditorCmd::SaveToBoard { footprint: key }), false, "test").unwrap();
    let after = pcb(&dir);
    assert_eq!(aperture_pads(&after, "Q2").len(), 8, "{}", block(&after, "Q2"));
    assert!(aperture_pads(&before, "Q2").iter().filter(|p| aperture_pads(&after, "Q2").contains(p)).count() == 8, "the others where they were");
}

/// The same, for a footprint whose record holds its pads (a board file's): Ctrl+E shows them, an edit of the copy is the board's, on the back too.
#[test]
fn ctrl_e_of_a_board_files_footprint_shows_its_aperture_pads_and_update_on_board_writes_the_copys() {
    let dir = imported(&pcb(&board("editor_record_src")), "editor_record");
    let before = pcb(&dir);
    for (r, side) in [("Q1", Side::Top), ("Q2", Side::Bottom)] {
        assert_library_pads(&before, r, side, "read from the file");
        step(&dir, Cmd::FpEditor(FpEditorCmd::OpenFromBoard { reference: r.into() }), false, "test").unwrap();
        let key = BoardFootprintCopy::key_of(r);
        let (_, design, _) = load(&dir).unwrap();
        let copy = design.footprint_library.as_ref().unwrap().by_name(&key).unwrap().clone();
        assert_eq!(copy.pads.iter().filter(|p| p.layers == ["F.Paste"]).count(), 8, "{r}: the copy's paste windows, at the front");
        assert_eq!(copy.pads.iter().filter(|p| p.layers == ["F.Mask"]).count(), 1, "{r}");
        step(&dir, Cmd::FpEditor(FpEditorCmd::SaveToBoard { footprint: key.clone() }), false, "test").unwrap();
        let after = pcb(&dir);
        assert_eq!(block(&after, r), block(&before, r), "{r}: nothing edited, the footprint as it was");
        // a paste window taken off in the copy
        step(&dir, Cmd::FpEditor(FpEditorCmd::OpenFromBoard { reference: r.into() }), false, "test").unwrap();
        let (_, design, _) = load(&dir).unwrap();
        let copy = design.footprint_library.as_ref().unwrap().by_name(&key).unwrap().clone();
        let window = copy.pads.iter().find(|p| p.layers == ["F.Paste"]).unwrap().id.clone();
        step(&dir, Cmd::DeletePad { footprint: key.clone(), id: window }, false, "test").unwrap();
        step(&dir, Cmd::FpEditor(FpEditorCmd::SaveToBoard { footprint: key }), false, "test").unwrap();
        let after = pcb(&dir);
        let now = aperture_pads(&after, r);
        assert_eq!(now.len(), 8, "{r}: {}", block(&after, r));
        assert_eq!(now.iter().filter(|p| aperture_pads(&before, r).contains(p)).count(), 8, "{r}: the others where they were: {now:#?}");
        // and it reads back so
        let back = pcb(&imported(&after, &format!("editor_record_back_{r}")));
        assert_eq!(aperture_pads(&back, r), now, "{r}: read back");
    }
}

/// Update Footprint from Library on the back (and the front): the library's footprint flipped onto the back, every pad of it where the same footprint put there has it.
#[test]
fn update_footprint_from_library_keeps_the_aperture_pads_of_a_part_on_the_back() {
    let dir = board("exchange");
    let before = pcb(&dir);
    step(&dir, Cmd::ExchangeFootprints { references: vec!["Q1".into(), "Q2".into(), "Q3".into()], footprint: None, options: ExchangeOptions::update(), library: Default::default(), library_items: Default::default() }, false, "test").unwrap();
    let (_, design, _) = load(&dir).unwrap();
    assert!(design.drawings.as_ref().unwrap().footprint_extras.iter().filter(|e| e.from_library).count() == 3, "the exchange gave each the library's record");
    let after = pcb(&dir);
    assert_unique_pad_uuids(&after, "three footprints updated from one library footprint");
    for (r, side) in [("Q1", Side::Top), ("Q2", Side::Bottom), ("Q3", Side::Bottom)] {
        assert_library_pads(&after, r, side, "updated");
        assert_eq!(aperture_pads(&after, r), aperture_pads(&before, r), "{r}: where the library footprint put there has them");
        // read back and written again: the same
        let back = pcb(&imported(&after, &format!("exchange_back_{r}")));
        assert_eq!(aperture_pads(&back, r), aperture_pads(&after, r), "{r}: read back");
    }
}

/// A board file's footprint flipped: its pads on no copper go to the other side with it, mirrored, as the library's footprint put on that side has them.
#[test]
fn a_flip_of_a_board_files_footprint_takes_its_aperture_pads_to_the_other_side() {
    let fresh = board("flip_fresh");
    let dir = imported(&pcb(&fresh), "flip");
    for r in ["Q1", "Q2"] {
        step(&dir, Cmd::Flip { part: r.into() }, false, "test").unwrap();
        step(&fresh, Cmd::Flip { part: r.into() }, false, "test").unwrap();
    }
    let (_, d1, _) = load(&dir).unwrap();
    let (_, d2, _) = load(&fresh).unwrap();
    let poses = |d: &Design| d.placement.as_ref().unwrap().footprints.iter().map(|f| (f.id.clone(), f.at, f.side)).collect::<Vec<_>>();
    assert_eq!(poses(&d1), poses(&d2), "the same flips");
    let (flipped, want) = (pcb(&dir), pcb(&fresh));
    // and the library's footprint put straight at the poses the flips left (no flip, no record: the form kicad-cli finds the library's, `kicad_cli_finds_..`)
    let after: Vec<(String, Point, u32, Side)> = d1.placement.as_ref().unwrap().footprints.iter().map(|f| (f.id.clone(), f.at, f.rot, f.side)).collect();
    let poses: Vec<(&str, u32, Side)> = after.iter().map(|(r, _, rot, side)| (r.as_str(), *rot, *side)).collect();
    let places: Vec<(&str, Point)> = after.iter().map(|(r, at, _, _)| (r.as_str(), *at)).collect();
    let placed = pcb(&board_with("flip_placed", &poses, &places));
    for (r, side) in [("Q1", Side::Bottom), ("Q2", Side::Top), ("Q3", Side::Bottom)] {
        assert_library_pads(&flipped, r, side, "flipped");
        assert_eq!(aperture_pads(&flipped, r), aperture_pads(&want, r), "{r}: where the library's footprint flipped has them");
        assert_eq!(aperture_pads(&flipped, r), aperture_pads(&placed, r), "{r}: where the library's footprint placed there has them");
        // read back and written again: the same pads, once
        let back = pcb(&imported(&flipped, &format!("flip_back_{r}")));
        assert_eq!(aperture_pads(&back, r), aperture_pads(&flipped, r), "{r}: read back");
    }
    // and flipped back: as the file had them
    let original = pcb(&imported(&pcb(&board("flip_original")), "flip_original"));
    for r in ["Q1", "Q2"] {
        step(&dir, Cmd::Flip { part: r.into() }, false, "test").unwrap();
    }
    let back = pcb(&dir);
    for r in ["Q1", "Q2", "Q3"] {
        assert_eq!(aperture_pads(&back, r), aperture_pads(&original, r), "{r}: flipped twice");
    }
}

/// kicad-cli's library parity DRC (`FOOTPRINT::FootprintNeedsUpdate`, `lib_footprint_mismatch`) of the board in `dir` against its library `Lib`: the
/// `lib_footprint_*` violations of the footprints `references`.
fn library_differences(dir: &Path, references: &[&str]) -> Vec<String> {
    let (_, _, model) = load(dir).unwrap();
    let work = dir.join("library_parity");
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(work.join("home")).unwrap();
    std::fs::write(work.join("board.kicad_pcb"), pcb(dir)).unwrap();
    let pro = eda_kicad::export_kicad_pro(&model).replace("\"lib_footprint_issues\": \"ignore\"", "\"lib_footprint_issues\": \"error\"").replace("\"lib_footprint_mismatch\": \"ignore\"", "\"lib_footprint_mismatch\": \"error\"");
    std::fs::write(work.join("board.kicad_pro"), pro).unwrap();
    let lib = std::fs::canonicalize(dir.join("libs").join("Lib.pretty")).unwrap();
    std::fs::write(work.join("fp-lib-table"), format!("(fp_lib_table\n  (version 7)\n  (lib (name \"Lib\")(type \"KiCad\")(uri \"{}\")(options \"\")(descr \"\"))\n)\n", lib.display())).unwrap();
    let report = work.join("drc.json");
    let cli = std::env::var_os("EDA_KICAD_CLI").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("kicad-cli"));
    std::process::Command::new(cli)
        .env_remove("KICAD_PATH")
        .env("HOME", work.join("home"))
        .args(["pcb", "drc", "--format", "json", "--severity-all", "-o"])
        .arg(&report)
        .arg(work.join("board.kicad_pcb"))
        .output()
        .expect("kicad-cli runs");
    let drc: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&report).expect("kicad-cli wrote its DRC")).unwrap();
    drc["violations"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|v| v["type"].as_str().is_some_and(|t| t.starts_with("lib_footprint")))
        .map(|v| format!("{}: {}", v["type"].as_str().unwrap_or("?"), v["items"][0]["description"].as_str().unwrap_or("?")))
        .filter(|d| references.iter().any(|r| d.contains(&format!(" {r} ")) || d.ends_with(&format!(" {r}")) || d.contains(&format!("{r} ("))))
        .collect()
}

/// Against kicad-cli (`EDA_SLOW_TESTS=1`): placed from the library on either side, after Ctrl+E and Update Footprint on Board, and after Update Footprint from
/// Library on either side, KiCad finds every footprint its library's (`lib_footprint_mismatch`: every pad and margin of it there, on its side; the mask opening, a
/// custom pad, flipped as `PAD::Flip` flips it). (A board file's footprint flipped is not its library's to kicad-cli whatever its pads -- its courtyard items and its
/// 3D model's turn, dog-board-todo -- so its pads are held against the library's footprint flipped here, `a_flip_of_a_board_files_footprint_..`.)
#[test]
fn kicad_cli_finds_the_footprints_the_librarys_placed_after_ctrl_e_and_after_an_update() {
    if std::env::var_os("EDA_SLOW_TESTS").is_none() {
        eprintln!("skipped: slow test; set EDA_SLOW_TESTS=1 to run it");
        return;
    }
    let all = ["Q1", "Q2", "Q3"];
    let dir = board("parity_editor");
    let probe = library_differences(&dir, &all);
    assert!(probe.is_empty(), "as placed: {probe:#?}");
    for r in ["Q1", "Q2"] {
        step(&dir, Cmd::FpEditor(FpEditorCmd::OpenFromBoard { reference: r.into() }), false, "test").unwrap();
        step(&dir, Cmd::FpEditor(FpEditorCmd::SaveToBoard { footprint: BoardFootprintCopy::key_of(r) }), false, "test").unwrap();
    }
    let found = library_differences(&dir, &all);
    assert!(found.is_empty(), "Ctrl+E, Update Footprint on Board: {found:#?}");

    let dir = board("parity_exchange");
    step(&dir, Cmd::ExchangeFootprints { references: all.iter().map(|r| r.to_string()).collect(), footprint: None, options: ExchangeOptions::update(), library: Default::default(), library_items: Default::default() }, false, "test").unwrap();
    let found = library_differences(&dir, &all);
    assert!(found.is_empty(), "Update Footprint from Library: {found:#?}");
}

/// The copy's pads keep their uuids through Ctrl+E and Update Footprint on Board, and no two pads of the board share one: a copper pad numbered `""` added in the copy
/// (a fiducial, a mounting pad) is no pad on no copper's place (`pad:#1`), and the pads on no copper left after one is deleted keep theirs (`fixUuid`).
#[test]
fn ctrl_e_and_update_footprint_on_board_keep_every_pads_uuid_and_give_none_twice() {
    let dir = board("uuids_library");
    let before = pcb(&dir);
    assert_unique_pad_uuids(&before, "placed");
    for r in ["Q1", "Q2"] {
        let kept = aperture_uuids(&before, r);
        assert_eq!(kept.len(), 9);
        // a copper pad numbered "" added in the copy
        step(&dir, Cmd::FpEditor(FpEditorCmd::OpenFromBoard { reference: r.into() }), false, "test").unwrap();
        let key = BoardFootprintCopy::key_of(r);
        let (_, design, _) = load(&dir).unwrap();
        let copy = design.footprint_library.as_ref().unwrap().by_name(&key).unwrap().clone();
        let mut pad = copy.pads.iter().find(|p| p.number == "1").unwrap().clone();
        pad.number = String::new();
        pad.at = Point { x: mm(0.0), y: mm(3.5) };
        pad.layers = vec!["F.Cu".into()];
        step(&dir, Cmd::AddPad { footprint: key.clone(), pad }, false, "test").unwrap();
        step(&dir, Cmd::FpEditor(FpEditorCmd::SaveToBoard { footprint: key.clone() }), false, "test").unwrap();
        let after = pcb(&dir);
        assert_unique_pad_uuids(&after, &format!("{r}: a copper pad numbered \"\" added"));
        assert_eq!(aperture_uuids(&after, r), kept, "{r}: the pads on no copper keep their uuids, pad by pad");
    }
}

/// A paste window deleted in Ctrl+E's copy: the other pads on no copper keep their uuids on the board (`fixUuid`), on the front and the back.
#[test]
fn a_paste_window_deleted_in_ctrl_e_leaves_the_others_their_uuids() {
    let dir = board("uuids_deleted");
    let before = pcb(&dir);
    for r in ["Q1", "Q2"] {
        let kept = aperture_uuids(&before, r);
        let key = BoardFootprintCopy::key_of(r);
        step(&dir, Cmd::FpEditor(FpEditorCmd::OpenFromBoard { reference: r.into() }), false, "test").unwrap();
        let (_, design, _) = load(&dir).unwrap();
        let copy = design.footprint_library.as_ref().unwrap().by_name(&key).unwrap().clone();
        let window = copy.pads.iter().filter(|p| p.layers == ["F.Paste"]).nth(2).unwrap().id.clone();
        step(&dir, Cmd::DeletePad { footprint: key.clone(), id: window }, false, "test").unwrap();
        step(&dir, Cmd::FpEditor(FpEditorCmd::SaveToBoard { footprint: key }), false, "test").unwrap();
        let after = pcb(&dir);
        assert_unique_pad_uuids(&after, &format!("{r}: a paste window deleted"));
        assert_kept_pad_by_pad(&aperture_uuids(&after, r), &kept, 1, &format!("{r}: the other eight keep their uuids"));
    }
}

/// `text` with the first paste window of `reference` on the drain's net (a board file may give a pad on no copper a net); that pad's uuid and the net's name.
fn with_net_on_a_window(text: &str, reference: &str) -> (String, String, String) {
    let b = block(text, reference);
    let drain = b.lines().map(str::trim).find(|l| l.starts_with("(pad \"5\" ")).unwrap();
    let net = drain[drain.find("(net ").unwrap()..].split(')').next().unwrap().to_string() + ")";
    let name = net.split('"').nth(1).unwrap().to_string();
    let window = b.lines().map(str::trim).find(|l| l.starts_with("(pad \"\" ") && l.contains("F.Paste") || l.starts_with("(pad \"\" ") && l.contains("B.Paste")).unwrap();
    let uuid = window.split("(uuid \"").nth(1).unwrap().split('"').next().unwrap().to_string();
    let netted = window.replace(" (uuid ", &format!(" {net} (uuid "));
    (text.replacen(window, &netted, 1), uuid, name)
}

/// A board file's pads on no copper keep their uuids and nets through a flip (`FOOTPRINT::Flip` keeps both), and their uuids through Ctrl+E and Update Footprint on
/// Board (`fixUuid`), where they lose their nets (F: `ExchangeFootprint` gives a new pad on no copper layer `NETINFO_LIST::UNCONNECTED`), on the front and the back;
/// no two pads share a uuid.
#[test]
fn a_board_files_aperture_pads_keep_their_uuids_and_nets_through_a_flip_and_ctrl_e() {
    let (text, u1, n1) = with_net_on_a_window(&pcb(&board("netted_src")), "Q1");
    let (text, u2, n2) = with_net_on_a_window(&text, "Q2");
    let dir = imported(&text, "netted");
    let before = pcb(&dir);
    assert_unique_pad_uuids(&before, "read");
    let has_net = |t: &str, u: &str, n: &str| t.lines().any(|l| l.contains(&format!("(uuid \"{u}\")")) && l.contains(&format!("\"{n}\")")));
    assert!(has_net(&before, &u1, &n1) && has_net(&before, &u2, &n2), "the windows' nets as read");
    let kept = [("Q1", aperture_uuids(&before, "Q1")), ("Q2", aperture_uuids(&before, "Q2"))];
    for r in ["Q1", "Q2"] {
        step(&dir, Cmd::Flip { part: r.into() }, false, "test").unwrap();
    }
    let flipped = pcb(&dir);
    assert_unique_pad_uuids(&flipped, "flipped");
    for (r, k) in &kept {
        assert_eq!(&aperture_uuids(&flipped, r), k, "{r}: flipped, the same uuids");
    }
    assert!(has_net(&flipped, &u1, &n1) && has_net(&flipped, &u2, &n2), "flipped, the windows keep their nets");
    // Ctrl+E and Update Footprint on Board, a window (not the netted one) deleted, on the flipped footprints
    for r in ["Q1", "Q2"] {
        step(&dir, Cmd::FpEditor(FpEditorCmd::OpenFromBoard { reference: r.into() }), false, "test").unwrap();
        let key = BoardFootprintCopy::key_of(r);
        let (_, design, _) = load(&dir).unwrap();
        let copy = design.footprint_library.as_ref().unwrap().by_name(&key).unwrap().clone();
        let window = copy.pads.iter().filter(|p| p.layers == ["F.Paste"]).nth(3).unwrap().id.clone();
        step(&dir, Cmd::DeletePad { footprint: key.clone(), id: window }, false, "test").unwrap();
        step(&dir, Cmd::FpEditor(FpEditorCmd::SaveToBoard { footprint: key }), false, "test").unwrap();
    }
    let saved = pcb(&dir);
    assert_unique_pad_uuids(&saved, "Ctrl+E, a window deleted, saved");
    for (r, k) in &kept {
        assert_kept_pad_by_pad(&aperture_uuids(&saved, r), k, 1, &format!("{r}: the other eight keep their uuids"));
    }
    // `SaveFootprintToBoard`'s `ExchangeFootprint` puts every new pad on no copper on no net (`NETINFO_LIST::UNCONNECTED`), matched or not
    assert!(!has_net(&saved, &u1, &n1) && !has_net(&saved, &u2, &n2), "saved, the windows are on no net:\n{}", block(&saved, "Q1"));
    assert!(aperture_lines(&saved, "Q1").iter().chain(aperture_lines(&saved, "Q2").iter()).all(|l| !l.contains("(net ")), "no pad on no copper has a net:\n{}", block(&saved, "Q1"));
    // and read back, the same
    let back = pcb(&imported(&saved, "netted_back"));
    for (r, _) in &kept {
        assert_eq!(aperture_uuids(&back, r), aperture_uuids(&saved, r), "{r}: read back");
    }
    assert!(!has_net(&back, &u1, &n1) && !has_net(&back, &u2, &n2), "read back, no nets");
}

/// The `(pad "" ..)` lines on no copper of `reference`, in file order.
fn aperture_lines<'a>(text: &'a str, reference: &str) -> Vec<&'a str> {
    block(text, reference).lines().map(str::trim).filter(|l| is_aperture_line(l)).collect()
}

/// The uuid of each copper pad of `reference`, by pad (`<number>#<k>`, the k-th pad of that number in file order), sorted by pad: a swap of two pads' uuids is a
/// difference.
fn copper_uuids(text: &str, reference: &str) -> Vec<(String, String)> {
    let mut nth: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    let mut out: Vec<(String, String)> = block(text, reference)
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("(pad ") && !is_aperture_line(l))
        .filter_map(|l| {
            let number = l.split('"').nth(1)?.to_string();
            let u = l.split("(uuid \"").nth(1)?.split('"').next()?.to_string();
            let k = nth.entry(number.clone()).or_insert(0);
            *k += 1;
            Some((format!("{number}#{k}"), u))
        })
        .collect();
    out.sort();
    out
}

/// Each pad on no copper of `reference` (its board geometry, [`Placed`]) with its uuid, sorted by the geometry: a swap of two pads' uuids is a difference.
fn aperture_uuids_by_pad(text: &str, reference: &str) -> Vec<(Placed, String)> {
    let mut out: Vec<(Placed, String)> = aperture_lines(text, reference)
        .into_iter()
        .map(|l| {
            let one = format!("\t(footprint \"x\"\n\t\t(at {})\n\t\t(property \"Reference\" \"{reference}\")\n\t\t{l}\n", block(text, reference).lines().map(str::trim).find(|l| l.starts_with("(at ")).unwrap().trim_start_matches("(at ").trim_end_matches(')'));
            (aperture_pads(&one, reference).remove(0), l.split("(uuid \"").nth(1).unwrap().split('"').next().unwrap().to_string())
        })
        .collect();
    out.sort();
    out
}

/// D (as far as `fixUuid` reaches): a board file's footprint keeps every copper pad's uuid, pad by pad, through Ctrl+E and Update Footprint on Board, and a flip
/// after it (the save put them in the footprint's record, `child_uuids`), on the front and the back; the board written twice is the same. (A flip alone keeps them
/// too: `a_flip_keeps_every_copper_pads_uuid_front_to_back_and_back_to_front`.)
#[test]
fn a_board_files_copper_pads_keep_their_uuids_through_ctrl_e_a_save_and_a_flip() {
    let dir = imported(&pcb(&board("copper_uuids_src")), "copper_uuids");
    let before = pcb(&dir);
    let was: Vec<(&str, Vec<(String, String)>)> = ["Q1", "Q2"].iter().map(|r| (*r, copper_uuids(&before, r))).collect();
    for (r, _) in &was {
        step(&dir, Cmd::FpEditor(FpEditorCmd::OpenFromBoard { reference: (*r).into() }), false, "test").unwrap();
        step(&dir, Cmd::FpEditor(FpEditorCmd::SaveToBoard { footprint: BoardFootprintCopy::key_of(r) }), false, "test").unwrap();
    }
    let saved = pcb(&dir);
    for (r, u) in &was {
        assert_eq!(&copper_uuids(&saved, r), u, "{r}: saved");
    }
    for (r, _) in &was {
        step(&dir, Cmd::Flip { part: (*r).into() }, false, "test").unwrap();
    }
    let flipped = pcb(&dir);
    assert_eq!(pcb(&dir), flipped, "written again, the same");
    for (r, u) in &was {
        assert_eq!(&copper_uuids(&flipped, r), u, "{r}: saved and flipped");
    }
    assert_unique_pad_uuids(&flipped, "saved and flipped");
}

/// G: Update Footprint from Library (pads matched as `matchItemsBySimilarity<PAD>` matches them) leaves a board file's pads on no copper their uuids, front and back,
/// and gives none twice; a pad the library has that the board's footprint did not gets a new one.
#[test]
fn update_footprint_keeps_the_matched_aperture_pads_uuids() {
    let dir = imported(&pcb(&board("update_uuids_src")), "update_uuids");
    // (the board's project library, which the update reads TDSON-8-1 from)
    let lib = dir.join("libs").join("Lib.pretty");
    std::fs::create_dir_all(&lib).unwrap();
    std::fs::write(lib.join("TDSON-8-1.kicad_mod"), TDSON).unwrap();
    assert_eq!(crate::library_tables::add_library(&dir, br#"{"kind":"footprint","path":"${KIPRJMOD}/libs/Lib.pretty"}"#)["ok"], true);
    let before = pcb(&dir);
    let update = |dir: &Path, refs: &[&str]| {
        step(dir, Cmd::ExchangeFootprints { references: refs.iter().map(|r| r.to_string()).collect(), footprint: None, options: ExchangeOptions::update(), library: Default::default(), library_items: Default::default() }, false, "test").unwrap();
    };
    update(&dir, &["Q1", "Q2", "Q3"]);
    let after = pcb(&dir);
    assert_unique_pad_uuids(&after, "updated");
    for r in ["Q1", "Q2", "Q3"] {
        assert_eq!(aperture_uuids_by_pad(&after, r), aperture_uuids_by_pad(&before, r), "{r}: the matched pads keep their uuids, pad by pad");
        assert_eq!(aperture_pads(&after, r), aperture_pads(&before, r), "{r}: where they were");
    }
    // a board whose Q1 lost a window in Ctrl+E: updated, the eight keep theirs and the ninth is new
    step(&dir, Cmd::FpEditor(FpEditorCmd::OpenFromBoard { reference: "Q1".into() }), false, "test").unwrap();
    let key = BoardFootprintCopy::key_of("Q1");
    let (_, design, _) = load(&dir).unwrap();
    let window = design.footprint_library.as_ref().unwrap().by_name(&key).unwrap().pads.iter().find(|p| p.layers == ["F.Paste"]).unwrap().id.clone();
    step(&dir, Cmd::DeletePad { footprint: key.clone(), id: window }, false, "test").unwrap();
    step(&dir, Cmd::FpEditor(FpEditorCmd::SaveToBoard { footprint: key }), false, "test").unwrap();
    let eight = aperture_uuids_by_pad(&pcb(&dir), "Q1");
    assert_eq!(eight.len(), 8);
    update(&dir, &["Q1"]);
    let nine = aperture_uuids_by_pad(&pcb(&dir), "Q1");
    assert_eq!((nine.len(), nine.iter().filter(|u| eight.contains(u)).count()), (9, 8), "the eight keep their uuids pad by pad: {nine:?} vs {eight:?}");
    assert_unique_pad_uuids(&pcb(&dir), "updated after a window was taken off");
    // and on a board made here (the library's pads): the same uuids before and after
    let dir = board("update_uuids_library");
    let before = pcb(&dir);
    update(&dir, &["Q1", "Q2"]);
    let after = pcb(&dir);
    for r in ["Q1", "Q2"] {
        assert_eq!(aperture_uuids_by_pad(&after, r), aperture_uuids_by_pad(&before, r), "{r}: made here, updated, pad by pad");
    }
}

/// `text` with `pad` put into `reference`'s footprint before its first pad on no copper.
fn with_pad_before_the_windows(text: &str, reference: &str, pad: &str) -> String {
    let b = block(text, reference);
    let first = b.lines().find(|l| is_aperture_line(l.trim())).unwrap();
    let indent = &first[..first.len() - first.trim_start().len()];
    let new_block = b.replacen(first, &format!("{indent}{pad}\n{first}"), 1);
    text.replacen(b, &new_block, 1)
}

/// H: a pad on no copper this reader cannot place (here: no `(size ..)`), on a board file's footprint flipped: written on the other side -- its layers flipped and its
/// x mirrored -- and back as it was when flipped back.
#[test]
fn a_pad_that_cannot_be_placed_goes_to_the_other_side_with_a_flip() {
    let odd = "(pad \"\" smd rect (at 1.5 2 0) (layers \"F.Paste\") (uuid \"00000000-0000-0000-0000-0000000000aa\"))";
    let dir = imported(&with_pad_before_the_windows(&pcb(&board("unplaced_flip_src")), "Q1", odd), "unplaced_flip");
    let line = |t: &str| block(t, "Q1").lines().map(str::trim).find(|l| l.contains("0000000000aa")).unwrap_or_else(|| panic!("{}", block(t, "Q1"))).to_string();
    let before = pcb(&dir);
    assert!(line(&before).contains("(layers \"F.Paste\")") && line(&before).contains("(at 1.5 2"), "{}", line(&before));
    step(&dir, Cmd::Flip { part: "Q1".into() }, false, "test").unwrap();
    let flipped = pcb(&dir);
    assert!(line(&flipped).contains("(layers \"B.Paste\")"), "flipped, on the back: {}", line(&flipped));
    assert!(line(&flipped).contains("(at -1.5 2"), "flipped, mirrored: {}", line(&flipped));
    step(&dir, Cmd::Flip { part: "Q1".into() }, false, "test").unwrap();
    assert_eq!(line(&pcb(&dir)), line(&before), "flipped back");
}

/// I and J: a board file's footprint group that holds a pad on no copper keeps it (the reader names it by its place `aperture:<k>`), and the writer and Ctrl+E's copy
/// number those places alike when a pad the reader cannot place comes first: the group still names the same window when written, and after Ctrl+E and Update
/// Footprint on Board.
#[test]
fn a_footprint_group_keeps_its_aperture_pad_through_the_reader_the_writer_and_ctrl_e() {
    let odd = "(pad \"\" smd rect (at 1.5 2 0) (layers \"F.Paste\") (uuid \"00000000-0000-0000-0000-0000000000aa\"))";
    let src = with_pad_before_the_windows(&pcb(&board("group_aperture_src")), "Q1", odd);
    // a group of the footprint: pad 1 and its third paste window
    let b = block(&src, "Q1");
    let uuid_of = |l: &str| l.split("(uuid \"").nth(1).unwrap().split('"').next().unwrap().to_string();
    let pin1 = uuid_of(b.lines().map(str::trim).find(|l| l.starts_with("(pad \"1\" ")).unwrap());
    let window = uuid_of(b.lines().map(str::trim).filter(|l| is_aperture_line(l) && l.contains("F.Paste") && !l.contains("0000000000aa")).nth(2).unwrap());
    let last = b.trim_end().rfind('\n').unwrap();
    let grouped = format!("{}\n\t\t(group \"g\" (uuid \"00000000-0000-0000-0000-0000000000bb\") (members \"{pin1}\" \"{window}\")){}", &b[..last], &b[last..]);
    let dir = imported(&src.replacen(b, &grouped, 1), "group_aperture");
    let members = |t: &str| -> Vec<String> {
        let g = block(t, "Q1").lines().map(str::trim).find(|l| l.starts_with("(group ")).unwrap_or_else(|| panic!("no group:\n{}", block(t, "Q1"))).to_string();
        let mut m: Vec<String> = g[g.find("(members").unwrap()..].split('"').skip(1).step_by(2).map(str::to_string).collect();
        m.sort();
        m
    };
    let mut want = vec![pin1.clone(), window.clone()];
    want.sort();
    assert_eq!(members(&pcb(&dir)), want, "read and written: the group holds pin 1 and that window");
    step(&dir, Cmd::FpEditor(FpEditorCmd::OpenFromBoard { reference: "Q1".into() }), false, "test").unwrap();
    let key = BoardFootprintCopy::key_of("Q1");
    let (_, design, _) = load(&dir).unwrap();
    let copy = design.footprint_library.as_ref().unwrap().by_name(&key).unwrap().clone();
    let g = copy.items.groups.first().expect("the copy has the group");
    assert_eq!(g.member_ids.len(), 2, "the copy's group: {g:?}");
    step(&dir, Cmd::FpEditor(FpEditorCmd::SaveToBoard { footprint: key }), false, "test").unwrap();
    assert_eq!(members(&pcb(&dir)), want, "Ctrl+E and saved: the same members");
}

/// K: a pad added in Ctrl+E's copy identical to one added in an earlier session (and moved since) gets a uuid of its own, not that pad's (its id, a hash of its
/// content, is the same, so the uuid made from it was).
#[test]
fn a_pad_added_like_one_added_before_gets_a_uuid_of_its_own() {
    let dir = board("new_pad_uuids");
    let key = BoardFootprintCopy::key_of("Q1");
    let copy = |dir: &Path| {
        step(dir, Cmd::FpEditor(FpEditorCmd::OpenFromBoard { reference: "Q1".into() }), false, "test").unwrap();
        let (_, design, _) = load(dir).unwrap();
        design.footprint_library.as_ref().unwrap().by_name(&key).unwrap().clone()
    };
    let save = |dir: &Path| step(dir, Cmd::FpEditor(FpEditorCmd::SaveToBoard { footprint: key.clone() }), false, "test").unwrap();
    let mut pad = copy(&dir).pads.iter().find(|p| p.number == "1").unwrap().clone();
    pad.id = String::new();
    pad.number = "6".into();
    pad.at = Point { x: mm(0.0), y: mm(4.0) };
    step(&dir, Cmd::AddPad { footprint: key.clone(), pad: pad.clone() }, false, "test").unwrap();
    save(&dir);
    // moved in a later session
    let moved = copy(&dir).pads.iter().find(|p| p.number == "6").unwrap().id.clone();
    step(&dir, Cmd::MovePad { footprint: key.clone(), id: moved, x: mm(0.0), y: mm(5.0) }, false, "test").unwrap();
    save(&dir);
    // and one like the first added in another
    copy(&dir);
    step(&dir, Cmd::AddPad { footprint: key.clone(), pad }, false, "test").unwrap();
    save(&dir);
    let text = pcb(&dir);
    assert_eq!(block(&text, "Q1").matches("(pad \"6\" ").count(), 2);
    assert_unique_pad_uuids(&text, "a pad added like one added before");
}

/// Every way a footprint's pads on no copper get a uuid gives each its own: three parts updated from one library footprint (the library file's uuids are no part's,
/// `loadFootprint`), and a duplicate of a footprint updated from the library, of one read from a board file and of one Update Footprint on Board saved
/// (`FOOTPRINT::Duplicate` gives every child a new uuid).
#[test]
fn no_two_pads_share_a_uuid_after_an_update_a_duplicate_or_a_save() {
    let dir = board("uuids_duplicate");
    step(&dir, Cmd::FpEditor(FpEditorCmd::OpenFromBoard { reference: "Q3".into() }), false, "test").unwrap();
    step(&dir, Cmd::FpEditor(FpEditorCmd::SaveToBoard { footprint: BoardFootprintCopy::key_of("Q3") }), false, "test").unwrap();
    step(&dir, Cmd::ExchangeFootprints { references: vec!["Q1".into(), "Q2".into()], footprint: None, options: ExchangeOptions::update(), library: Default::default(), library_items: Default::default() }, false, "test").unwrap();
    assert_unique_pad_uuids(&pcb(&dir), "updated");
    step(&dir, Cmd::Duplicate { ids: vec!["Q1".into(), "Q3".into()] }, false, "test").unwrap();
    let text = pcb(&dir);
    assert_eq!(pad_uuids(&text).len(), 5 * 14, "five footprints of fourteen pads");
    assert_unique_pad_uuids(&text, "Q1 (updated) and Q3 (saved) duplicated");
    let dir = imported(&pcb(&board("uuids_duplicate_file_src")), "uuids_duplicate_file");
    step(&dir, Cmd::Duplicate { ids: vec!["Q2".into()] }, false, "test").unwrap();
    assert_unique_pad_uuids(&pcb(&dir), "a board file's footprint duplicated");
}

/// The uuid every board written before task-aperture-pads-3 gave the copper pad `number` (its `k`-th... the pads here have distinct numbers) of the back footprint
/// `reference` made here: made from its place in the frame the footprint is written in, half a turn from its own (`pcb::write_footprint`'s `turn`).
fn old_back_pad_uuid(reference: &str, number: &str, at: (eda_model::ir::Nm, eda_model::ir::Nm)) -> String {
    eda_kicad::uuid_from_seed(&format!("pad:{reference}:{number}:{}:{}", -at.0, -at.1))
}

/// A saved DRC exclusion names a pad by the uuid the board file gave it (`DrcExclusion::items`, matched by uuid alone): the pads of a back footprint made here keep
/// the uuids f56edc9f wrote (made from their place in the half-turned frame the footprint is written in), so an exclusion saved then still matches -- written now,
/// after Ctrl+E and Update Footprint on Board, and after a flip and a flip back.
#[test]
fn a_back_footprints_pads_keep_the_uuids_a_saved_drc_exclusion_names() {
    let dir = board("exclusion_uuids");
    let (_, _, model) = load(&dir).unwrap();
    let lib_pads: Vec<(String, (eda_model::ir::Nm, eda_model::ir::Nm))> = model.footprint_of(model.part("Q3").unwrap()).unwrap().pads.iter().map(|p| (p.number.clone(), p.at)).collect();
    let want: Vec<(String, String)> = lib_pads.iter().map(|(n, at)| (n.clone(), old_back_pad_uuid("Q3", n, *at))).collect();
    let pad_uuid = |t: &str, n: &str| pad_line(t, "Q3", n).split("(uuid \"").nth(1).unwrap().split('"').next().unwrap().to_string();
    let exclusion = eda_model::ir::DrcExclusion { check: "clearance".into(), items: vec![want[0].1.clone()], ids: vec![format!("Q3.{}", want[0].0)], positions_nm: vec![], comment: String::new() };
    let check = |t: &str, what: &str| {
        for (n, u) in &want {
            assert_eq!(&pad_uuid(t, n), u, "{what}: Q3.{n} has the uuid boards were written with");
        }
        assert!(exclusion.matches("clearance", &[pad_uuid(t, &want[0].0)]), "{what}: the saved exclusion still matches");
    };
    check(&pcb(&dir), "written");
    step(&dir, Cmd::Flip { part: "Q3".into() }, false, "test").unwrap();
    step(&dir, Cmd::Flip { part: "Q3".into() }, false, "test").unwrap();
    check(&pcb(&dir), "flipped and flipped back");
    step(&dir, Cmd::FpEditor(FpEditorCmd::OpenFromBoard { reference: "Q3".into() }), false, "test").unwrap();
    step(&dir, Cmd::FpEditor(FpEditorCmd::SaveToBoard { footprint: BoardFootprintCopy::key_of("Q3") }), false, "test").unwrap();
    check(&pcb(&dir), "Ctrl+E and saved");
    assert_unique_pad_uuids(&pcb(&dir), "saved");
}

/// H: a pad the reader cannot place written `(at x y)` with no angle, on a turned footprint flipped: it gets the angle the footprint's new orientation gives it --
/// the one a pad the reader can place, written alike (`(at x y)`, angle 0 on the board), gets.
#[test]
fn a_pad_that_cannot_be_placed_and_has_no_angle_gets_one_with_a_flip() {
    let odd = "(pad \"\" smd rect (at 1.5 2) (layers \"B.Paste\") (uuid \"00000000-0000-0000-0000-0000000000dd\"))";
    let twin = "(pad \"\" smd rect (at 1.7 2.4) (size 0.2 0.2) (layers \"B.Paste\") (uuid \"00000000-0000-0000-0000-0000000000ee\"))";
    let src = with_pad_before_the_windows(&with_pad_before_the_windows(&pcb(&board("unplaced_angle_src")), "Q2", odd), "Q2", twin);
    let dir = imported(&src, "unplaced_angle");
    step(&dir, Cmd::Flip { part: "Q2".into() }, false, "test").unwrap();
    let text = pcb(&dir);
    let b = block(&text, "Q2");
    let line = |u: &str| b.lines().map(str::trim).find(|l| l.contains(u)).unwrap().to_string();
    let angle = |l: &str| nums(l, "at").get(2).copied().map(|a| (a.rem_euclid(360.0) * 1000.0).round() as i64);
    let (odd, twin) = (line("0000000000dd"), line("0000000000ee"));
    assert!(odd.contains("(layers \"F.Paste\")"), "{odd}");
    assert!(angle(&odd).is_some(), "flipped, it has an angle: {odd}");
    assert_eq!(angle(&odd), angle(&twin), "the angle a placed pad written alike gets: {odd} / {twin}");
}

/// The uuids of `reference`'s courtyard items (`fp_*` on `F.CrtYd` / `B.CrtYd`), in file order, and of its fields other than the Reference and the Value, by name.
fn courtyard_and_field_uuids(text: &str, reference: &str) -> (Vec<String>, Vec<(String, String)>) {
    let uuid_of = |l: &str| l.rsplit("(uuid \"").next().unwrap().split('"').next().unwrap().to_string();
    let b = block(text, reference);
    let courtyard = b.lines().map(str::trim).filter(|l| l.starts_with("(fp_") && (l.contains("\"F.CrtYd\"") || l.contains("\"B.CrtYd\""))).map(uuid_of).collect();
    // a property's uuid is on a line of its own after its `(property "Name" ..`
    let mut fields = Vec::new();
    let mut lines = b.lines().map(str::trim).peekable();
    while let Some(l) = lines.next() {
        let Some(rest) = l.strip_prefix("(property \"") else { continue };
        let name = rest.split('"').next().unwrap().to_string();
        if name == "Reference" || name == "Value" {
            continue;
        }
        let mut text = l.to_string();
        while !text.contains("(uuid \"") {
            match lines.next() {
                Some(n) => text.push_str(n),
                None => break,
            }
        }
        fields.push((name, uuid_of(&text)));
    }
    (courtyard, fields)
}

/// `ExchangeFootprint` keeps the uuids of the old footprint's children it matches in the new one (pcb_edit_frame.cpp at KiCad 8303b2ad): the graphics by
/// `matchItemsBySimilarity<BOARD_ITEM>` (a courtyard rectangle is the library's courtyard rectangle), the fields other than the Reference and the Value by
/// `matchItemsBySimilarity<PCB_FIELD>` (`PCB_FIELD::Similarity`: a mandatory field -- the Datasheet, the Description -- matches the one of its id, another the one of
/// its name). Update and Change Footprint of a board file's footprints and of footprints placed here keep their courtyard's and their Datasheet's and Description's
/// uuids.
#[test]
fn update_and_change_footprint_keep_the_courtyard_and_the_fields_uuids() {
    let setup = |dir: &Path| {
        let lib = dir.join("libs").join("Lib.pretty");
        std::fs::create_dir_all(&lib).unwrap();
        std::fs::write(lib.join("TDSON-8-1.kicad_mod"), TDSON).unwrap();
        assert_eq!(crate::library_tables::add_library(dir, br#"{"kind":"footprint","path":"${KIPRJMOD}/libs/Lib.pretty"}"#)["ok"], true);
    };
    let file_board = imported(&pcb(&board("keep_crtyd_src")), "keep_crtyd");
    setup(&file_board);
    let here = board("keep_crtyd_here");
    for (dir, what) in [(&file_board, "a board file's"), (&here, "placed here")] {
        for options in [ExchangeOptions::update(), ExchangeOptions::replace()] {
            let before = pcb(dir);
            let footprint = (options != ExchangeOptions::update()).then(|| NAME.to_string());
            step(dir, Cmd::ExchangeFootprints { references: vec!["Q1".into(), "Q2".into(), "Q3".into()], footprint, options, library: Default::default(), library_items: Default::default() }, false, "test").unwrap();
            let after = pcb(dir);
            assert_unique_uuids(&after, &format!("{what} ({options:?})"));
            for r in ["Q1", "Q2", "Q3"] {
                let (was, now) = (courtyard_and_field_uuids(&before, r), courtyard_and_field_uuids(&after, r));
                assert!(!was.0.is_empty() && was.1.iter().any(|(n, _)| n == "Datasheet"), "{what} {r}: {was:?}\n{}", block(&before, r));
                assert_eq!(now.0, was.0, "{what} {r} ({options:?}): the courtyard's uuids");
                // (a field the old footprint did not have -- the library's Description, with the text content reset -- is a new one)
                assert!(was.1.iter().all(|f| now.1.contains(f)), "{what} {r} ({options:?}): the fields' uuids: {:?} -> {:?}", was.1, now.1);
            }
        }
    }
}

/// A courtyard uuid two footprints share (copies made before Duplicate renewed them: the dog board's H1-H4, dog-board-todo) is not kept by Update Footprint: the
/// exchange makes it unique, as it did before it kept the matched uuids; the courtyard uuids of the board are then all different.
#[test]
fn update_footprint_does_not_keep_a_courtyard_uuid_another_footprint_has() {
    let text = pcb(&board("shared_crtyd_src"));
    let (q1, q2) = (courtyard_and_field_uuids(&text, "Q1").0, courtyard_and_field_uuids(&text, "Q2").0);
    let shared = text.replacen(&q2[0], &q1[0], 1);
    let dir = imported(&shared, "shared_crtyd");
    let lib = dir.join("libs").join("Lib.pretty");
    std::fs::create_dir_all(&lib).unwrap();
    std::fs::write(lib.join("TDSON-8-1.kicad_mod"), TDSON).unwrap();
    assert_eq!(crate::library_tables::add_library(&dir, br#"{"kind":"footprint","path":"${KIPRJMOD}/libs/Lib.pretty"}"#)["ok"], true);
    let before = pcb(&dir);
    assert!(courtyard_and_field_uuids(&before, "Q2").0.contains(&q1[0]), "read, Q1 and Q2 share {}", q1[0]);
    step(&dir, Cmd::ExchangeFootprints { references: vec!["Q1".into(), "Q2".into(), "Q3".into()], footprint: None, options: ExchangeOptions::update(), library: Default::default(), library_items: Default::default() }, false, "test").unwrap();
    let after = pcb(&dir);
    let all: Vec<String> = ["Q1", "Q2", "Q3"].iter().flat_map(|r| courtyard_and_field_uuids(&after, r).0).collect();
    let unique: std::collections::BTreeSet<&String> = all.iter().collect();
    assert_eq!(unique.len(), all.len(), "no courtyard uuid twice: {all:?}");
    // the ones no other footprint had are kept
    assert_eq!(courtyard_and_field_uuids(&after, "Q3").0, courtyard_and_field_uuids(&before, "Q3").0);
}

/// The pad uuids a board file's footprint on the back is written with, read and after a flip. Saved DRC exclusions name pads by these uuids (`DrcExclusion::items`),
/// so this golden says when one changes. Read, they are what every earlier build wrote. A flip keeps them (gap D, fixed on task-pad-uuids: `FOOTPRINT::Flip` keeps
/// every child's uuid; before, a flip alone gave the copper pads new uuids made from their place in the frame the footprint is written in). And a board an earlier
/// build saved after such a flip (the part on the front, its record keeping no pad uuid) is still written with the uuids that build wrote then.
#[test]
fn a_flip_of_a_back_board_file_footprint_writes_the_pad_uuids_it_always_wrote() {
    let dir = imported(&pcb(&board("flip_golden_src")), "flip_golden");
    let all = |t: &str| -> (Vec<(String, String)>, Vec<String>) { (copper_uuids(t, "Q3"), aperture_uuids(t, "Q3")) };
    let crtyd = |t: &str| courtyard_and_field_uuids(t, "Q3").0;
    let crtyd_read = crtyd(&pcb(&dir));
    let read = all(&pcb(&dir));
    step(&dir, Cmd::Flip { part: "Q3".into() }, false, "test").unwrap();
    let flipped = all(&pcb(&dir));
    let crtyd_flipped = crtyd(&pcb(&dir));
    let golden = |copper: &[(&str, &str)], aperture: &[&str]| -> (Vec<(String, String)>, Vec<String>) {
        (copper.iter().map(|(p, u)| (p.to_string(), u.to_string())).collect(), aperture.iter().map(|u| u.to_string()).collect())
    };
    let want_read = golden(
        &[("1#1", "4279a404-8d6b-4571-aad7-47b7677a06da"), ("2#1", "73eb7be5-e109-4ef9-b0ff-480f0a40768e"), ("3#1", "047e2f8d-5893-4218-b5e1-cfdece7ca5eb"), ("4#1", "ad5a76cf-0cb2-4de3-a118-1af94a24dfa8"), ("5#1", "2e4c6490-8dbd-4a52-a82b-8e832f39978c")],
        &["4b39013d-a883-4930-ae17-5bcac11c7021", "42741730-a3c4-46a6-9d2e-24c31a5c3053", "4e38aa62-b08e-40a1-b67b-4e12149f6444", "6e11ebe0-3954-490b-861a-dad66c7cf5b7", "acdfce66-df95-4367-bdac-ef9c5fc1dfad", "4150d1ff-8541-48c1-9fa7-151941bd0127", "edc1a266-a109-44ca-9182-a04cae0b1df9", "d51c1621-b51a-43ef-b8f1-52632e0506bd", "0b376509-828e-4931-b594-14a112a7ecd7"],
    );
    // (what f56edc9f to 3cd9e4ee wrote after a flip: the copper pads new, the pads on no copper kept, pad by pad)
    let earlier_flipped = golden(
        &[("1#1", "dff24133-549b-42d9-8974-085c80d40e24"), ("2#1", "2a960a4a-5a47-4101-96fb-ea1eb30a000b"), ("3#1", "9a72c8ba-95d4-4391-8e45-f6b4c02e3e82"), ("4#1", "ebd7164e-e280-4c0d-bbe6-ce421423841a"), ("5#1", "f77c2d58-160d-4e44-930e-ce14a5daced0")],
        &want_read.1.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    assert_eq!(read, want_read, "read: {read:#?}");
    assert_eq!(flipped, want_read, "flipped, every pad keeps its uuid: {flipped:#?}");
    // the board as an earlier build saved it after the flip: the record keeps no pad uuid
    let (_, mut design, _) = load(&dir).unwrap();
    let e = design.drawings.as_mut().unwrap().footprint_extras.iter_mut().find(|e| e.id == "Q3").unwrap();
    assert!(e.child_uuids.keys().any(|k| k.starts_with("pad:")), "the flip kept the pads' uuids in the record: {:?}", e.child_uuids);
    e.child_uuids.retain(|k, _| !k.starts_with("pad:"));
    super::save(&dir, &design).unwrap();
    let as_earlier = all(&pcb(&dir));
    assert_eq!(as_earlier, earlier_flipped, "saved by an earlier build after the flip: {as_earlier:#?}");
    // and the courtyard's: the file's items as read; flipped, the uuids the board wrote in their place before (the footprint's own courtyard's, `crtyd:<k>`)
    assert_eq!(crtyd_read, ["a8b167da-f810-403f-b124-4ddc71e571c2", "a32c68a1-353f-47c2-86b7-c4a170ae679f", "95b4a3ea-853e-4e2a-97e3-11233098064b", "2baa0769-35a6-44fb-abeb-82f97473f179"], "courtyard read: {crtyd_read:?}");
    // (the same here: this board file was written from one made here, whose courtyard is the footprint's own)
    assert_eq!(crtyd_flipped, crtyd_read, "courtyard flipped: {crtyd_flipped:?}");
}

/// A board an earlier build saved after Update Footprint of a part on the back: the record holds the library's courtyard items in the library's frame for the front
/// (`courtyard_bottom` false) and that build wrote the footprint's own courtyard in their place, with the `crtyd:<k>` uuids; a Ctrl+E save of it then named a courtyard
/// graphic in a group by that uuid (`uuid:<u>`) or by its place (`crtyd:<k>`). Written now, the items flipped onto the back keep those uuids, so every group member is an
/// item of the footprint and no uuid is written twice.
#[test]
fn a_back_parts_record_an_earlier_update_made_writes_the_uuids_it_had_and_no_dangling_member() {
    let dir = board("earlier_update_back");
    let before = pcb(&dir);
    let had = courtyard_and_field_uuids(&before, "Q3").0;
    step(&dir, Cmd::ExchangeFootprints { references: vec!["Q3".into()], footprint: None, options: ExchangeOptions::update(), library: Default::default(), library_items: Default::default() }, false, "test").unwrap();
    // the record as the earlier build left it: no `crtyd:<k>` child uuids (its Update cleared them), a group of its Ctrl+E save naming the courtyard by uuid and by place
    let (_, mut design, _) = load(&dir).unwrap();
    let e = design.drawings.as_mut().unwrap().footprint_extras.iter_mut().find(|e| e.id == "Q3").expect("Update made a record");
    assert!(!e.courtyard_items.is_empty() && !e.courtyard_bottom && e.library_frame, "the library's items, for the front: {e:?}");
    e.child_uuids.retain(|k, _| !k.starts_with("crtyd:"));
    let first = eda_kicad::courtyard_graphic_uuid(Some(e), "Q3", 0);
    e.groups = vec![eda_model::ir::FootprintGroup { name: "G".into(), locked: false, members: vec![format!("uuid:{first}"), "crtyd:1".into(), "pad:1#1".into()] }];
    super::save(&dir, &design).unwrap();
    let text = pcb(&dir);
    let b = block(&text, "Q3");
    assert_eq!(courtyard_and_field_uuids(&text, "Q3").0, had, "the uuids the earlier build wrote");
    let mut seen = std::collections::BTreeMap::new();
    for u in text.split("(uuid \"").skip(1).map(|r| r[..r.find('"').unwrap()].to_string()) {
        *seen.entry(u).or_insert(0) += 1;
    }
    assert!(seen.values().all(|n| *n == 1), "a uuid written twice: {:?}", seen.iter().filter(|(_, n)| **n > 1).collect::<Vec<_>>());
    let group = b.lines().map(str::trim).find(|l| l.starts_with("(group ")).unwrap_or_else(|| panic!("the group: {b}"));
    let members: Vec<&str> = group[group.find("(members").unwrap()..].split('"').skip(1).step_by(2).collect();
    assert_eq!(members.len(), 3, "{group}");
    for m in members {
        assert_eq!(b.lines().filter(|l| !l.trim_start().starts_with("(group ") && l.contains(&format!("(uuid \"{m}\")"))).count(), 1, "the member {m} is an item of Q3: {b}");
    }
}

/// A Datasheet the Footprint Properties dialog gave the footprint (its edit's field) is the field the board writes; Change Footprint with "remove extra texts" on puts
/// the library's Datasheet in its place, which keeps that field's uuid (`matchItemsBySimilarity<PCB_FIELD>`: the mandatory field matches the one of its id).
#[test]
fn change_footprint_keeps_the_uuid_of_a_field_the_footprint_properties_gave() {
    let dir = board("edit_field_uuid");
    let (_, mut design, _) = load(&dir).unwrap();
    let mut edit = eda_model::fp_edit::FootprintEdit::new("Q1");
    edit.fields = vec![eda_model::fp_edit::UserField { name: "Datasheet".into(), text: "https://example.com/q.pdf".into(), layout: eda_model::fp_edit::FieldLayout::new(Point { x: mm(0.0), y: mm(0.0) }, "F.Fab") }];
    design.drawings.get_or_insert_with(Default::default).footprint_edits.push(edit);
    super::save(&dir, &design).unwrap();
    let field = |t: &str| courtyard_and_field_uuids(t, "Q1").1.into_iter().find(|(n, _)| n == "Datasheet").map(|(_, u)| u);
    let before = pcb(&dir);
    assert!(block(&before, "Q1").contains("https://example.com/q.pdf"), "{}", block(&before, "Q1"));
    let was = field(&before).expect("a Datasheet");
    step(&dir, Cmd::ExchangeFootprints { references: vec!["Q1".into()], footprint: Some(NAME.into()), options: ExchangeOptions::replace(), library: Default::default(), library_items: Default::default() }, false, "test").unwrap();
    let after = pcb(&dir);
    assert_eq!(field(&after), Some(was), "{}", block(&after, "Q1"));
}

/// No uuid is written twice in the board file `text` (KiCad gives each item a `KIID` of its own).
fn assert_unique_uuids(text: &str, what: &str) {
    let mut seen = std::collections::BTreeMap::new();
    for u in text.split("(uuid \"").skip(1).map(|r| r[..r.find('"').unwrap()].to_string()) {
        *seen.entry(u).or_insert(0) += 1;
    }
    let twice: Vec<(&String, &i32)> = seen.iter().filter(|(_, n)| **n > 1).collect();
    assert!(twice.is_empty(), "{what}: uuids written twice: {twice:?}");
}

/// TDSON-8-1's file with its four courtyard lines changed: `insert` a line before them, `remove` the second, `reorder` the first and the last.
fn tdson_with_courtyard(change: &str) -> String {
    let lines: Vec<(usize, usize)> = {
        let mut out = Vec::new();
        let mut from = 0;
        while let Some(i) = TDSON[from..].find("\t(fp_line\n") {
            let at = from + i;
            let end = at + TDSON[at..].find("\n\t)\n").unwrap() + 4;
            if TDSON[at..end].contains("\"F.CrtYd\"") {
                out.push((at, end));
            }
            from = end;
        }
        out
    };
    assert_eq!(lines.len(), 4);
    let text = |k: usize| &TDSON[lines[k].0..lines[k].1];
    let body = match change {
        "insert" => format!("\t(fp_line (start -3.58 2.83) (end -3.58 0) (stroke (width 0.05) (type solid)) (layer \"F.CrtYd\") (uuid \"0e0e0e0e-0000-4000-8000-000000000001\"))\n{}{}{}{}", text(0), text(1), text(2), text(3)),
        "remove" => format!("{}{}{}", text(0), text(2), text(3)),
        "reorder" => format!("{}{}{}{}", text(3), text(1), text(2), text(0)),
        other => panic!("{other}"),
    };
    format!("{}{}{}", &TDSON[..lines[0].0], body, &TDSON[lines[3].1..])
}

/// `ExchangeFootprint` gives the old uuid to each new courtyard graphic it matches and a new `KIID` to every other (`ResetUuid`): when the library's courtyard has a
/// line more, one less or its lines in another order, Update Footprint never writes one uuid twice (an unmatched line used to take its place's uuid, which a matched
/// one had taken: a footprint flipped since it was read), and a board file's lines that still are in the library keep theirs -- for parts flipped and not, read from a
/// board file and placed here.
#[test]
fn update_footprint_with_courtyard_lines_inserted_removed_or_reordered_writes_no_uuid_twice() {
    for kind in ["file", "here"] {
        for change in ["insert", "remove", "reorder"] {
            let what = format!("{kind}, {change}");
            let dir = match kind {
                "file" => {
                    let dir = imported(&pcb(&board(&format!("crtyd_{change}_src"))), &format!("crtyd_{change}"));
                    std::fs::create_dir_all(dir.join("libs").join("Lib.pretty")).unwrap();
                    assert_eq!(crate::library_tables::add_library(&dir, br#"{"kind":"footprint","path":"${KIPRJMOD}/libs/Lib.pretty"}"#)["ok"], true);
                    dir
                }
                _ => board(&format!("crtyd_{change}_here")),
            };
            let lib = dir.join("libs").join("Lib.pretty").join("TDSON-8-1.kicad_mod");
            std::fs::write(&lib, TDSON).unwrap();
            // Q1 flipped to the back, Q3 to the front; Q2 stays on the back
            for r in ["Q1", "Q3"] {
                step(&dir, Cmd::Flip { part: r.into() }, false, "test").unwrap();
            }
            let before = pcb(&dir);
            assert_unique_uuids(&before, &format!("{what}: flipped"));
            std::fs::write(&lib, tdson_with_courtyard(change)).unwrap();
            step(&dir, Cmd::ExchangeFootprints { references: vec!["Q1".into(), "Q2".into(), "Q3".into()], footprint: None, options: ExchangeOptions::update(), library: Default::default(), library_items: Default::default() }, false, "test").unwrap();
            let after = pcb(&dir);
            assert_unique_uuids(&after, &format!("{what}: updated"));
            let lines = match change { "insert" => 5, "remove" => 3, _ => 4 };
            for r in ["Q1", "Q2", "Q3"] {
                let (was, now) = (courtyard_and_field_uuids(&before, r).0, courtyard_and_field_uuids(&after, r).0);
                assert_eq!(now.len(), lines, "{what} {r}: {}", block(&after, r));
                // (a part placed here follows its library's file before any Update: its old courtyard is the new one already)
                if kind == "file" {
                    let kept = was.iter().filter(|u| now.contains(u)).count();
                    assert_eq!(kept, if change == "remove" { 3 } else { 4 }, "{what} {r}: the matched lines keep their uuids: {was:?} -> {now:?}");
                }
            }
            // and Change Footprint to it, the same
            step(&dir, Cmd::ExchangeFootprints { references: vec!["Q1".into(), "Q2".into(), "Q3".into()], footprint: Some(NAME.into()), options: ExchangeOptions::replace(), library: Default::default(), library_items: Default::default() }, false, "test").unwrap();
            assert_unique_uuids(&pcb(&dir), &format!("{what}: changed"));
        }
    }
}

/// `FOOTPRINT::Duplicate` clones a footprint's groups with every member. Q3, on the back with the record Update Footprint leaves (the library's courtyard items, held
/// for the front, written flipped with their places' uuids), has its first courtyard line grouped with pad 1 in Ctrl+E and saved; duplicated and pasted, each copy has a
/// group of its own courtyard line and pad -- also flipped to the front -- never the original's (the group used to keep the original's place uuid: the copy lost the line,
/// and on the front named Q3's). Also for a record an earlier build left, whose group names the line by that place uuid.
#[test]
fn duplicate_and_paste_of_a_flipped_part_keep_its_grouped_courtyard_item_their_own() {
    let dir = board("dup_group");
    step(&dir, Cmd::ExchangeFootprints { references: vec!["Q3".into()], footprint: None, options: ExchangeOptions::update(), library: Default::default(), library_items: Default::default() }, false, "test").unwrap();
    // Ctrl+E: the first courtyard line and pad 1 in a group, saved
    step(&dir, Cmd::FpEditor(FpEditorCmd::OpenFromBoard { reference: "Q3".into() }), false, "test").unwrap();
    let key = BoardFootprintCopy::key_of("Q3");
    let (_, design, _) = load(&dir).unwrap();
    let copy = design.footprint_library.as_ref().unwrap().by_name(&key).unwrap().clone();
    let line = copy.graphics.iter().find(|g| g.layer() == "F.CrtYd").unwrap().id().to_string();
    let pad = copy.pads.iter().find(|p| p.number == "1").unwrap().id.clone();
    let group: Cmd = serde_json::from_value(serde_json::json!({ "op": "fp_item", "verb": "group", "footprint": key, "ids": [line, pad] })).unwrap();
    step(&dir, group, false, "test").unwrap();
    step(&dir, Cmd::FpEditor(FpEditorCmd::SaveToBoard { footprint: key }), false, "test").unwrap();
    let (_, design, _) = load(&dir).unwrap();
    let e = design.drawings.as_ref().unwrap().footprint_extras.iter().find(|e| e.id == "Q3").unwrap().clone();
    assert!(!e.courtyard_items.is_empty() && !e.courtyard_bottom, "the library's items, held for the front: {e:?}");
    assert!(e.groups.len() == 1 && e.groups[0].members.iter().any(|m| m.starts_with("uuid:")), "the courtyard line is a member by uuid: {:?}", e.groups);
    let originals = ["Q1", "Q2", "Q3"];
    let check = |what: &str| {
        let text = pcb(&dir);
        assert_unique_uuids(&text, what);
        for r in references_of(&text) {
            let b = block(&text, &r);
            let groups: Vec<&str> = b.lines().map(str::trim).filter(|l| l.starts_with("(group ")).collect();
            assert_eq!(groups.len(), if r == "Q1" || r == "Q2" { 0 } else { 1 }, "{what} {r}: its group: {b}");
            for g in groups {
                let members: Vec<&str> = g[g.find("(members").unwrap()..].split('"').skip(1).step_by(2).collect();
                assert_eq!(members.len(), 2, "{what} {r}: the courtyard line and the pad: {g}");
                for m in members {
                    assert_eq!(b.lines().filter(|l| !l.trim_start().starts_with("(group ") && l.contains(&format!("(uuid \"{m}\")"))).count(), 1, "{what} {r}: {m} is an item of {r}: {b}");
                }
            }
        }
    };
    check("saved");
    step(&dir, Cmd::Duplicate { ids: vec!["Q3".into()] }, false, "test").unwrap();
    let reply = crate::clipboard_api::copy(&dir, serde_json::json!({ "ids": ["Q3"], "reference": { "x": 0, "y": 0 } }).to_string().as_bytes());
    assert_eq!(reply["ok"], true, "{reply}");
    step(&dir, Cmd::PasteClipboard { text: reply["text"].as_str().unwrap().to_string(), at: Point { x: mm(30.0), y: mm(25.0) } }, false, "test").unwrap();
    check("duplicated and pasted");
    let refs = references_of(&pcb(&dir));
    assert_eq!(refs.len(), 5, "{refs:?}");
    for r in refs.iter().filter(|r| !originals.contains(&r.as_str())) {
        step(&dir, Cmd::Flip { part: r.clone() }, false, "test").unwrap();
    }
    check("the copies flipped to the front");
    // a record an earlier build left: the group names the courtyard line by its place uuid
    let (_, mut design, _) = load(&dir).unwrap();
    let e = design.drawings.as_mut().unwrap().footprint_extras.iter_mut().find(|e| e.id == "Q3").unwrap();
    let texts: Vec<String> = e.courtyard_items.iter().filter_map(|t| eda_kicad::aperture_pads::text_uuid(t)).collect();
    let places: Vec<String> = (0..e.courtyard_items.len()).map(|k| eda_kicad::courtyard_graphic_uuid(Some(e), "Q3", k)).collect();
    for m in e.groups.iter_mut().flat_map(|g| g.members.iter_mut()) {
        if let Some(k) = m.strip_prefix("uuid:").and_then(|u| texts.iter().position(|t| t == u)) {
            *m = format!("uuid:{}", places[k]);
        }
    }
    assert!(e.groups[0].members.iter().any(|m| places.iter().any(|p| *m == format!("uuid:{p}"))), "{:?}", e.groups);
    super::save(&dir, &design).unwrap();
    check("an earlier build's record");
    step(&dir, Cmd::Duplicate { ids: vec!["Q3".into()] }, false, "test").unwrap();
    let newest = references_of(&pcb(&dir)).into_iter().find(|r| !refs.contains(r)).unwrap();
    check("an earlier build's record, duplicated");
    step(&dir, Cmd::Flip { part: newest }, false, "test").unwrap();
    check("an earlier build's record, duplicated and the copy flipped");
}

/// The references of the board file `text`, in file order.
fn references_of(text: &str) -> Vec<String> {
    text.split("\n\t(footprint ").skip(1).filter_map(|b| b.split("(property \"Reference\" \"").nth(1)).map(|r| r.split('"').next().unwrap().to_string()).collect()
}

/// A group member names the courtyard item whose text has its uuid, even when that uuid is also another item's place uuid: Change Footprint to a footprint whose courtyard
/// has a line more in front gives the second line (matched to the old first) the old first line's uuid, which is the new first line's place uuid (`crtyd:0`). Grouped
/// in Ctrl+E with pad 1, the second line is the member written -- on the board, after Duplicate and Paste, and on the copies flipped -- never the first (the writer and
/// the copy took the first item that had the uuid as its text's or its place's).
#[test]
fn a_group_names_the_courtyard_item_whose_text_has_its_uuid_not_another_by_its_place() {
    let dir = board("member_by_text");
    std::fs::write(dir.join("libs").join("Lib.pretty").join("TDSON-8-1-X.kicad_mod"), tdson_with_courtyard("insert")).unwrap();
    step(&dir, Cmd::ExchangeFootprints { references: vec!["Q1".into()], footprint: Some("Lib:TDSON-8-1-X".into()), options: ExchangeOptions::replace(), library: Default::default(), library_items: Default::default() }, false, "test").unwrap();
    let (_, design, _) = load(&dir).unwrap();
    let e = design.drawings.as_ref().unwrap().footprint_extras.iter().find(|e| e.id == "Q1").unwrap().clone();
    assert_eq!(e.courtyard_items.len(), 5);
    let second = eda_kicad::aperture_pads::text_uuid(&e.courtyard_items[1]).unwrap();
    assert_eq!(second, eda_kicad::courtyard_graphic_uuid(Some(&e), "Q1", 0), "the case: the second line's uuid is the first's place uuid");
    // Ctrl+E: the second courtyard line and pad 1 in a group, saved
    step(&dir, Cmd::FpEditor(FpEditorCmd::OpenFromBoard { reference: "Q1".into() }), false, "test").unwrap();
    let key = BoardFootprintCopy::key_of("Q1");
    let (_, design, _) = load(&dir).unwrap();
    let copy = design.footprint_library.as_ref().unwrap().by_name(&key).unwrap().clone();
    let line = copy.graphics.iter().filter(|g| g.layer() == "F.CrtYd").nth(1).unwrap().id().to_string();
    let pad = copy.pads.iter().find(|p| p.number == "1").unwrap().id.clone();
    let group: Cmd = serde_json::from_value(serde_json::json!({ "op": "fp_item", "verb": "group", "footprint": key, "ids": [line, pad] })).unwrap();
    step(&dir, group, false, "test").unwrap();
    step(&dir, Cmd::FpEditor(FpEditorCmd::SaveToBoard { footprint: key }), false, "test").unwrap();
    // every group's courtyard member is the footprint's second courtyard line
    let check = |what: &str| {
        let text = pcb(&dir);
        assert_unique_uuids(&text, what);
        let mut grouped = 0;
        for r in references_of(&text) {
            let b = block(&text, &r);
            let Some(g) = b.lines().map(str::trim).find(|l| l.starts_with("(group ")) else { continue };
            grouped += 1;
            let lines: Vec<&str> = b.lines().map(str::trim).filter(|l| l.starts_with("(fp_line") && l.contains("CrtYd")).collect();
            assert_eq!(lines.len(), 5, "{what} {r}: {b}");
            let members: Vec<&str> = g[g.find("(members").unwrap()..].split('"').skip(1).step_by(2).collect();
            let on: Vec<usize> = members.iter().filter_map(|m| lines.iter().position(|l| l.contains(&format!("(uuid \"{m}\")")))).collect();
            assert_eq!(on, [1], "{what} {r}: the group's courtyard member is the second line: {g}\n{b}");
        }
        grouped
    };
    assert_eq!(check("saved"), 1);
    step(&dir, Cmd::Duplicate { ids: vec!["Q1".into()] }, false, "test").unwrap();
    let reply = crate::clipboard_api::copy(&dir, serde_json::json!({ "ids": ["Q1"], "reference": { "x": 0, "y": 0 } }).to_string().as_bytes());
    assert_eq!(reply["ok"], true, "{reply}");
    step(&dir, Cmd::PasteClipboard { text: reply["text"].as_str().unwrap().to_string(), at: Point { x: mm(30.0), y: mm(25.0) } }, false, "test").unwrap();
    assert_eq!(check("duplicated and pasted"), 3);
    for r in references_of(&pcb(&dir)).into_iter().filter(|r| !["Q2", "Q3"].contains(&r.as_str())) {
        step(&dir, Cmd::Flip { part: r }, false, "test").unwrap();
    }
    assert_eq!(check("flipped"), 3);
}

// ------------------------------------------------------------------------------------------------- copper pad uuids (gap D, task-pad-uuids)

/// TDSON-8-1 with its four signal pads 0.1 mm further out, under the name `TDSON-8-1-B` (in `Lib`): a footprint Change Footprint matches pad by pad to TDSON-8-1
/// (`matchItemsBySimilarity<PAD>`: the same numbers), none of whose copper pads is where TDSON-8-1 has it but the drain.
fn tdson_b() -> String {
    TDSON.replacen("(footprint \"TDSON-8-1\"", "(footprint \"TDSON-8-1-B\"", 1).replace("(at -2.9 ", "(at -3 ")
}

/// [`board_with`], with the library `Lib` also holding [`tdson_b`].
fn board_with_b(name: &str, poses: &[(&str, u32, Side)]) -> PathBuf {
    let dir = board_with(name, poses, &[]);
    std::fs::write(dir.join("libs").join("Lib.pretty").join("TDSON-8-1-B.kicad_mod"), tdson_b()).unwrap();
    dir
}

/// The board file `text` read as File > Open makes it, with the project library `Lib` (TDSON-8-1 and [`tdson_b`]) an exchange reads from.
fn imported_with_lib(text: &str, name: &str) -> PathBuf {
    let dir = imported(text, name);
    let lib = dir.join("libs").join("Lib.pretty");
    std::fs::create_dir_all(&lib).unwrap();
    std::fs::write(lib.join("TDSON-8-1.kicad_mod"), TDSON).unwrap();
    std::fs::write(lib.join("TDSON-8-1-B.kicad_mod"), tdson_b()).unwrap();
    assert_eq!(crate::library_tables::add_library(&dir, br#"{"kind":"footprint","path":"${KIPRJMOD}/libs/Lib.pretty"}"#)["ok"], true);
    dir
}

/// The two boards each check runs on: one made here (the library's footprints, no record) and the board file it writes read back (File > Open).
fn both_kinds(name: &str, poses: &[(&str, u32, Side)]) -> Vec<(PathBuf, &'static str)> {
    let here = board_with_b(&format!("{name}_here"), poses);
    let file = imported_with_lib(&pcb(&board_with(&format!("{name}_src"), poses, &[])), &format!("{name}_file"));
    vec![(here, "made here"), (file, "a board file's")]
}

fn update(dir: &Path, refs: &[&str]) {
    step(dir, Cmd::ExchangeFootprints { references: refs.iter().map(|r| r.to_string()).collect(), footprint: None, options: ExchangeOptions::update(), library: Default::default(), library_items: Default::default() }, false, "test").unwrap();
}

fn change(dir: &Path, refs: &[&str], to: &str) {
    step(dir, Cmd::ExchangeFootprints { references: refs.iter().map(|r| r.to_string()).collect(), footprint: Some(to.into()), options: ExchangeOptions::replace(), library: Default::default(), library_items: Default::default() }, false, "test").unwrap();
}

/// Gap D: `FOOTPRINT::Flip` keeps every child's uuid. A flip front -> back and back -> front keeps every copper pad's uuid pad by pad, on a board made here and on
/// a board file's footprints; flipped back, the board is written as it was, byte for byte; no uuid is written twice.
#[test]
fn a_flip_keeps_every_copper_pads_uuid_front_to_back_and_back_to_front() {
    let poses = [("Q1", 0, Side::Top), ("Q2", 90_000, Side::Bottom), ("Q3", 0, Side::Bottom)];
    for (dir, what) in both_kinds("flip_keeps_copper", &poses) {
        let before = pcb(&dir);
        let was: Vec<Vec<(String, String)>> = ["Q1", "Q2", "Q3"].iter().map(|r| copper_uuids(&before, r)).collect();
        for r in ["Q1", "Q2", "Q3"] {
            step(&dir, Cmd::Flip { part: r.into() }, false, "test").unwrap();
        }
        let flipped = pcb(&dir);
        for (i, r) in ["Q1", "Q2", "Q3"].iter().enumerate() {
            assert_eq!(copper_uuids(&flipped, r), was[i], "{what} {r}: flipped");
        }
        assert_unique_uuids(&flipped, &format!("{what}: flipped"));
        assert_eq!(pcb(&dir), flipped, "{what}: written again, the same");
        for r in ["Q1", "Q2", "Q3"] {
            step(&dir, Cmd::Flip { part: r.into() }, false, "test").unwrap();
        }
        let back = pcb(&dir);
        for (i, r) in ["Q1", "Q2", "Q3"].iter().enumerate() {
            assert_eq!(copper_uuids(&back, r), was[i], "{what} {r}: flipped back");
        }
        assert_eq!(back, before, "{what}: flipped back, the board as it was");
    }
}

/// `ExchangeFootprint`: each new pad matched to an old one takes its uuid (`newPad->SetUuid( oldPad->m_Uuid )`). Change Footprint to a footprint whose signal pads
/// are elsewhere keeps every matched copper pad's uuid, on the front and the back, made here and a board file's; and back again, the same; no uuid twice.
#[test]
fn change_footprint_keeps_the_matched_copper_pads_uuids() {
    let poses = [("Q1", 0, Side::Top), ("Q2", 90_000, Side::Bottom), ("Q3", 0, Side::Bottom)];
    for (dir, what) in both_kinds("change_keeps_copper", &poses) {
        let before = pcb(&dir);
        let was: Vec<Vec<(String, String)>> = ["Q1", "Q2", "Q3"].iter().map(|r| copper_uuids(&before, r)).collect();
        change(&dir, &["Q1", "Q2", "Q3"], "Lib:TDSON-8-1-B");
        let changed = pcb(&dir);
        assert!(block(&changed, "Q1").contains("TDSON-8-1-B"), "{what}: changed");
        for (i, r) in ["Q1", "Q2", "Q3"].iter().enumerate() {
            assert_eq!(copper_uuids(&changed, r), was[i], "{what} {r}: changed");
        }
        assert_unique_uuids(&changed, &format!("{what}: changed"));
        change(&dir, &["Q1", "Q2", "Q3"], NAME);
        let again = pcb(&dir);
        for (i, r) in ["Q1", "Q2", "Q3"].iter().enumerate() {
            assert_eq!(copper_uuids(&again, r), was[i], "{what} {r}: changed back");
        }
        assert_unique_uuids(&again, &format!("{what}: changed back"));
    }
}

/// A DRC exclusion names a pad by its uuid (`DrcExclusion::items`). One saved before a flip and one saved after it both still match after the flip and after Update
/// Footprint (which used to clear the uuids the record kept), front and back, made here and a board file's.
#[test]
fn an_exclusion_saved_before_or_after_a_flip_still_matches_after_update_footprint() {
    let poses = [("Q1", 0, Side::Top), ("Q3", 0, Side::Bottom)];
    let uuid_of = |t: &str, r: &str| pad_line(t, r, "1").split("(uuid \"").nth(1).unwrap().split('"').next().unwrap().to_string();
    let exclusion = |u: &str, r: &str| eda_model::ir::DrcExclusion { check: "clearance".into(), items: vec![u.to_string()], ids: vec![format!("{r}.1")], positions_nm: vec![], comment: String::new() };
    for (dir, what) in both_kinds("exclusion_flip_update", &poses) {
        let before = pcb(&dir);
        let saved_before: Vec<_> = ["Q1", "Q3"].iter().map(|r| exclusion(&uuid_of(&before, r), r)).collect();
        for r in ["Q1", "Q3"] {
            step(&dir, Cmd::Flip { part: r.into() }, false, "test").unwrap();
        }
        let flipped = pcb(&dir);
        let saved_after: Vec<_> = ["Q1", "Q3"].iter().map(|r| exclusion(&uuid_of(&flipped, r), r)).collect();
        update(&dir, &["Q1", "Q3"]);
        let updated = pcb(&dir);
        for (i, r) in ["Q1", "Q3"].iter().enumerate() {
            let now = uuid_of(&updated, r);
            assert!(saved_before[i].matches("clearance", &[now.clone()]), "{what} {r}: saved before the flip, after the update");
            assert!(saved_after[i].matches("clearance", &[now]), "{what} {r}: saved after the flip, after the update");
            assert_eq!(copper_uuids(&updated, r), copper_uuids(&before, r), "{what} {r}: every pad");
        }
        assert_unique_uuids(&updated, &format!("{what}: updated"));
    }
}

/// The board [`board_with`] makes with the schematic the studio shows for it stored (a rename is a symbol's).
fn with_schematic(dir: &Path) {
    let (_, mut design, model) = load(dir).unwrap();
    let derived = super::derived_schematic(&design, &model).unwrap();
    design.schematic = derived.schematic;
    design.sheet_contents = derived.sheet_contents;
    super::save(dir, &design).unwrap();
}

fn rename(dir: &Path, from: &str, to: &str) {
    let (_, design, _) = load(dir).unwrap();
    let root = design.schematic.as_ref().unwrap();
    let cmd = Cmd::RenameSymbol { id: from.into(), new_id: to.into() };
    let cmd = if root.symbols.iter().any(|s| s.id == from) {
        cmd
    } else {
        let sheet = root.sheets.iter().find(|sh| design.sheet_contents.as_ref().is_some_and(|c| c.get(&sh.file).is_some_and(|s| s.symbols.iter().any(|x| x.id == from)))).unwrap_or_else(|| panic!("no sheet has {from}"));
        Cmd::OnSheet { sheet: sheet.id.clone(), cmd: Box::new(cmd) }
    };
    step(dir, cmd, false, "test").unwrap_or_else(|e| panic!("rename {from} -> {to}: {}", super::reasons(&e)));
}

/// A footprint keeps its pads' uuids through a new reference (`FOOTPRINT::SetReference` touches no child), and none is written twice when a second part takes the
/// reference the first had: flip Q1, rename Q1 to Q99, rename Q4 (the same footprint on the same side Q1 was) to Q1 -- the fifth review's mcu30 case.
#[test]
fn pad_uuids_survive_a_rename_and_none_is_written_twice_when_another_part_takes_the_old_reference() {
    let dir = board_with("rename_uuids", &[("Q1", 0, Side::Top), ("Q4", 0, Side::Top)], &[]);
    with_schematic(&dir);
    let before = pcb(&dir);
    let (q1, q4) = (copper_uuids(&before, "Q1"), copper_uuids(&before, "Q4"));
    step(&dir, Cmd::Flip { part: "Q1".into() }, false, "test").unwrap();
    rename(&dir, "Q1", "Q99");
    let renamed = pcb(&dir);
    assert_eq!(copper_uuids(&renamed, "Q99"), q1, "Q1 flipped and renamed Q99");
    rename(&dir, "Q4", "Q1");
    let text = pcb(&dir);
    assert_eq!(copper_uuids(&text, "Q99"), q1, "Q99 after Q4 took Q1");
    assert_eq!(copper_uuids(&text, "Q1"), q4, "Q4 renamed Q1");
    assert_unique_uuids(&text, "after the renames");
    // and Q99 flipped back, Q1 flipped: still none twice
    step(&dir, Cmd::Flip { part: "Q99".into() }, false, "test").unwrap();
    step(&dir, Cmd::Flip { part: "Q1".into() }, false, "test").unwrap();
    let text = pcb(&dir);
    assert_eq!((copper_uuids(&text, "Q99"), copper_uuids(&text, "Q1")), (q1, q4), "flipped again");
    assert_unique_uuids(&text, "flipped again");
}

/// The writer never writes a pad uuid twice over the board: a uuid a footprint's record keeps for a pad (a board an earlier build saved, a part renamed) is that pad's,
/// and another footprint's pad that would be made the same uuid from its place gets one of its own. Here Q2's record keeps, for its pad 1, the uuid Q1's pad 1 is
/// made: Q2 keeps it, Q1's pad 1 gets another, and every other pad is as it was.
#[test]
fn a_pad_uuid_a_record_keeps_is_written_once_over_the_board() {
    let dir = board_with("kept_uuid_once", &[("Q1", 0, Side::Top), ("Q2", 0, Side::Top)], &[]);
    let before = pcb(&dir);
    let q1_pad1 = copper_uuids(&before, "Q1")[0].1.clone();
    let (_, mut design, _) = load(&dir).unwrap();
    let dr = design.drawings.get_or_insert_with(Default::default);
    let mut e = eda_model::ir::FootprintExtra { id: "Q2".into(), library_frame: true, ..Default::default() };
    e.child_uuids.insert("pad:1#1".into(), q1_pad1.clone());
    dr.footprint_extras.push(e);
    super::save(&dir, &design).unwrap();
    let text = pcb(&dir);
    assert_unique_uuids(&text, "a kept uuid another pad is made");
    assert_eq!(copper_uuids(&text, "Q2")[0].1, q1_pad1, "Q2 keeps the uuid its record names");
    assert_ne!(copper_uuids(&text, "Q1")[0].1, q1_pad1);
    assert_eq!(copper_uuids(&text, "Q1")[1..], copper_uuids(&before, "Q1")[1..], "Q1's other pads as they were");
    assert_eq!(copper_uuids(&text, "Q2")[1..], copper_uuids(&before, "Q2")[1..], "Q2's other pads as they were");
}

/// A pad uuid two records keep (a design.json an earlier build saved; its board file wrote the uuid once, for the lower reference) is given to one record once,
/// when the design is read -- the lower reference, as the writer gave it, so the board written is byte for byte the one the raw design writes, also when that
/// record is of no placed footprint (Q0) -- and stays that footprint's: a rename that makes the other the lower reference does not move it.
#[test]
fn a_pad_uuid_two_records_keep_stays_with_one_footprint_through_a_rename() {
    let dir = board_with("kept_uuid_twice", &[("Q1", 0, Side::Top), ("Q2", 0, Side::Top)], &[]);
    with_schematic(&dir);
    let shared = "5a5a5a5a-1111-4222-8333-444455556666".to_string();
    let stale = "5a5a5a5a-1111-4222-8333-777788889999".to_string();
    let (_, mut design, model) = load(&dir).unwrap();
    let dr = design.drawings.get_or_insert_with(Default::default);
    for (r, kept) in [("Q0", vec![("pad:9#1", &stale)]), ("Q1", vec![("pad:1#1", &shared)]), ("Q2", vec![("pad:1#1", &shared), ("pad:2#1", &stale)])] {
        let mut e = eda_model::ir::FootprintExtra { id: r.into(), library_frame: true, ..Default::default() };
        for (p, u) in kept {
            e.child_uuids.insert(p.into(), u.clone());
        }
        dr.footprint_extras.push(e);
    }
    let raw = eda_kicad::export_kicad_pcb(&design, &model, &eda_kicad::ExportMeta { date: "2026-12-01", title: "aperture" }).unwrap();
    super::save(&dir, &design).unwrap();
    let text = pcb(&dir);
    assert!(text == raw, "the board the read design writes is the one the raw design wrote");
    assert!(!text.contains(&stale), "a uuid kept by a record of no placed footprint (Q0, the lower reference) is written nowhere, as before");
    assert_eq!(copper_uuids(&text, "Q1")[0].1, shared, "the lower reference has it, as before");
    assert_unique_uuids(&text, "kept twice");
    let q2 = copper_uuids(&text, "Q2");
    rename(&dir, "Q1", "Q99");
    let text = pcb(&dir);
    assert_eq!(copper_uuids(&text, "Q99")[0].1, shared, "Q1 renamed Q99 keeps it");
    assert_eq!(copper_uuids(&text, "Q2"), q2, "Q2, now the lower reference, does not take it");
    assert_unique_uuids(&text, "after the rename");
}

/// The other ways a footprint goes to the other side keep its pads' uuids too: Flip of a selection (`FlipItems`, `EDIT_TOOL::Flip` -> `FOOTPRINT::Flip`) and a swap
/// with a part on the other side (`SwapChain`, `EDIT_TOOL::Swap`); no uuid twice.
#[test]
fn flip_items_and_a_swap_across_sides_keep_the_pads_uuids() {
    let dir = board_with("flip_items_uuids", &[("Q1", 0, Side::Top), ("Q2", 0, Side::Top), ("Q3", 0, Side::Bottom)], &[]);
    let before = pcb(&dir);
    let was: Vec<Vec<(String, String)>> = ["Q1", "Q2", "Q3"].iter().map(|r| copper_uuids(&before, r)).collect();
    step(&dir, Cmd::FlipItems { ids: vec!["Q1".into()], pivot: Point { x: mm(10.0), y: mm(15.0) }, direction: eda_ops::FlipDirection::LeftRight }, false, "test").unwrap();
    step(&dir, Cmd::SwapChain { parts: vec!["Q2".into(), "Q3".into()] }, false, "test").unwrap();
    let text = pcb(&dir);
    assert!(block(&text, "Q1").contains("(layer \"B.Cu\")") && block(&text, "Q2").contains("(layer \"B.Cu\")") && block(&text, "Q3").contains("(layer \"F.Cu\")"), "each on the other side");
    for (i, r) in ["Q1", "Q2", "Q3"].iter().enumerate() {
        assert_eq!(copper_uuids(&text, r), was[i], "{r}");
    }
    assert_unique_uuids(&text, "flipped and swapped");
}

/// A record that only keeps pad uuids (a flip's, `crate::pad_uuids`) is no record to Edit Footprint's save: the footprint's clearance and zone connection are not copied
/// into it (where `Design::pad_zone_facts` would take them over the library's), as for the same footprint never flipped.
#[test]
fn a_record_of_kept_pad_uuids_takes_no_zone_facts_from_a_ctrl_e_save() {
    let dir = board_with("kept_uuids_zone_facts", &[("Q1", 0, Side::Top), ("Q2", 0, Side::Top)], &[]);
    std::fs::write(dir.join("libs").join("Lib.pretty").join("TDSON-8-1.kicad_mod"), TDSON.replacen("\t(attr smd)\n", "\t(attr smd)\n\t(clearance 0.3)\n\t(zone_connect 2)\n", 1)).unwrap();
    assert!(block(&pcb(&dir), "Q1").contains("(clearance 0.3)"), "the library's clearance");
    step(&dir, Cmd::Flip { part: "Q1".into() }, false, "test").unwrap();
    step(&dir, Cmd::Flip { part: "Q1".into() }, false, "test").unwrap();
    let record = |r: &str| load(&dir).unwrap().1.drawings.and_then(|d| d.footprint_extras.into_iter().find(|e| e.id == r));
    assert!(record("Q1").is_some_and(|e| !e.child_uuids.is_empty()) && record("Q2").is_none(), "Q1 keeps its pads' uuids in a record");
    for r in ["Q1", "Q2"] {
        step(&dir, Cmd::FpEditor(FpEditorCmd::OpenFromBoard { reference: r.into() }), false, "test").unwrap();
        step(&dir, Cmd::FpEditor(FpEditorCmd::SaveToBoard { footprint: BoardFootprintCopy::key_of(r) }), false, "test").unwrap();
    }
    let facts = |r: &str| record(r).map(|e| (e.clearance, e.zone_connection));
    assert_eq!(facts("Q1"), facts("Q2").or(Some((None, None))), "Q1's record takes no zone facts, as Q2's");
    assert_eq!(facts("Q1"), Some((None, None)));
    let text = pcb(&dir);
    assert!(block(&text, "Q1").contains("(clearance 0.3)") && block(&text, "Q2").contains("(clearance 0.3)"), "both still written with the library's");
}
