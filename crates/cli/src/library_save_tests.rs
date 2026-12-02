//! The library editors' Save, Save Library As and Revert routes (`crate::library_save_api`) on a board with libraries of its own in its project tables: a
//! `.kicad_sym` file, a `.kicad_symdir` folder and a `.pretty` folder. The writers themselves are `eda_kicad::library_save`'s tests (with kicad-cli).

use super::*;
use crate::board::tests::{scratch, setup};
use eda_ops::Cmd;
use serde_json::json;

const LIB: &str = "(kicad_symbol_lib\n\t(version 20251024)\n\t(generator \"kicad_symbol_editor\")\n\t(symbol \"Zeta\"\n\t\t(property \"Reference\" \"U\" (at 0 0 0))\n\t\t(property \"Value\" \"Zeta\" (at 0 0 0))\n\t\t(property \"Description\" \"the root\" (at 0 0 0))\n\t\t(symbol \"Zeta_1_1\" (pin input line (at 0 0 0) (length 2.54) (name \"A\") (number \"1\")))\n\t)\n\t(symbol \"Alpha\" (extends \"Zeta\")\n\t\t(property \"Reference\" \"U\" (at 0 0 0))\n\t\t(property \"Value\" \"Alpha\" (at 0 0 0))\n\t\t(property \"Description\" \"derived\" (at 0 0 0))\n\t)\n)\n";

fn put(dir: &Path, symbol: &LibrarySymbol) {
    crate::board::step(dir, Cmd::PutLibrarySymbol { symbol: symbol.clone(), overwrite: true }, false, "ui").unwrap_or_else(|e| panic!("put {}: {}", symbol.lib_id, crate::board::reasons(&e)));
}

fn opened(dir: &Path, lib_id: &str) -> LibrarySymbol {
    serde_json::from_value(saved(dir, "symbol", lib_id, "")["symbol"].clone()).unwrap_or_else(|e| panic!("{lib_id} is in the file: {e}"))
}

fn in_design(dir: &Path, lib_id: &str) -> LibrarySymbol {
    let (_, design, _) = board::load(dir).unwrap();
    design.symbol_library.unwrap().by_lib_id(lib_id).unwrap().clone()
}

