//! A footprint read from a KiCad board file keeps what the file said of it through Edit Footprint (Ctrl+E) and Update Footprint on Board, a flip, Duplicate and Paste
//! (dog-board-todo, the "four predating studio bugs" and the third review of the aperture-pad fix): its pads' sides, its own settings, its nets' names, and a uuid of its
//! own for every child -- the same one each time the board is written, and no other item's.

use super::{load, step};
use eda_model::ir::BoardFootprintCopy;
use eda_ops::fp_editor::FpEditorCmd;
use eda_ops::Cmd;
use std::path::{Path, PathBuf};

/// The file `rel` of KiCad's source tree: when `KICAD_SRC_DIR`, `KICAD10_SRC_DIR` or `KICAD_QA_DATA` (for `qa/data/..`) is set, under one of them -- and a failure,
/// not a skip, when it is under none (the gate sets them: a test that found nothing must not pass; a tree checked out without its demos has no `demos/`, the
/// gate's `KICAD10_SRC_DIR` has them); with none set, under a `~/src/kicad-src-*` that has it, `None` (skipped) when none does.
fn kicad_file(rel: &str) -> Option<PathBuf> {
    let set: Vec<PathBuf> = ["KICAD_SRC_DIR", "KICAD10_SRC_DIR"].iter().filter_map(|v| std::env::var_os(v)).map(PathBuf::from).map(|r| r.join(rel)).chain(
        std::env::var_os("KICAD_QA_DATA").map(PathBuf::from).and_then(|q| rel.strip_prefix("qa/data/").map(|r| q.join(r))),
    ).collect();
    let configured = ["KICAD_SRC_DIR", "KICAD10_SRC_DIR", "KICAD_QA_DATA"].iter().any(|v| std::env::var_os(v).is_some());
    let src = PathBuf::from(std::env::var("HOME").unwrap_or_default()).join("src");
    let mut others: Vec<PathBuf> = std::fs::read_dir(&src).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("kicad-src-"))).collect();
    others.sort();
    if configured {
        let found = set.iter().find(|p| p.is_file()).cloned();
        assert!(found.is_some(), "{rel} is under none of KICAD_SRC_DIR, KICAD10_SRC_DIR, KICAD_QA_DATA: {set:?}");
        return found;
    }
    let found = others.into_iter().map(|r| r.join(rel)).find(|p| p.is_file());
    found
}

/// A board directory read from KiCad's file `rel` (under its source tree), as File > Open of a KiCad board makes it; `None` (the test skipped) without the tree
/// and with no variable naming one.
fn imported_kicad(rel: &str, name: &str) -> Option<PathBuf> {
    let Some(src) = kicad_file(rel) else {
        eprintln!("skipped: {rel} not found (set KICAD_SRC_DIR)");
        return None;
    };
    let dir = super::tests::scratch(&format!("board_file_fp_{name}"));
    let file = dir.join("board.kicad_pcb");
    std::fs::copy(&src, &file).unwrap();
    let out = dir.join("board");
    crate::import_kicad::run(&[file.display().to_string(), "-o".into(), out.display().to_string()]).unwrap();
    Some(out)
}

/// The board as written.
fn pcb(dir: &Path) -> String {
    let (_, design, model) = load(dir).unwrap();
    eda_kicad::export_kicad_pcb(&design, &model, &eda_kicad::ExportMeta { date: "2026-12-01", title: "board" }).unwrap()
}

/// The `(footprint ..)` of `reference` in the board file `text`.
fn block<'a>(text: &'a str, reference: &str) -> &'a str {
    let at = text.find(&format!("(property \"Reference\" \"{reference}\"")).unwrap_or_else(|| panic!("footprint {reference}"));
    let begin = text[..at].rfind("\t(footprint ").unwrap();
    let end = text[at..].find("\n\t(footprint ").map_or(text.len(), |i| at + i);
    &text[begin..end]
}

/// The references of every footprint of the board file `text`, in file order.
fn references(text: &str) -> Vec<String> {
    text.split("\n\t(footprint ").skip(1).filter_map(|b| b.split("(property \"Reference\" \"").nth(1)).map(|r| r.split('"').next().unwrap().to_string()).collect()
}