/// A board whose project symbol table has `Mine` (a `.kicad_sym` file holding `LIB`).
fn board_with_symbol_library(name: &str) -> PathBuf {
    let dir = scratch(name);
    setup(&dir);
    let added = library_tables::add_library(&dir, br#"{"kind":"symbol","path":"${KIPRJMOD}/libs/Mine","create":true}"#);
    assert_eq!(added["ok"], true, "{added}");
    std::fs::write(dir.join("libs").join("Mine.kicad_sym"), LIB).unwrap();
    dir
}

fn items(v: &Value) -> Vec<String> {
    v["items"].as_array().unwrap().iter().map(|i| i.as_str().unwrap().to_string()).collect()
}

#[test]
fn save_writes_the_modified_symbols_into_the_library_file_and_nothing_else() {
    let dir = board_with_symbol_library("libsave_file");
    let file = dir.join("libs").join("Mine.kicad_sym");
    let mod_ = || items(&modified(&dir, "symbol"));
    assert!(mod_().is_empty());
    // opened as it is: not modified; edited: modified; a new symbol of the library: modified
    let zeta = opened(&dir, "Mine:Zeta");
    put(&dir, &zeta);
    assert!(mod_().is_empty(), "an opened symbol is the file's");
    let mut edited = in_design(&dir, "Mine:Zeta");
    edited.reference_prefix = "Q".into();
    put(&dir, &edited);
    let mut beta = LibrarySymbol::new_empty("Mine:Beta");
    beta.reference_prefix = "R".into();
    put(&dir, &beta);
    assert_eq!(mod_(), ["Mine:Beta", "Mine:Zeta"]);
    assert_eq!(modified(&dir, "symbol")["libraries"], json!(["Mine"]));

    let r = save(&dir, br#"{"kind":"symbol","lib":"Mine"}"#);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["message"], format!("Symbol library file '{}' saved.", file.display()));
    assert_eq!(std::fs::read_to_string(dir.join("libs").join("Mine.bak")).unwrap(), LIB, "the file as it was is kept as Mine.bak (`backupFile`)");
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains("\t(symbol \"Alpha\" (extends \"Zeta\")\n\t\t(property \"Reference\" \"U\" (at 0 0 0))"), "Alpha is kept as the file had it: {text}");
    assert!(text.contains("\"Reference\" \"Q\""), "{text}");
    assert_eq!(eda_kicad::scan_symbols(&text).into_iter().map(|s| s.name).collect::<Vec<_>>(), ["Beta", "Zeta", "Alpha"]);
    assert!(mod_().is_empty(), "saved: nothing is modified");
    // a second save with nothing modified writes nothing
    let again = save(&dir, br#"{"kind":"symbol","lib":"Mine"}"#);
    assert_eq!(again["written"], json!([]));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
}

#[test]
fn a_derived_symbol_opened_flat_is_saved_derived_while_only_its_fields_change() {
    let dir = board_with_symbol_library("libsave_derived");
    let file = dir.join("libs").join("Mine.kicad_sym");
    let alpha = opened(&dir, "Mine:Alpha");
    assert!(alpha.extends.is_none(), "the editor opens it flat");
    put(&dir, &alpha);
    let mut edited = in_design(&dir, "Mine:Alpha");
    edited.description = "derived, edited".into();
    put(&dir, &edited);
    assert_eq!(save(&dir, br#"{"kind":"symbol","lib":"Mine"}"#)["ok"], true);
    let text = std::fs::read_to_string(&file).unwrap();
    let alpha_form = eda_kicad::scan_symbols(&text).into_iter().find(|s| s.name == "Alpha").unwrap();
    assert_eq!(alpha_form.extends.as_deref(), Some("Zeta"), "{text}");
    assert_eq!(alpha_form.description, "derived, edited");
    assert!(items(&modified(&dir, "symbol")).is_empty());
    // a drawing of its own cannot be a derived symbol's: it is saved flat
    let mut drawn = in_design(&dir, "Mine:Alpha");
    let mut pin = drawn.pins[0].clone();
    pin.id.clear();
    pin.number = "2".into();
    drawn.pins.push(pin);
    put(&dir, &drawn);
    assert_eq!(save(&dir, br#"{"kind":"symbol","lib":"Mine"}"#)["ok"], true);
    let text = std::fs::read_to_string(&file).unwrap();
    let alpha_form = eda_kicad::scan_symbols(&text).into_iter().find(|s| s.name == "Alpha").unwrap();
    assert_eq!(alpha_form.extends, None);
    assert_eq!(alpha_form.pin_count(), 2);
}

#[test]
fn save_refuses_a_library_that_cannot_be_written_and_one_the_tables_do_not_have() {
    let dir = board_with_symbol_library("libsave_readonly");
    assert_eq!(save(&dir, br#"{"kind":"symbol","lib":"Nowhere"}"#)["error"], "No library specified.");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let file = dir.join("libs").join("Mine.kicad_sym");
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o444)).unwrap();
        let root = std::fs::read_to_string("/proc/self/status").is_ok_and(|s| s.lines().any(|l| l.starts_with("Uid:") && l.split_whitespace().nth(2) == Some("0")));
        if !root {
            let r = save(&dir, br#"{"kind":"symbol","lib":"Mine"}"#);
            assert_eq!(r["error"], "Symbol library 'Mine' is not writable.");
            assert_eq!(r["detail"], "You must save to a different location.");
            assert_eq!(r["read_only"], true);
            let w = writable(&dir, "symbol");
            let mine = w["libraries"].as_array().unwrap().iter().find(|l| l["name"] == "Mine").unwrap().clone();
            assert_eq!(mine["writable"], false);
            assert_eq!(mine["scope"], "project");
        }
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    }
}

#[test]
fn a_folder_library_gets_a_file_for_a_new_symbol() {
    let dir = scratch("libsave_folder");
    setup(&dir);
    let folder = dir.join("libs").join("Folder.kicad_symdir");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("Zeta.kicad_sym"), LIB).unwrap();
    let added = library_tables::add_library(&dir, br#"{"kind":"symbol","path":"${KIPRJMOD}/libs/Folder.kicad_symdir"}"#);
    assert_eq!(added["ok"], true, "{added}");
    let mut gamma = LibrarySymbol::new_empty("Folder:Gamma");
    gamma.reference_prefix = "D".into();
    put(&dir, &gamma);
    let r = save(&dir, br#"{"kind":"symbol","lib":"Folder"}"#);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["written"], json!([folder.join("Gamma.kicad_sym")]));
    assert_eq!(std::fs::read_to_string(folder.join("Zeta.kicad_sym")).unwrap(), LIB);
    // the tables' reader finds it, and it is not modified any more
    let back = opened(&dir, "Folder:Gamma");
    assert_eq!(back.reference_prefix, "D");
    assert!(items(&modified(&dir, "symbol")).is_empty());
}

#[test]
fn revert_reads_what_the_file_holds() {
    let dir = board_with_symbol_library("libsave_revert");
    let mut zeta = opened(&dir, "Mine:Zeta");
    zeta.reference_prefix = "X".into();
    put(&dir, &zeta);
    put(&dir, &LibrarySymbol::new_empty("Mine:Never"));
    let one = saved(&dir, "symbol", "Mine:Zeta", "");
    assert_eq!(one["symbol"]["reference_prefix"], "U");
    let all = saved(&dir, "symbol", "", "Mine");
    assert_eq!(all["symbols"]["Mine:Never"], Value::Null, "a symbol never saved has nothing to go back to");
    assert_eq!(all["symbols"]["Mine:Zeta"]["reference_prefix"], "U");
    assert_eq!(saved(&dir, "symbol", "", "Nowhere")["error"], "Library 'Nowhere' not found.");
}

#[test]
fn save_library_as_writes_every_symbol_into_a_new_file_and_puts_it_in_the_table() {
    let dir = board_with_symbol_library("libsave_as");
    let mut zeta = opened(&dir, "Mine:Zeta");
    zeta.reference_prefix = "Q".into();
    put(&dir, &zeta);
    let r = save_library_as(&dir, br#"{"kind":"symbol","lib":"Mine","path":"${KIPRJMOD}/libs/Copy","table":"project"}"#);
    assert_eq!(r["ok"], true, "{r}");
    let copy = dir.join("libs").join("Copy.kicad_sym");
    assert_eq!(r["path"], copy.display().to_string());
    assert_eq!(r["nickname"], "Copy");
    assert_eq!(r["uri"], "${KIPRJMOD}/libs/Copy.kicad_sym");
    let text = std::fs::read_to_string(&copy).unwrap();
    assert_eq!(eda_kicad::scan_symbols(&text).into_iter().map(|s| s.name).collect::<Vec<_>>(), ["Zeta", "Alpha"]);
    assert!(text.contains("\"Reference\" \"Q\""));
    assert_eq!(std::fs::read_to_string(dir.join("libs").join("Mine.kicad_sym")).unwrap(), LIB, "the library saved from keeps its file");
    assert_eq!(items(&modified(&dir, "symbol")), ["Mine:Zeta"], "and its edit");
    // the file is there now: replaced only when the person says so; a nickname taken gets a number
    let again = save_library_as(&dir, br#"{"kind":"symbol","lib":"Mine","path":"${KIPRJMOD}/libs/Copy.kicad_sym","table":"project"}"#);
    assert_eq!(again["error"], "A file named \"Copy.kicad_sym\" already exists. Do you want to replace it?");
    assert_eq!(again["confirm"], "Replace");
    let replaced = save_library_as(&dir, br#"{"kind":"symbol","lib":"Mine","path":"${KIPRJMOD}/libs/Copy.kicad_sym","table":"project","overwrite":true}"#);
    assert_eq!(replaced["nickname"], "Copy1", "{replaced}");
    // "Update existing library table entry": the row of Mine now names the new file, whose symbols are the design's
    let moved = save_library_as(&dir, br#"{"kind":"symbol","lib":"Mine","path":"${KIPRJMOD}/libs/Moved.kicad_sym","table":"replace"}"#);
    assert_eq!(moved["nickname"], "Mine", "{moved}");
    let table = std::fs::read_to_string(dir.join("sym-lib-table")).unwrap();
    assert!(table.contains("(name \"Mine\") (type \"KiCad\") (uri \"${KIPRJMOD}/libs/Moved.kicad_sym\")"), "{table}");
    assert!(items(&modified(&dir, "symbol")).is_empty(), "the library is the new file now");
    // only a symbol library file name
    assert!(save_library_as(&dir, br#"{"kind":"symbol","lib":"Mine","path":"${KIPRJMOD}/notes.txt"}"#)["error"].as_str().unwrap().contains("is not a symbol library file name"));
}

#[test]
fn footprints_save_into_their_pretty_folder_and_save_library_as_copies_the_folder() {
    let dir = scratch("libsave_fp");
    setup(&dir);
    let added = library_tables::add_library(&dir, br#"{"kind":"footprint","path":"${KIPRJMOD}/libs/Mine","create":true}"#);
    assert_eq!(added["ok"], true, "{added}");
    let pretty = dir.join("libs").join("Mine.pretty");
    let mut fp = LibraryFootprint::new_empty("Mine:R1");
    fp.description = "a footprint".into();
    crate::board::step(&dir, Cmd::PutLibraryFootprint { footprint: fp.clone(), overwrite: false }, false, "ui").unwrap();
    assert_eq!(items(&modified(&dir, "footprint")), ["Mine:R1"], "never saved");
    let r = save(&dir, br#"{"kind":"footprint","id":"Mine:R1"}"#);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["path"], pretty.join("R1.kicad_mod").display().to_string());
    assert!(items(&modified(&dir, "footprint")).is_empty(), "saved");
    assert_eq!(saved(&dir, "footprint", "Mine:R1", "")["footprint"]["description"], "a footprint");
    assert_eq!(save(&dir, br#"{"kind":"footprint","id":"Nowhere:R1"}"#)["error"], "Library 'Nowhere' not found.");

    let copy = save_library_as(&dir, br#"{"kind":"footprint","lib":"Mine","path":"${KIPRJMOD}/libs/Copy"}"#);
    assert_eq!(copy["ok"], true, "{copy}");
    assert_eq!(copy["nickname"], "Copy");
    assert_eq!(copy["copied"], json!(["R1"]));
    assert_eq!(copy["message"], format!("Footprint library '{}' saved as '{}'.", pretty.display(), dir.join("libs").join("Copy.pretty").display()));
    assert_eq!(std::fs::read_to_string(dir.join("libs").join("Copy.pretty").join("R1.kicad_mod")).unwrap(), std::fs::read_to_string(pretty.join("R1.kicad_mod")).unwrap());
    assert!(std::fs::read_to_string(dir.join("fp-lib-table")).unwrap().contains("(name \"Copy\")"));
}

/// A footprint of `Mine` (the project table's `.pretty`) with what a blank footprint has none of: two pads, a silkscreen line and a description.
const CHIP: &str = r#"(footprint "Chip" (version 20240108) (generator "eda") (layer "F.Cu") (descr "the file's")
	(attr smd)
	(fp_line (start -2 -1) (end 2 -1) (stroke (width 0.12) (type solid)) (layer "F.SilkS"))
	(pad "1" smd rect (at -1 0) (size 1 1) (layers "F.Cu" "F.Paste" "F.Mask"))
	(pad "2" smd rect (at 1 0) (size 1 1) (layers "F.Cu" "F.Paste" "F.Mask"))
)
"#;

/// A board whose project footprint table has `Mine` (`libs/Mine.pretty`) holding `Chip.kicad_mod`.
fn board_with_footprint_library(name: &str) -> PathBuf {
    let dir = scratch(name);
    setup(&dir);
    let added = library_tables::add_library(&dir, br#"{"kind":"footprint","path":"${KIPRJMOD}/libs/Mine","create":true}"#);
    assert_eq!(added["ok"], true, "{added}");
    std::fs::write(dir.join("libs").join("Mine.pretty").join("Chip.kicad_mod"), CHIP).unwrap();
    dir
}

fn design_footprint(dir: &Path, name: &str) -> Option<LibraryFootprint> {
    let (_, design, _) = board::load(dir).unwrap();
    design.footprint_library.and_then(|l| l.by_name(name).cloned())
}

/// The Footprint Editor opens a library's footprint in two requests: `GET /api/library/footprint` (`library_api::footprint_any`: the design's copy, else
/// the file's, which the editor then puts in) and `open_footprint_for_edit`. A command can land between them -- in the fpedit-fields run that failed, the
/// Save As dialog's own open read the design's copy, the check deleted it, and the open came after -- and the open verb, which reads no library, started a
/// blank footprint under the library's name that then stood in for the file. The interleaving, forced: the open reads the file itself now.
#[test]
fn a_footprint_whose_design_copy_goes_between_the_editors_read_and_its_open_opens_from_its_file() {
    let dir = board_with_footprint_library("libsave_reopen_race");
    let (fp, in_project) = crate::library_api::footprint_any(&dir, "Mine:Chip").unwrap();
    assert!(!in_project);
    crate::board::step(&dir, Cmd::PutLibraryFootprint { footprint: fp, overwrite: true }, false, "ui").unwrap();
    assert!(items(&modified(&dir, "footprint")).is_empty(), "the copy the editor put in is the file's");
    // the editor looks: the design's copy is there, so it puts nothing in ...
    assert!(crate::library_api::footprint_any(&dir, "Mine:Chip").unwrap().1, "in the project");
    // ... another client forgets the design's copy (Revert; a Delete is refused below) ...
    crate::board::step(&dir, Cmd::ForgetLibraryFootprints { names: vec!["Mine:Chip".into()] }, false, "check").unwrap();
    // ... and the editor's open lands
    crate::board::step(&dir, Cmd::OpenFootprintForEdit { name: "Mine:Chip".into() }, false, "ui").unwrap();
    let opened = design_footprint(&dir, "Mine:Chip").expect("opened");
    assert_eq!((opened.pads.len(), opened.graphics.len(), opened.description.as_str()), (2, 1, "the file's"), "the file's footprint, not a blank one");
    assert!(items(&modified(&dir, "footprint")).is_empty(), "and not modified: the design's copy is the file's");
    // one undo step, as the editor's own put is: undone, the design has no copy again
    crate::board::undo(&dir, "ui", None).unwrap();
    assert!(design_footprint(&dir, "Mine:Chip").is_none(), "undone: the copy the open put in is gone");
}

fn footprint_marks(dir: &Path) -> Vec<String> {
    board::load(dir).unwrap().1.footprint_library.map(|l| l.deleted).unwrap_or_default()
}

fn symbol_marks(dir: &Path) -> Vec<String> {
    board::load(dir).unwrap().1.symbol_library.map(|l| l.deleted).unwrap_or_default()
}

/// A library footprint Delete marked (its file stays until the library's Save) is gone: opening it is refused and the Delete stays pending. It used to read
/// the file back, and the put made `tidy_library_marks` cancel the Delete (a stale tree row, or a tree Delete whose Save failed). KiCad deletes the file at
/// once (`DeleteFootprintFromLibrary`); `LoadFootprintFromLibrary` then finds nothing and leaves the editor as it was. The editor's read
/// (`GET /api/library/footprint`) finds nothing either.
#[test]
fn a_library_footprint_marked_deleted_is_not_opened_from_its_file() {
    let dir = board_with_footprint_library("libsave_open_deleted");
    crate::board::step(&dir, Cmd::DeleteLibraryFootprint { name: "Mine:Chip".into() }, false, "ui").unwrap();
    assert_eq!(footprint_marks(&dir), ["Mine:Chip"]);
    assert!(dir.join("libs").join("Mine.pretty").join("Chip.kicad_mod").is_file(), "the file stays until the library's Save");
    let why = crate::board::reasons(&crate::library_api::footprint_any(&dir, "Mine:Chip").unwrap_err());
    assert!(why.contains("deleted"), "{why}");
    let refused = crate::board::step(&dir, Cmd::OpenFootprintForEdit { name: "Mine:Chip".into() }, false, "ui").unwrap_err();
    assert!(crate::board::reasons(&refused).contains("deleted"), "{}", crate::board::reasons(&refused));
    assert!(design_footprint(&dir, "Mine:Chip").is_none(), "nothing opened");
    assert_eq!(footprint_marks(&dir), ["Mine:Chip"], "the Delete is still pending");
    // undone, the footprint is the library's again and opens from its file
    crate::board::undo(&dir, "ui", None).unwrap();
    assert!(footprint_marks(&dir).is_empty());
    crate::board::step(&dir, Cmd::OpenFootprintForEdit { name: "Mine:Chip".into() }, false, "ui").unwrap();
    assert_eq!(design_footprint(&dir, "Mine:Chip").expect("opened").pads.len(), 2);
}

/// The symbol sibling of `a_library_footprint_marked_deleted_is_not_opened_from_its_file`: `LIB_BUFFER::DeleteBuffer` took the buffer, and
/// `SYMBOL_LIBRARY_MANAGER::SymbolExists` / `GetBufferedSymbol` of the buffered library find nothing until a Save.
#[test]
fn a_library_symbol_marked_deleted_is_not_opened_from_its_file() {
    let dir = board_with_symbol_library("libsave_sym_open_deleted");
    crate::board::step(&dir, Cmd::DeleteLibrarySymbol { lib_id: "Mine:Alpha".into() }, false, "ui").unwrap();
    assert_eq!(symbol_marks(&dir), ["Mine:Alpha"]);
    let why = crate::board::reasons(&crate::library_api::symbol_any(&dir, "Mine:Alpha").unwrap_err());
    assert!(why.contains("deleted"), "{why}");
    let refused = crate::board::step(&dir, Cmd::OpenSymbolForEdit { lib_id: "Mine:Alpha".into() }, false, "ui").unwrap_err();
    assert!(crate::board::reasons(&refused).contains("deleted"), "{}", crate::board::reasons(&refused));
    assert!(board::load(&dir).unwrap().1.symbol_library.as_ref().and_then(|l| l.by_lib_id("Mine:Alpha")).is_none(), "nothing opened");
    assert_eq!(symbol_marks(&dir), ["Mine:Alpha"], "the Delete is still pending");
    // the symbol it derives from is not deleted
    crate::board::step(&dir, Cmd::OpenSymbolForEdit { lib_id: "Mine:Zeta".into() }, false, "ui").unwrap();
    assert_eq!(in_design(&dir, "Mine:Zeta").pins.len(), 1);
}

fn design_text(dir: &Path) -> String {
    serde_json::to_string(&board::load(dir).unwrap().1).unwrap()
}

/// A library footprint Delete marked (its file stays until the library's Save) is not placed, not exchanged onto a part, and not found by Update PCB, the compare
/// tools or the chooser's preview. They used to read the file: the board got a footprint the next library Save deletes. In KiCad the file is gone at once
/// (`FOOTPRINT_EDIT_FRAME::DeleteFootprintFromLibrary`): `PCB_BASE_FRAME::LoadFootprint` finds nothing, the place does nothing and the exchange reports the
/// footprint not found. A refused command changes nothing, in a batch too.
#[test]
fn a_library_footprint_marked_deleted_is_not_placed_exchanged_or_found() {
    use eda_model::units::mm;
    let dir = board_with_footprint_library("libsave_place_deleted");
    let change = |r: &str| Cmd::ExchangeFootprints { references: vec![r.into()], footprint: Some("Mine:Chip".into()), options: eda_ops::ExchangeOptions::change(), library: Default::default(), library_items: Default::default() };
    let update = Cmd::ExchangeFootprints { references: vec!["U1".into()], footprint: None, options: eda_ops::ExchangeOptions::update(), library: Default::default(), library_items: Default::default() };
    // U1 is on the library's footprint before its Delete
    crate::board::step(&dir, change("U1"), false, "ui").unwrap();
    crate::board::step(&dir, Cmd::DeleteLibraryFootprint { name: "Mine:Chip".into() }, false, "ui").unwrap();
    assert!(dir.join("libs").join("Mine.pretty").join("Chip.kicad_mod").is_file(), "the file stays until the library's Save");
    let place = Cmd::PlaceFootprint { footprint: "Mine:Chip".into(), at: eda_model::ir::Point { x: mm(10.0), y: mm(15.0) }, reference: String::new(), value: String::new(), definition: None };
    let moved = Cmd::MoveTo { part: "U2".into(), x: mm(12.0), y: mm(12.0) };
    let before = design_text(&dir);
    // a place, Change Footprint to it, Update Footprint of the part on it (a raw command: all or nothing), in a batch too
    for cmd in [place.clone(), change("U2"), update.clone(), Cmd::Batch { cmds: vec![moved.clone(), place.clone()] }, Cmd::Batch { cmds: vec![moved, change("U2")] }] {
        let refused = crate::board::step(&dir, cmd.clone(), false, "ui").map(|_| ()).unwrap_err();
        assert!(crate::board::reasons(&refused).contains("deleted"), "{cmd:?}: {}", crate::board::reasons(&refused));
        assert_eq!(design_text(&dir), before, "{cmd:?}: nothing applied");
    }
    let (_, design, model) = board::load(&dir).unwrap();
    let libs = library_tables::libs(&dir, Kind::Footprint);
    assert!(crate::library_place::library_copy("Mine:Chip", &design, &*libs).is_none(), "the compare tools find no library copy");
    assert!(!crate::library_place::footprint_found("Mine:Chip", "U2", &design, &model, &*libs), "Update PCB / a Footprint field edit finds nothing to put on the part");
    // the studio's Update Footprints dialog asks the plan first: the part on it is "not found" (`processFootprint`), and only the found ones are exchanged
    let plan = crate::fp_assign_api::exchange_plan(&dir, br#"{"references":["U1"],"footprint":null}"#);
    assert_eq!((plan["entries"][0]["from"].as_str(), plan["entries"][0]["found"].as_bool()), (Some("Mine:Chip"), Some(false)), "{plan}");
    // a Footprint field edit to it is not refused (the field takes the text), and the board does not follow it
    let edit = Cmd::EditSymbolFields { id: "U2".into(), value: None, footprint: Some("Mine:Chip".into()), datasheet: None };
    assert!(crate::library_place::refuse_deleted(&edit, &design, &model).is_ok());
    assert!(crate::library_place::rewrite_for_tests(&edit, &design, &model, &*libs, &*libs).is_none(), "no exchange follows the edit");
    // Import Netlist does not read its file
    let netlist = r#"(export (version "E") (components (comp (ref "U1") (value "x") (footprint "Mine:Chip") (tstamps "4c671539-9120-429d-9b52-8f805a6b0fad"))) (nets))"#;
    let import = eda_ops::netlist_update::ImportNetlist::new(netlist, "t.net", Default::default());
    let filled = crate::netlist_api::filled(&import, &model, &*libs, &|n| crate::library_place::footprint_marked_deleted(&design, n));
    assert!(!filled.library.contains_key("Mine:Chip") && !filled.library_items.contains_key("Mine:Chip"), "the import carries no copy of it");
    // the chooser's preview, the library's listing, CvPcb's viewer and Auto-associate find nothing
    assert!(crate::library_search::details(&dir, Kind::Footprint, "Mine:Chip")["error"].is_string(), "the chooser's preview finds nothing");
    let listed = |dir: &Path| crate::library_search::entries(dir, Kind::Footprint, "Mine", &Default::default(), false)["entries"].as_array().unwrap().iter().map(|e| e["name"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert!(listed(&dir).is_empty(), "{:?}", listed(&dir));
    assert_eq!(crate::library_search::entries(&dir, Kind::Footprint, "Mine", &Default::default(), true)["entries"][0]["name"], "Chip", "the studio's ask keeps it (its choosers leave it out by the marks)");
    assert_eq!(crate::library_search::deleted_json(&dir, Kind::Footprint), json!({ "deleted": ["Mine:Chip"], "in_files": ["Mine:Chip"] }), "the choosers' marks");
    assert_eq!(crate::cvpcb_api::footprint(&dir, "Mine:Chip")["error"], "Footprint 'Mine:Chip' not found.");
    assert!(!crate::cvpcb_api::footprint_exists(&*libs, &design, "Mine:Chip"));
    // undone, the footprint is the library's again: found, listed, placed and put on a part
    crate::board::undo(&dir, "ui", None).unwrap();
    let (_, design, model) = board::load(&dir).unwrap();
    assert!(crate::library_place::library_copy("Mine:Chip", &design, &*libs).is_some());
    assert!(crate::library_place::footprint_found("Mine:Chip", "U2", &design, &model, &*libs));
    assert!(crate::library_search::details(&dir, Kind::Footprint, "Mine:Chip")["error"].is_null());
    assert_eq!(listed(&dir), ["Chip"]);
    assert!(crate::cvpcb_api::footprint(&dir, "Mine:Chip")["error"].is_null());
    assert!(crate::cvpcb_api::footprint_exists(&*libs, &design, "Mine:Chip"));
    assert!(crate::netlist_api::filled(&import, &model, &*libs, &|_| false).library.contains_key("Mine:Chip"));
    assert!(crate::library_place::rewrite_for_tests(&edit, &design, &model, &*libs, &*libs).is_some(), "the board follows the edit");
    crate::board::step(&dir, place, false, "ui").unwrap();
    crate::board::step(&dir, change("U2"), false, "ui").unwrap();
    crate::board::step(&dir, update, false, "ui").unwrap();
}

/// The symbol sibling of `a_library_footprint_marked_deleted_is_not_placed_exchanged_or_found`: a symbol Delete marked is not placed (Add Symbol, Place Power),
/// not changed to (Change Symbols, Set Symbol Lib IDs, a variant's symbol) and not previewed by the chooser -- `SYMBOL_LIBRARY_MANAGER`'s buffer of the library
/// no longer has it, so `GetBufferedSymbol` / `LoadSymbol` find nothing.
#[test]
fn a_library_symbol_marked_deleted_is_not_placed_or_changed_to() {
    use eda_model::units::mm;
    let dir = board_with_symbol_library("libsave_sym_place_deleted");
    let at = eda_model::ir::Point { x: mm(50.8), y: mm(50.8) };
    let add = |id: &str, lib_id: &str| Cmd::AddSymbol { id: id.into(), lib_id: lib_id.into(), at, rot_millideg: 0, value: String::new(), footprint: String::new(), unit: 1, annotate: None };
    crate::board::step(&dir, add("U9", "Mine:Zeta"), false, "ui").unwrap();
    // U3 is a placed Alpha, and the intent's U2 is drawn with it: the load resolves a part's lib_id from the file (`resolve_library_symbols_with`), which
    // knows nothing of the Delete, so the model holds Alpha's definition after it
    crate::board::step(&dir, add("U3", "Mine:Alpha"), false, "ui").unwrap();
    let intent = dir.join("intent.yaml");
    let text = std::fs::read_to_string(&intent).unwrap();
    std::fs::write(&intent, text.replacen("- reference: U2\n", "- reference: U2\n  symbol: Mine:Alpha\n", 1)).unwrap();
    crate::board::step(&dir, Cmd::DeleteLibrarySymbol { lib_id: "Mine:Alpha".into() }, false, "ui").unwrap();
    assert!(board::load(&dir).unwrap().2.symbols.iter().any(|s| s.lib_id == "Mine:Alpha"), "the model resolved the deleted symbol from its file");
    let before = design_text(&dir);
    let refused_cmds = [
        // (also Repeat's add_symbol of the placed U3: a known consequence, see dog-board-todo)
        add("U8", "Mine:Alpha"),
        add("U8", " Mine:Alpha "),
        Cmd::AddPowerSymbol { lib_id: "Mine:Alpha".into(), at, rot_millideg: 0, net: "VCC".into(), pin: "1".into(), annotate: None },
        Cmd::SchEdit(eda_ops::sch_edit::SchCmd::ChangeSymbol { id: "U9".into(), lib_id: "Mine:Alpha".into() }),
        Cmd::SetSymbolLibIds { changes: vec![("Mine:Zeta".into(), "Mine:Alpha".into())], update_fields: false },
        Cmd::SetVariantSymbol { variant: "Alt".into(), id: "U9".into(), lib_id: Some("Mine:Alpha".into()) },
        Cmd::Batch { cmds: vec![Cmd::MoveTo { part: "U2".into(), x: mm(12.0), y: mm(12.0) }, add("U8", "Mine:Alpha")] },
    ];
    for cmd in refused_cmds {
        let refused = crate::board::step(&dir, cmd.clone(), false, "ui").map(|_| ()).unwrap_err();
        assert!(crate::board::reasons(&refused).contains("deleted"), "{cmd:?}: {}", crate::board::reasons(&refused));
        assert_eq!(design_text(&dir), before, "{cmd:?}: nothing applied");
    }
    assert!(crate::library_search::details(&dir, Kind::Symbol, "Mine:Alpha")["error"].is_string(), "the chooser's preview finds nothing");
    let listed = |dir: &Path| crate::library_search::entries(dir, Kind::Symbol, "Mine", &Default::default(), false)["entries"].as_array().unwrap().iter().map(|e| e["name"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!(listed(&dir), ["Zeta"]);
    assert_eq!(crate::library_search::deleted_json(&dir, Kind::Symbol), json!({ "deleted": ["Mine:Alpha"], "in_files": ["Mine:Alpha"] }), "the choosers' marks");
    // the schematic's place preview (the symbol on the cursor) is refused too
    let preview = crate::sch_place_api::place_preview(&dir, json!({ "cmd": add("U8", "Mine:Alpha") }).to_string().as_bytes());
    assert!(preview["ok"] == false && preview["message"].as_str().unwrap_or("").contains("deleted"), "{preview}");
    // undone, the symbol is the library's again
    crate::board::undo(&dir, "ui", None).unwrap();
    assert!(crate::library_search::details(&dir, Kind::Symbol, "Mine:Alpha")["error"].is_null());
    assert_eq!(listed(&dir).len(), 2);
    crate::board::step(&dir, add("U8", "Mine:Alpha"), false, "ui").unwrap();
}

/// A board whose intent holds its footprints under their `Lib:Name`s (as the KiCad importer writes one): U1 is on "Mine:Chip", which the intent defines too.
/// Once the library's Chip is marked deleted, the name is not found whatever the intent or the board holds -- KiCad's place and change read only the library
/// (`LoadFootprint`), and a board instance is never the target of a change: a place, Change Footprints to it (`footprint_found`), the Footprint field's
/// exchange and Update Footprint of U1 are refused or find nothing, and nothing reads the marked file. A name the intent defines and no library marks still
/// places with the intent's pads, as before. The symbol side the same: a marked lib_id the intent defines is refused.
#[test]
fn a_marked_name_the_intent_or_the_board_also_defines_is_still_not_found() {
    use eda_model::units::mm;
    let edit_intent = |dir: &Path, f: &dyn Fn(&mut eda_model::ConstraintModel)| {
        let path = dir.join("intent.yaml");
        let mut model: eda_model::ConstraintModel = serde_yaml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        f(&mut model);
        std::fs::write(&path, serde_yaml::to_string(&model).unwrap()).unwrap();
    };
    let dir = board_with_footprint_library("libsave_intent_fp_deleted");
    edit_intent(&dir, &|m| {
        let mut chip = m.footprints[0].clone();
        chip.name = "Mine:Chip".into();
        // an unmarked footprint of the intent's own, its pads 3 mm either side
        let mut own = m.footprints[0].clone();
        own.name = "Mine:Own".into();
        own.pads[0].at.0 = mm(-3.0);
        own.pads[1].at.0 = mm(3.0);
        m.footprints.extend([chip, own]);
        m.parts[0].footprint = Some("Mine:Chip".into());
        m.parts[0].package = Some("Mine:Chip".into());
    });
    crate::board::step(&dir, Cmd::DeleteLibraryFootprint { name: "Mine:Chip".into() }, false, "ui").unwrap();
    let (_, design, model) = board::load(&dir).unwrap();
    assert!(crate::library_place::footprint_marked_deleted(&design, "Mine:Chip"));
    assert!(model.footprints.iter().any(|f| f.name == "Mine:Chip"), "the intent defines it");
    let libs = library_tables::libs(&dir, Kind::Footprint);
    let at = eda_model::ir::Point { x: mm(10.0), y: mm(15.0) };
    let place = |name: &str| Cmd::PlaceFootprint { footprint: name.into(), at, reference: String::new(), value: String::new(), definition: None };
    let change = Cmd::ExchangeFootprints { references: vec!["U2".into()], footprint: Some("Mine:Chip".into()), options: eda_ops::ExchangeOptions::change(), library: Default::default(), library_items: Default::default() };
    let update = Cmd::ExchangeFootprints { references: vec!["U1".into()], footprint: None, options: eda_ops::ExchangeOptions::update(), library: Default::default(), library_items: Default::default() };
    let before = design_text(&dir);
    for cmd in [place("Mine:Chip"), change.clone(), update.clone()] {
        let refused = crate::board::step(&dir, cmd.clone(), false, "ui").map(|_| ()).unwrap_err();
        assert!(crate::board::reasons(&refused).contains("deleted"), "{cmd:?}: {}", crate::board::reasons(&refused));
        assert_eq!(design_text(&dir), before, "{cmd:?}: nothing applied");
        // and the marked file is not read for it (nothing is carried)
        assert!(crate::library_place::rewrite_for_tests(&cmd, &design, &model, &*libs, &*libs).is_none(), "{cmd:?}: the file is not read");
    }
    assert!(!crate::library_place::footprint_found("Mine:Chip", "U2", &design, &model, &*libs), "Change Footprints with the name typed: not found");
    assert!(crate::library_place::library_copy("Mine:Chip", &design, &*libs).is_none(), "the Update plan: not found");
    let edit = Cmd::EditSymbolFields { id: "U2".into(), value: None, footprint: Some("Mine:Chip".into()), datasheet: None };
    assert!(crate::library_place::rewrite_for_tests(&edit, &design, &model, &*libs, &*libs).is_none(), "the Footprint field's exchange finds nothing");
    // the unmarked name of the intent's own places with the intent's pads, as before
    crate::board::step(&dir, place("Mine:Own"), false, "ui").unwrap();
    let (_, design, model) = board::load(&dir).unwrap();
    let placed = design.drawings.as_ref().and_then(|d| d.board_parts.last()).map(|b| b.reference.clone()).expect("a part of its own");
    let fp = model.footprint_of(model.part(&placed).expect("the placed part")).expect("its footprint");
    assert_eq!((fp.name.as_str(), fp.pads[0].at.0, fp.pads[1].at.0), ("Mine:Own", mm(-3.0), mm(3.0)), "the intent's pads");
    // a symbol: the intent's "Mine:Alpha", marked deleted, is refused all the same
    let dir = board_with_symbol_library("libsave_intent_sym_deleted");
    edit_intent(&dir, &|m| m.parts[1].symbol = Some("Mine:Alpha".into()));
    let resolved = board::load(&dir).unwrap().2.symbols.into_iter().find(|s| s.lib_id == "Mine:Alpha").expect("resolved from the file");
    edit_intent(&dir, &|m| {
        m.parts[1].symbol = None;
        m.symbols.push(resolved.clone());
    });
    crate::board::step(&dir, Cmd::DeleteLibrarySymbol { lib_id: "Mine:Alpha".into() }, false, "ui").unwrap();
    let add = Cmd::AddSymbol { id: "U8".into(), lib_id: "Mine:Alpha".into(), at: eda_model::ir::Point { x: mm(50.8), y: mm(50.8) }, rot_millideg: 0, value: String::new(), footprint: String::new(), unit: 1, annotate: None };
    let refused = crate::board::step(&dir, add, false, "ui").map(|_| ()).unwrap_err();
    assert!(crate::board::reasons(&refused).contains("deleted"), "{}", crate::board::reasons(&refused));
}

/// Import Netlist with a footprint Delete marked: U1 is on Mine:Chip (so the board's model knows it, read for the part on it), and the netlist adds U5 on it,
/// moves U2 onto it and adds U6 on 2PAD. KiCad's file is gone: "Cannot add U5 (footprint 'Mine:Chip' not found).", U2 is reported and left as it is, U6 is
/// added -- in the dry run (Load and Test Netlist) and in the import itself.
#[test]
fn an_imported_netlist_does_not_put_parts_on_a_footprint_marked_deleted() {
    let dir = board_with_footprint_library("libsave_netlist_deleted");
    let change = Cmd::ExchangeFootprints { references: vec!["U1".into()], footprint: Some("Mine:Chip".into()), options: eda_ops::ExchangeOptions::change(), library: Default::default(), library_items: Default::default() };
    crate::board::step(&dir, change, false, "ui").unwrap();
    crate::board::step(&dir, Cmd::DeleteLibraryFootprint { name: "Mine:Chip".into() }, false, "ui").unwrap();
    assert!(board::load(&dir).unwrap().2.footprints.iter().any(|f| f.name == "Mine:Chip"), "the model knows it, for U1");
    let netlist = r#"(export (version "E")
  (components
    (comp (ref "U1") (value "a") (footprint "Mine:Chip"))
    (comp (ref "U2") (value "b") (footprint "Mine:Chip"))
    (comp (ref "U5") (value "c") (footprint "Mine:Chip"))
    (comp (ref "U6") (value "d") (footprint "2PAD")))
  (nets
    (net (code "1") (name "GND") (node (ref "U1") (pin "1")) (node (ref "U2") (pin "1")) (node (ref "U6") (pin "1")))))"#;
    let options = eda_ops::netlist_update::NetlistOptions { by_timestamp: false, ..Default::default() };
    let body = json!({ "text": netlist, "name": "t.net", "options": options }).to_string();
    let dry = crate::netlist_api::test(&dir, body.as_bytes());
    let lines: Vec<String> = dry["lines"].as_array().unwrap().iter().map(|l| l["text"].as_str().unwrap_or("").to_string()).collect();
    assert!(lines.iter().any(|l| l == "Cannot add U5 (footprint 'Mine:Chip' not found)."), "{lines:?}");
    assert!(lines.iter().any(|l| l == "Cannot update U2 (footprint 'Mine:Chip' not found)."), "{lines:?}");
    assert!(lines.iter().any(|l| l.starts_with("Add U6")), "{lines:?}");
    let mut import = eda_ops::netlist_update::ImportNetlist::new(netlist, "t.net", options);
    import.at = Some(eda_model::ir::Point { x: eda_model::units::mm(10.0), y: eda_model::units::mm(40.0) });
    let _ = crate::board::step(&dir, Cmd::ImportNetlist(import), false, "ui");
    let (_, _, model) = board::load(&dir).unwrap();
    assert!(model.part("U5").is_none(), "U5 is not added");
    assert!(model.part("U6").is_some(), "U6 is added");
    assert_eq!(model.part("U2").and_then(|p| p.footprint.clone()).as_deref(), Some("2PAD"), "U2 is left on its footprint");
    assert_eq!(model.part("U1").and_then(|p| p.footprint.clone()).as_deref(), Some("Mine:Chip"), "U1 stays");
}

/// A legacy (bare) footprint name is found in the first library, alphabetically, that has it (`LoadFootprintWithOptionalNickname`); one whose footprint of that
/// name Delete marked does not have it, so the next library's is taken, and with none left the name is not found.
#[test]
fn a_bare_footprint_name_skips_a_library_whose_footprint_of_that_name_is_marked_deleted() {
    let dir = board_with_footprint_library("libsave_netlist_bare");
    let added = library_tables::add_library(&dir, br#"{"kind":"footprint","path":"${KIPRJMOD}/libs/Other","create":true}"#);
    assert_eq!(added["ok"], true, "{added}");
    std::fs::write(dir.join("libs").join("Other.pretty").join("Chip.kicad_mod"), CHIP).unwrap();
    let netlist = r#"(export (version "E") (components (comp (ref "U5") (value "c") (footprint "Chip"))) (nets))"#;
    let import = eda_ops::netlist_update::ImportNetlist::new(netlist, "t.net", Default::default());
    let fill = |dir: &Path| {
        let (_, design, model) = board::load(dir).unwrap();
        let libs = library_tables::libs(dir, Kind::Footprint);
        crate::netlist_api::filled(&import, &model, &*libs, &|n| crate::library_place::footprint_marked_deleted(&design, n))
    };
    assert_eq!(fill(&dir).found_as.get("Chip").map(String::as_str), Some("Mine:Chip"), "the first library, alphabetically");
    crate::board::step(&dir, Cmd::DeleteLibraryFootprint { name: "Mine:Chip".into() }, false, "ui").unwrap();
    let filled = fill(&dir);
    assert_eq!(filled.found_as.get("Chip").map(String::as_str), Some("Other:Chip"), "Mine's is marked: the next library's");
    assert!(filled.not_found.is_empty());
    crate::board::step(&dir, Cmd::DeleteLibraryFootprint { name: "Other:Chip".into() }, false, "ui").unwrap();
    let filled = fill(&dir);
    assert!(filled.found_as.get("Chip").is_none() && filled.not_found.contains("Chip"), "both marked: not found");
}

/// The libraries a bare footprint name is looked for in are in KiCad's order: `GetLibraryNames` sorts them with `StrNumSort( ..., INSENSITIVE )` -- numbers by
/// value, letters without case -- so `Lib9` comes before `Lib10`, and `alpha` before `Mine` (a byte order put `Lib10` and `Mine` first).
#[test]
fn a_bare_footprint_name_is_looked_for_in_the_libraries_in_kicads_natural_caseless_order() {
    let dir = board_with_footprint_library("libsave_netlist_bare_order");
    for nick in ["Lib10", "Lib9"] {
        let added = library_tables::add_library(&dir, format!(r#"{{"kind":"footprint","path":"${{KIPRJMOD}}/libs/{nick}","create":true}}"#).as_bytes());
        assert_eq!(added["ok"], true, "{added}");
        std::fs::write(dir.join("libs").join(format!("{nick}.pretty")).join("Chip.kicad_mod"), CHIP).unwrap();
    }
    let netlist = r#"(export (version "E") (components (comp (ref "U5") (value "c") (footprint "Chip"))) (nets))"#;
    let import = eda_ops::netlist_update::ImportNetlist::new(netlist, "t.net", Default::default());
    let fill = |dir: &Path| {
        let (_, design, model) = board::load(dir).unwrap();
        let libs = library_tables::libs(dir, Kind::Footprint);
        crate::netlist_api::filled(&import, &model, &*libs, &|n| crate::library_place::footprint_marked_deleted(&design, n))
    };
    assert_eq!(fill(&dir).found_as.get("Chip").map(String::as_str), Some("Lib9:Chip"), "Lib9 before Lib10 (numbers by value) and Mine");
    let added = library_tables::add_library(&dir, br#"{"kind":"footprint","path":"${KIPRJMOD}/libs/alpha","create":true}"#);
    assert_eq!(added["ok"], true, "{added}");
    std::fs::write(dir.join("libs").join("alpha.pretty").join("Chip.kicad_mod"), CHIP).unwrap();
    assert_eq!(fill(&dir).found_as.get("Chip").map(String::as_str), Some("alpha:Chip"), "alpha before Lib9 and Mine (letters without case)");
}

/// A library's file that is there and cannot be parsed is not "no footprint with this name" (for which the editor starts a blank one): the read says why,
/// and the open is refused -- `PCB_BASE_FRAME::LoadFootprint` gives nothing on the `IO_ERROR`, `LoadFootprintFromLibrary` leaves the editor as it was.
#[test]
fn a_library_footprint_whose_file_cannot_be_parsed_is_not_opened_blank() {
    let dir = board_with_footprint_library("libsave_reopen_broken");
    let broken = dir.join("libs").join("Mine.pretty").join("Broken.kicad_mod");
    std::fs::write(&broken, "(footprint \"Broken\" (layer \"F.Cu\") (pad \"1\" smd rect").unwrap();
    let why = crate::board::reasons(&crate::library_api::footprint_any(&dir, "Mine:Broken").unwrap_err());
    assert!(why.contains(&broken.display().to_string()) && !why.contains("no footprint with this name"), "{why}");
    let refused = crate::board::step(&dir, Cmd::OpenFootprintForEdit { name: "Mine:Broken".into() }, false, "ui").unwrap_err();
    assert!(crate::board::reasons(&refused).contains(&broken.display().to_string()), "{}", crate::board::reasons(&refused));
    assert!(design_footprint(&dir, "Mine:Broken").is_none(), "nothing opened");
    // a name no library has is KiCad's New Footprint still: a blank one
    let missing = crate::board::reasons(&crate::library_api::footprint_any(&dir, "Mine:Fresh").unwrap_err());
    assert!(missing.contains("no footprint with this name"), "{missing}");
    crate::board::step(&dir, Cmd::OpenFootprintForEdit { name: "Mine:Fresh".into() }, false, "ui").unwrap();
    assert!(design_footprint(&dir, "Mine:Fresh").is_some_and(|f| f.pads.is_empty() && f.graphics.is_empty()));
}

/// The Symbol Editor's open has the Footprint Editor's race (`a_footprint_whose_design_copy_goes_..`): it reads (`GET /api/library/symbol`: the design's copy,
/// else the file's, which it puts in), reads the project's names, and opens (`open_symbol_for_edit`), in requests of their own. The interleaving, forced: the
/// design's copy goes between the read and the open, and the open -- which used to read no library and start a blank `Mine:Zeta` that then stood in for the
/// file -- reads the file itself in the same step (`library_place::with_opened_symbol`).
#[test]
fn a_symbol_whose_design_copy_goes_between_the_editors_read_and_its_open_opens_from_its_file() {
    let dir = board_with_symbol_library("libsave_sym_reopen_race");
    let (sym, in_project) = crate::library_api::symbol_any(&dir, "Mine:Zeta").unwrap();
    assert!(!in_project);
    put(&dir, &sym);
    assert!(items(&modified(&dir, "symbol")).is_empty(), "the copy the editor put in is the file's");
    // the editor looks: the design's copy is there, so it puts nothing in ...
    assert!(crate::library_api::symbol_any(&dir, "Mine:Zeta").unwrap().1, "in the project");
    // ... another client forgets the design's copy (Revert; a Delete is refused below) ...
    crate::board::step(&dir, Cmd::ForgetLibrarySymbols { lib_ids: vec!["Mine:Zeta".into()] }, false, "check").unwrap();
    // ... and the editor's open lands
    crate::board::step(&dir, Cmd::OpenSymbolForEdit { lib_id: "Mine:Zeta".into() }, false, "ui").unwrap();
    let opened = in_design(&dir, "Mine:Zeta");
    assert_eq!((opened.pins.len(), opened.pins.first().map(|p| p.name.as_str()), opened.description.as_str()), (1, Some("A"), "the root"), "the file's symbol, not a blank one");
    assert!(items(&modified(&dir, "symbol")).is_empty(), "and not modified: the design's copy is the file's");
    // one undo step, as the editor's own put is: undone, the design has no copy again
    crate::board::undo(&dir, "ui", None).unwrap();
    let (_, design, _) = board::load(&dir).unwrap();
    assert!(design.symbol_library.as_ref().and_then(|l| l.by_lib_id("Mine:Zeta")).is_none(), "undone: the copy the open put in is gone");
}

/// A library symbol whose text is there and cannot be read is not "no symbol with this lib_id" (for which the editor starts a blank one): the read says why
/// and the open is refused -- `SYMBOL_EDIT_FRAME::LoadSymbol`: "Error loading symbol %s from library '%s'.", the editor as it was. A truncated `.kicad_sym`, and a
/// folder library's `Name.kicad_sym` that does not parse (the folder reader skips it); an id no library has is still KiCad's New Symbol, a blank one.
#[test]
fn a_library_symbol_whose_text_cannot_be_read_is_not_opened_blank() {
    let dir = board_with_symbol_library("libsave_sym_reopen_broken");
    let lacks = |id: &str| board::load(&dir).unwrap().1.symbol_library.as_ref().and_then(|l| l.by_lib_id(id)).is_none();
    // a file whose symbol is cut off
    let file = dir.join("libs").join("Bad.kicad_sym");
    std::fs::write(&file, "(kicad_symbol_lib (version 20251024) (generator \"kicad_symbol_editor\")\n\t(symbol \"Broken\" (property \"Reference\" \"U\" (at 0 0 0))\n\t\t(symbol \"Broken_1_1\" (pin input line").unwrap();
    let added = library_tables::add_library(&dir, br#"{"kind":"symbol","path":"${KIPRJMOD}/libs/Bad.kicad_sym"}"#);
    assert_eq!(added["ok"], true, "{added}");
    let why = crate::board::reasons(&crate::library_api::symbol_any(&dir, "Bad:Broken").unwrap_err());
    assert!(why.contains(&file.display().to_string()) && !why.contains("no symbol with this lib_id"), "{why}");
    let refused = crate::board::step(&dir, Cmd::OpenSymbolForEdit { lib_id: "Bad:Broken".into() }, false, "ui").unwrap_err();
    assert!(crate::board::reasons(&refused).contains(&file.display().to_string()), "{}", crate::board::reasons(&refused));
    assert!(lacks("Bad:Broken"), "nothing opened");
    // a folder library with one good and one unparseable symbol file
    let folder = dir.join("libs").join("Fold.kicad_symdir");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("Good.kicad_sym"), "(kicad_symbol_lib (version 20251024) (generator \"kicad_symbol_editor\")\n\t(symbol \"Good\" (property \"Reference\" \"U\" (at 0 0 0)) (symbol \"Good_1_1\" (pin input line (at 0 0 0) (length 2.54) (name \"G\") (number \"1\"))))\n)\n").unwrap();
    std::fs::write(folder.join("Torn.kicad_sym"), "(kicad_symbol_lib (version 20251024) (symbol \"Torn\" (symbol \"Torn_1_1\"").unwrap();
    let added = library_tables::add_library(&dir, br#"{"kind":"symbol","path":"${KIPRJMOD}/libs/Fold.kicad_symdir"}"#);
    assert_eq!(added["ok"], true, "{added}");
    assert_eq!(crate::library_api::symbol_any(&dir, "Fold:Good").unwrap().0.pins.len(), 1, "the good one reads");
    let why = crate::board::reasons(&crate::library_api::symbol_any(&dir, "Fold:Torn").unwrap_err());
    assert!(why.contains("Torn.kicad_sym"), "{why}");
    assert!(crate::board::step(&dir, Cmd::OpenSymbolForEdit { lib_id: "Fold:Torn".into() }, false, "ui").is_err() && lacks("Fold:Torn"), "refused, nothing opened");
    // an id no library has is KiCad's New Symbol still: a blank one
    let missing = crate::board::reasons(&crate::library_api::symbol_any(&dir, "Mine:Fresh").unwrap_err());
    assert!(missing.contains("no symbol with this lib_id"), "{missing}");
    crate::board::step(&dir, Cmd::OpenSymbolForEdit { lib_id: "Mine:Fresh".into() }, false, "ui").unwrap();
    assert!(!lacks("Mine:Fresh") && in_design(&dir, "Mine:Fresh").pins.is_empty());
}