/// The pads of a footprint block, one line each (`(pad .. )` as written, its uuid and net left out), in file order.
fn pad_lines(block: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur: Option<String> = None;
    for l in block.lines() {
        let t = l.trim();
        if l.starts_with("\t\t(pad ") {
            if let Some(c) = cur.take() {
                out.push(c);
            }
            cur = Some(t.to_string());
        } else if l.starts_with("\t\t(") || l.starts_with("\t)") {
            if let Some(c) = cur.take() {
                out.push(c);
            }
        } else if let Some(c) = cur.as_mut() {
            c.push(' ');
            c.push_str(t);
        }
    }
    out.extend(cur);
    out
}

fn ctrl_e_and_save(dir: &Path, reference: &str) {
    step(dir, Cmd::FpEditor(FpEditorCmd::OpenFromBoard { reference: reference.into() }), false, "test").unwrap();
    step(dir, Cmd::FpEditor(FpEditorCmd::SaveToBoard { footprint: BoardFootprintCopy::key_of(reference) }), false, "test").unwrap();
}

/// A: Ctrl+E then Update Footprint on Board leaves a top-side footprint's pads on the back copper on the back (issue11814's J1: two of its four pads "2" are on
/// `B.Cu`; the editor's copy holds them so, `LibraryPad::layers`, and the board's footprint is the copy).
#[test]
fn ctrl_e_and_save_keep_a_pad_on_the_other_side_on_the_other_side() {
    let Some(dir) = imported_kicad("qa/data/pcbnew/issue11814.kicad_pcb", "opposite_side") else { return };
    let before = pcb(&dir);
    let back = |t: &str| pad_lines(block(t, "J1")).iter().filter(|l| l.contains("(layers \"B.Cu\" ")).count();
    assert_eq!(back(&before), 2, "J1 as read: {}", block(&before, "J1"));
    ctrl_e_and_save(&dir, "J1");
    let after = pcb(&dir);
    assert_eq!(back(&after), 2, "J1's two pads on B.Cu stay there: {}", block(&after, "J1"));
    assert_eq!(block(&after, "J1"), block(&before, "J1"), "nothing edited: J1 as it was");
    // the same footprint on the back: its pads on F.Cu stay there
    step(&dir, Cmd::Flip { part: "J1".into() }, false, "test").unwrap();
    let flipped = pcb(&dir);
    let front = |t: &str| pad_lines(block(t, "J1")).iter().filter(|l| l.contains("(layers \"F.Cu\" ")).count();
    assert_eq!(front(&flipped), 2, "J1 flipped: {}", block(&flipped, "J1"));
    ctrl_e_and_save(&dir, "J1");
    let after = pcb(&dir);
    assert_eq!(front(&after), 2, "J1 on the back, Ctrl+E and saved: {}", block(&after, "J1"));
    assert_eq!(pad_lines(block(&after, "J1")), pad_lines(block(&flipped, "J1")), "nothing edited: J1's pads as they were");
}

/// B: Ctrl+E then Update Footprint on Board with no edit leaves every footprint of issue11814 as the file had it -- its `(duplicate_pad_numbers_are_jumpers no)`, and
/// every other footprint-level token.
#[test]
fn ctrl_e_and_save_with_no_edit_leave_every_footprint_as_it_was() {
    let Some(dir) = imported_kicad("qa/data/pcbnew/issue11814.kicad_pcb", "no_edit") else { return };
    let before = pcb(&dir);
    // one footprint of each library footprint (a Ctrl+E and a save each is slow over all 134), J1 among them
    let mut seen = std::collections::BTreeSet::new();
    let refs: Vec<String> = references(&before).into_iter().filter(|r| r != "REF**" && seen.insert(block(&before, r).lines().next().unwrap().to_string())).collect();
    assert!(refs.len() > 15 && refs.iter().any(|r| r == "J1"), "{refs:?}");
    for r in &refs {
        ctrl_e_and_save(&dir, r);
    }
    let after = pcb(&dir);
    let mut differ = Vec::new();
    for r in &refs {
        if block(&after, r) != block(&before, r) {
            differ.push(r.clone());
        }
    }
    let first: String = differ.iter().take(3).map(|r| format!("{r}:\n{}", diff(block(&before, r), block(&after, r)))).collect();
    assert!(differ.is_empty(), "{} footprints differ after Ctrl+E and a save with no edit: {differ:?}\nfirst:\n{first}", differ.len());
    for flag in ["no", "yes"] {
        let form = format!("(duplicate_pad_numbers_are_jumpers {flag})");
        assert_eq!(after.matches(&form).count(), before.matches(&form).count(), "{form}");
    }
}

/// A board made here from the intent `yaml` (`eda board new --origin 0,0`) with `parts` placed at their places (mm), as tools/run-all-checks.sh makes its boards.
pub(crate) fn new_board(yaml: &Path, name: &str, parts: &[(&str, &str)]) -> PathBuf {
    let dir = super::tests::scratch(&format!("board_file_fp_new_{name}"));
    let out = dir.join("board");
    let s = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    crate::board::run(&s(&["new", yaml.to_str().unwrap(), "-o", out.to_str().unwrap(), "--origin", "0,0"]), |model| crate::seed_outline(&crate::workspace::empty_design(), model)).unwrap();
    for (r, at) in parts {
        crate::board::run(&s(&["place", r, "--at", at, "-C", out.to_str().unwrap()]), |_| unreachable!()).unwrap();
    }
    out
}

/// The `(net ..)` names the board file `text` declares, in file order.
fn net_names(text: &str) -> Vec<String> {
    text.lines().filter(|l| l.starts_with("\t(net ")).filter_map(|l| l.split('"').nth(1)).map(str::to_string).collect()
}

/// C: a footprint saved from Ctrl+E's copy on a board made here does not rename the board's nets (KiCad never renames a net on a footprint save): `/DRAIN` and
/// `/WSON-12 part (U1)/N10`, KiCad's names of the schematic's nets, stay so (the run-all-checks board `aperture-pads`).
#[test]
fn ctrl_e_and_save_on_a_board_made_here_keep_the_nets_names() {
    let yaml = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../web/studio/e2e/aperture-pads-board.yaml");
    let dir = new_board(&yaml, "net_names", &[("Q1", "10,10"), ("U1", "20,10")]);
    let before = net_names(&pcb(&dir));
    assert!(before.iter().any(|n| n == "/DRAIN") && before.iter().any(|n| n == "/WSON-12 part (U1)/N10"), "KiCad's names: {before:?}");
    for r in ["U1", "Q1"] {
        ctrl_e_and_save(&dir, r);
        assert_eq!(net_names(&pcb(&dir)), before, "{r} saved: the nets keep their names");
    }
    // and an Update Footprint from Library, which gives the part the library's record
    step(&dir, Cmd::ExchangeFootprints { references: vec!["Q1".into()], footprint: None, options: eda_ops::ExchangeOptions::update(), library: Default::default(), library_items: Default::default() }, false, "test").unwrap();
    assert_eq!(net_names(&pcb(&dir)), before, "Q1 updated from its library: the nets keep their names");
}

/// The lines of `a` and `b` that differ (a short line diff for a failure message).
fn diff(a: &str, b: &str) -> String {
    let (al, bl): (Vec<&str>, Vec<&str>) = (a.lines().collect(), b.lines().collect());
    let mut out = String::new();
    for l in al.iter().filter(|l| !bl.contains(l)) {
        out.push_str(&format!("- {l}\n"));
    }
    for l in bl.iter().filter(|l| !al.contains(l)) {
        out.push_str(&format!("+ {l}\n"));
    }
    out
}

/// Every `(uuid ..)` of the board file `text` that more than one item has, with how many have it.
fn repeated_uuids(text: &str) -> Vec<(String, usize)> {
    let mut count: std::collections::BTreeMap<&str, usize> = std::collections::BTreeMap::new();
    for part in text.split("(uuid \"").skip(1) {
        *count.entry(part.split('"').next().unwrap()).or_default() += 1;
    }
    count.into_iter().filter(|(_, n)| *n > 1).map(|(u, n)| (u.to_string(), n)).collect()
}

/// The uuid of each of the footprint `reference`'s copper pads, by pad (`<number>#<k>`, the k-th pad of the number in file order), sorted by pad: a swap of two pads'
/// uuids is a difference.
fn copper_pad_uuids(text: &str, reference: &str) -> Vec<(String, String)> {
    let mut nth: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    let mut out: Vec<(String, String)> = pad_lines(block(text, reference))
        .iter()
        .filter(|l| l.contains(".Cu\""))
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

/// D (as far as `fixUuid` reaches): a board file's footprint keeps its pads' uuids, pad by pad, through Ctrl+E and Update Footprint on Board and a flip after it (the
/// save put them in the record, `child_uuids`), on the front and the back; and the board written twice is the same. (A flip alone keeps them too since task-pad-uuids, `aperture_pads_tests`.)
#[test]
fn a_board_files_pads_keep_their_uuids_through_ctrl_e_a_save_and_a_flip() {
    let Some(dir) = imported_kicad("qa/data/pcbnew/issue11814.kicad_pcb", "pad_uuids") else { return };
    let before = pcb(&dir);
    let refs = ["J1", "U1", "Q1", "C1"];
    let was: Vec<Vec<(String, String)>> = refs.iter().map(|r| copper_pad_uuids(&before, r)).collect();
    for r in refs {
        ctrl_e_and_save(&dir, r);
    }
    let saved = pcb(&dir);
    for (r, u) in refs.iter().zip(&was) {
        assert_eq!(&copper_pad_uuids(&saved, r), u, "{r}: Ctrl+E and saved");
    }
    for r in refs {
        step(&dir, Cmd::Flip { part: r.into() }, false, "test").unwrap();
    }
    let flipped = pcb(&dir);
    assert_eq!(pcb(&dir), flipped, "written twice, the same");
    for (r, u) in refs.iter().zip(&was) {
        assert_eq!(&copper_pad_uuids(&flipped, r), u, "{r}: Ctrl+E, saved and flipped: each pad its uuid");
    }
    // and Ctrl+E and saved again on the back, flipped back
    for r in refs {
        ctrl_e_and_save(&dir, r);
        step(&dir, Cmd::Flip { part: r.into() }, false, "test").unwrap();
    }
    let back = pcb(&dir);
    for (r, u) in refs.iter().zip(&was) {
        assert_eq!(&copper_pad_uuids(&back, r), u, "{r}: on the front again");
    }
    assert_eq!(repeated_uuids(&back), repeated_uuids(&before), "no uuid repeated that the file did not repeat");
}

/// E: Duplicate and Paste of a board file's footprint give the copy a uuid of its own for every child (`FOOTPRINT::Duplicate` -> `ResetUuidDirect` on all of
/// them): no uuid of the written board is had by two items (KiCad's ecc83 demo, C1, whose courtyard is a circle and whose Datasheet and Description are fields
/// of the file).
#[test]
fn duplicate_and_paste_of_a_board_files_footprint_repeat_no_uuid() {
    let Some(dir) = imported_kicad("demos/ecc83/ecc83-pp.kicad_pcb", "ecc83_uuids") else { return };
    let before = pcb(&dir);
    let repeated = repeated_uuids(&before);
    assert!(repeated.is_empty(), "the file's own: {repeated:?}");
    step(&dir, Cmd::Duplicate { ids: vec!["C1".into()] }, false, "test").unwrap();
    let duplicated = pcb(&dir);
    assert_eq!(references(&duplicated).len(), references(&before).len() + 1);
    assert_eq!(repeated_uuids(&duplicated), [], "C1 duplicated");
    let reply = crate::clipboard_api::copy(&dir, serde_json::json!({ "ids": ["C1", "R1"], "reference": { "x": 0, "y": 0 } }).to_string().as_bytes());
    assert_eq!(reply["ok"], true, "{reply}");
    let text = reply["text"].as_str().unwrap().to_string();
    step(&dir, Cmd::PasteClipboard { text, at: eda_model::ir::Point { x: eda_model::units::mm(20.0), y: eda_model::units::mm(20.0) } }, false, "test").unwrap();
    let pasted = pcb(&dir);
    assert_eq!(references(&pasted).len(), references(&before).len() + 3);
    assert_eq!(repeated_uuids(&pasted), [], "C1 and R1 pasted");
}

/// Ctrl+E then Update Footprint on Board with no edit keeps every pad's net, a pin on no net of the schematic's too (its `unconnected-(U1-Pad2)`, which the board
/// writes for it): `ExchangeFootprint` gives each new pad the old pad's net (`newPad->SetNetCode( oldPad->GetNetCode() )`). A WQFN with thermal vias: pad 17 is
/// five pads, one of them on the back copper alone.
#[test]
fn ctrl_e_and_save_keep_an_unconnected_pins_net() {
    let dir = super::tests::scratch("board_file_fp_unconnected_pin");
    let yaml = dir.join("wqfn.yaml");
    let pins: String = (1..=17).map(|n| format!("      - {{ number: \"{n}\", kind: passive }}\n")).collect();
    std::fs::write(
        &yaml,
        format!(
            "parts:\n  - reference: U1\n    value: \"WQFN part\"\n    footprint: \"Package_DFN_QFN:WQFN-16-1EP_3x3mm_P0.5mm_EP1.75x1.75mm_ThermalVias\"\n    pins:\n{pins}nets:\n  - {{ name: GND, pins: [U1.17, U1.1] }}\n  - {{ name: A, pins: [U1.3, U1.4] }}\nboard:\n  outline:\n    - {{ x: 0, y: 0 }}\n    - {{ x: 3000, y: 0 }}\n    - {{ x: 3000, y: 2000 }}\n    - {{ x: 0, y: 2000 }}\n"
        ),
    )
    .unwrap();
    let dir = new_board(&yaml, "unconnected_pin", &[("U1", "6,4")]);
    let pad_net = |t: &str, n: &str| -> Vec<String> { pad_lines(block(t, "U1")).into_iter().filter(|l| l.starts_with(&format!("(pad \"{n}\" "))).map(|l| l.split("(net ").nth(1).map(|r| r.split("\")").next().unwrap().to_string()).unwrap_or_default()).collect() };
    let before = pcb(&dir);
    assert!(pad_net(&before, "2")[0].contains("unconnected-(U1-Pad2)"), "{:?}", pad_net(&before, "2"));
    ctrl_e_and_save(&dir, "U1");
    let after = pcb(&dir);
    for n in ["1", "2", "3", "17"] {
        assert_eq!(pad_net(&after, n), pad_net(&before, n), "pad {n}'s net");
    }
    assert_eq!(net_names(&after), net_names(&before), "the board's nets");
}

/// The `(layers ..)` of the pads of every footprint `name` of the board file `text`, footprint by footprint, in file order.
fn pad_layers_of_every(text: &str, name: &str) -> Vec<Vec<String>> {
    text.split("\n\t(footprint ")
        .skip(1)
        .filter(|b| b.starts_with(&format!("\"{name}\"")))
        .map(|b| pad_lines(&format!("\t(footprint {b}")).iter().map(|l| l[l.find("(layers ").unwrap()..].split(')').next().unwrap().to_string()).collect())
        .collect()
}

/// `ids` of the board `from` copied (`clipboard_api::copy`) and pasted at (20, 20) mm into the board `to`.
fn copy_and_paste(from: &Path, to: &Path, ids: &[&str]) {
    let reply = crate::clipboard_api::copy(from, serde_json::json!({ "ids": ids, "reference": { "x": 0, "y": 0 } }).to_string().as_bytes());
    assert_eq!(reply["ok"], true, "{reply}");
    let text = reply["text"].as_str().unwrap().to_string();
    step(to, Cmd::PasteClipboard { text, at: eda_model::ir::Point { x: eda_model::units::mm(20.0), y: eda_model::units::mm(20.0) } }, false, "test").unwrap();
}

const FINGER_BOARD: &str = r#"(kicad_pcb (version 20241229) (generator "pcbnew") (generator_version "9.0")
  (general (thickness 1.6) (legacy_teardrops no))
  (paper "A4")
  (layers (0 "F.Cu" signal) (2 "B.Cu" signal) (1 "F.Mask" user) (3 "B.Mask" user) (13 "F.Paste" user) (15 "B.Paste" user) (5 "F.SilkS" user) (7 "B.SilkS" user) (35 "F.Fab" user) (37 "B.Fab" user) (31 "F.CrtYd" user) (29 "B.CrtYd" user) (25 "Edge.Cuts" user))
  (setup (pad_to_mask_clearance 0))
  (net 0 "")
  (gr_rect (start 0 0) (end 100 80) (stroke (width 0.1) (type solid)) (fill no) (layer "Edge.Cuts") (uuid "00000000-0000-0000-0000-0000000000e1"))
  (footprint "Lib:Finger" (layer "F.Cu") (uuid "00000000-0000-0000-0000-000000000011") (at 50 40 0)
    (property "Reference" "J1" (at 0 -3 0) (layer "F.SilkS") (uuid "00000000-0000-0000-0000-000000000012") (effects (font (size 1 1) (thickness 0.15))))
    (property "Value" "Finger" (at 0 3 0) (layer "F.Fab") (uuid "00000000-0000-0000-0000-000000000013") (effects (font (size 1 1) (thickness 0.15))))
    (attr smd)
    (pad "1" smd rect (at -1 0) (size 1 1) (layers "F.Cu" "F.Paste" "F.Mask") (uuid "00000000-0000-0000-0000-000000000019"))
    (pad "2" smd rect (at 1 0) (size 1 1) (layers "B.Cu") (uuid "00000000-0000-0000-0000-00000000001a"))
  )
)"#;

/// A footprint pasted is the copied one's clone (`PCB_CONTROL::Paste` of the clipboard's `FOOTPRINT`, every `PAD` with its own `LSET`): a pad on the back copper alone
/// (`(layers "B.Cu")`: the thermal vias' back pad of a WQFN, a card-edge finger) is pasted on the back copper alone -- into a board that has no such footprint it used to
/// get `B.Paste` and `B.Mask` too (the definition the paste carries was made from the engine's footprint, `LibraryFootprint::from_engine_footprint`, which gives a pad on
/// the other side a default SMD pad's layers). Into the same board and into another one.
#[test]
fn paste_keeps_a_pad_on_the_back_copper_alone_so() {
    let import = |name: &str, text: &str| {
        let dir = super::tests::scratch(&format!("board_file_fp_paste_back_pad_{name}"));
        let file = dir.join("b.kicad_pcb");
        std::fs::write(&file, text).unwrap();
        let out = dir.join("board");
        crate::import_kicad::run(&[file.display().to_string(), "-o".into(), out.display().to_string()]).unwrap();
        out
    };
    let src = import("src", FINGER_BOARD);
    let was = pad_layers_of_every(&pcb(&src), "Lib:Finger");
    assert_eq!(was, [["(layers \"F.Cu\" \"F.Paste\" \"F.Mask\"", "(layers \"B.Cu\""]], "as read");
    copy_and_paste(&src, &src, &["J1"]);
    assert_eq!(pad_layers_of_every(&pcb(&src), "Lib:Finger"), [was[0].clone(), was[0].clone()], "pasted into the same board");
    // a board with no Lib:Finger
    let start = FINGER_BOARD.find("  (footprint ").unwrap();
    let other = import("other", &format!("{}){}", &FINGER_BOARD[..start], "\n"));
    copy_and_paste(&src, &other, &["J1"]);
    assert_eq!(pad_layers_of_every(&pcb(&other), "Lib:Finger"), [was[0].clone()], "pasted into another board");
    // a footprint placed here from the library: the WQFN's thermal pad 17 is five pads, one of them on the back copper alone
    let wqfn = "Package_DFN_QFN:WQFN-16-1EP_3x3mm_P0.5mm_EP1.75x1.75mm_ThermalVias";
    let dir = super::tests::scratch("board_file_fp_paste_back_pad_wqfn");
    let yaml = dir.join("wqfn.yaml");
    let pins: String = (1..=17).map(|n| format!("      - {{ number: \"{n}\", kind: passive }}\n")).collect();
    std::fs::write(&yaml, format!("parts:\n  - reference: U1\n    value: \"WQFN part\"\n    footprint: \"{wqfn}\"\n    pins:\n{pins}nets:\n  - {{ name: GND, pins: [U1.17, U1.1] }}\nboard:\n  outline:\n    - {{ x: 0, y: 0 }}\n    - {{ x: 3000, y: 0 }}\n    - {{ x: 3000, y: 2000 }}\n    - {{ x: 0, y: 2000 }}\n")).unwrap();
    let here = new_board(&yaml, "paste_back_pad", &[("U1", "6,4")]);
    let was = pad_layers_of_every(&pcb(&here), wqfn);
    assert!(was[0].iter().any(|l| l == "(layers \"B.Cu\""), "{was:?}");
    copy_and_paste(&here, &here, &["U1"]);
    assert_eq!(pad_layers_of_every(&pcb(&here), wqfn), [was[0].clone(), was[0].clone()], "pasted into the same board");
    let other = import("other_wqfn", &format!("{}){}", &FINGER_BOARD[..start], "\n"));
    copy_and_paste(&here, &other, &["U1"]);
    assert_eq!(pad_layers_of_every(&pcb(&other), wqfn), [was[0].clone()], "pasted into another board");
}
