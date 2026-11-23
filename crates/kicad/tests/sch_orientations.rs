//! Symbols of one library symbol turned and mirrored each its own way, through the `.kicad_sch` the studio derives. As KiCad saves a sheet (`SCH_SCREEN::Append`,
//! `SCH_IO_KICAD_SEXPR_LIB_CACHE::SaveSymbol`), the cache holds the library symbol once, as the library has it, and each placed symbol carries its own
//! `(at x y angle)` and `(mirror ..)` -- the origin KiCad has for the corner of the box the studio places it by.
//!
//! The slow tests (`EDA_SLOW_TESTS=1`, and they skip when there is no kicad-cli) have kicad-cli read the file and derive the nets, and, for KiCad's own `Device:C`
//! (`$HOME/src/kicad-libs`, or `KICAD_PATH`), run the ERC that compares each cached symbol with its library's (`ERCE_LIB_SYMBOL_MISMATCH`).

use eda_model::units::mm;
use eda_model::units::Nm;
use eda_kicad::{export_kicad_sch, ExportMeta};
use eda_model::ir::{Design, LabelKind, NetLabel, Point, Provenance, SchematicSection, SymbolInstance, Wire};
use eda_model::symbol::{LibPin, LibSymbol, SPoint, SymbolGraphic};
use eda_model::{ConstraintModel, Part, Pin, PinKind};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Command;

const META: ExportMeta<'static> = ExportMeta { date: "2026-10-23", title: "orientations" };

fn pin(number: &str, name: &str, etype: &str, x: f64, y: f64, angle: f64) -> LibPin {
    LibPin { number: number.into(), name: name.into(), electrical_type: etype.into(), shape: "line".into(), at: SPoint::new(x, y), angle_deg: angle, length_mm: 2.54, unit: 1, hidden: false }
}

/// A two-input gate: A and B on the left (one grid cell apart), Y on the right.
fn gate() -> LibSymbol {
    LibSymbol { connectivity: Default::default(),
        lib_id: "test:GATE".into(),
        graphics: vec![SymbolGraphic::Rectangle { unit: 1, start: SPoint::new(-2.54, 5.08), end: SPoint::new(2.54, -5.08), stroke_mm: 0.254, filled: false }],
        pins: vec![pin("1", "A", "input", -7.62, 2.54, 0.0), pin("2", "B", "input", -7.62, 0.0, 0.0), pin("3", "Y", "output", 7.62, 0.0, 180.0)],
        power: false,
        in_bom: true,
        on_board: true,
        datasheet: String::new(),
        description: String::new(),
        reference_prefix: "U".into(),
        unit_count: 1,
        pin_names_hidden: false,
        pin_numbers_hidden: false,
        pin_name_offset_mm: 0.508,
        alternate: None,
    }
}

fn model() -> ConstraintModel {
    let pins = ["1", "2", "3"].map(|n| Pin { number: n.into(), name: None, kind: PinKind::Signal }).to_vec();
    let part = |reference: &str| Part {
        reference: reference.into(),
        mpn: None,
        lcsc: None,
        value: Some("GATE".into()),
        package: None,
        footprint: Some("Foo:Bar".into()),
        symbol: Some("test:GATE".into()),
        datasheet: None,
        pins: pins.clone(),
        body_nm: None,
        edge: None,
    };
    ConstraintModel { parts: ["U1", "U2", "U3", "U4", "U5", "U6"].map(part).to_vec(), symbols: vec![gate()], ..Default::default() }
}

fn design_with(sch: SchematicSection) -> Design {
    Design {
        schema: eda_model::ir::SCHEMA_VERSION,
        provenance: Provenance { engine_version: "0".into(), intent_hash: "x".into(), seed: 0, stage_hashes: vec![] },
        schematic: Some(sch),
        nets: None,
        placement: None,
        routing: None,
        drawings: None,
        footprint_library: None,
        sheet_contents: None,
        bus_aliases: vec![],
        symbol_library: None,
    }
}

/// U1 unturned, U2 turned a quarter, U3 mirrored left-right, U4 mirrored top-bottom, U5 turned a quarter and mirrored left-right and U6 turned three quarters
/// and mirrored top-bottom, each pin with a wire out to a label `<REF>_<PIN>` where the tracer (`eda_engine::placed`) has the pin -- which is where the
/// editor and the painter draw it (`sch_move_tests::the_editor_s_pins_of_a_turned_symbol_are_the_writer_s_in_every_orientation`).
fn sheet(m: &ConstraintModel) -> SchematicSection {
    sheet_of(m, "U", "test:GATE", "GATE")
}

/// [`sheet`] of `<prefix>1` .. `<prefix>6`, placed from `lib_id` with the value `value`.
fn sheet_of(m: &ConstraintModel, prefix: &str, lib_id: &str, value: &str) -> SchematicSection {
    sheet_in(m, prefix, lib_id, value, &[(0, false, false), (90_000, false, false), (0, true, false), (0, false, true), (90_000, true, false), (270_000, false, true)])
}

/// [`sheet_of`] with `<prefix>1` .. in `orientations` (turn, left-right mirror, top-bottom mirror), one each.
fn sheet_in(m: &ConstraintModel, prefix: &str, lib_id: &str, value: &str, orientations: &[(u32, bool, bool)]) -> SchematicSection {
    let mut sch = SchematicSection::default();
    for (i, &(rot, mirrored, mirror_y)) in orientations.iter().enumerate() {
        let reference = format!("{prefix}{}", i + 1);
        let reference = reference.as_str();
        let sym = SymbolInstance {
            id: reference.into(),
            at: Point { x: mm(50.8) + mm(50.8) * i as i64, y: mm(76.2) },
            rot,
            mirrored,
            mirror_y,
            lib_id: lib_id.into(),
            unit: 1,
            value: value.into(),
            footprint: String::new(),
            datasheet: String::new(),
            dnp: false,
            exclude_from_bom: false,
            exclude_from_board: false,
            exclude_from_sim: false,
            no_footprint: false,
        };
        let part = m.part(reference).unwrap();
        let lib = m.real_symbol_of(&sym.lib_id, part);
        let geom = eda_engine::symgeom::SymbolGeom::of(&sym, part, lib.as_ref());
        for (number, tip) in eda_engine::placed::pin_points(&sym, part, lib.as_ref()) {
            let net = format!("{reference}_{number}");
            let toward_body = geom.pins.iter().find(|g| g.number == number).map(|g| g.orient.dir()).expect("the pin has a geometry");
            let end = Point { x: tip.x - Nm::kiround(toward_body.0 * 12_700_000.0), y: tip.y - Nm::kiround(toward_body.1 * 12_700_000.0) };
            sch.wires.push(Wire { id: format!("w_{net}"), net: net.clone(), pins: vec![], pts: vec![tip, end], bus: false });
            sch.labels.push(NetLabel { id: format!("l_{net}"), net, at: end, kind: LabelKind::Local });
        }
        sch.symbols.push(sym);
    }
    sch
}

#[test]
fn every_symbol_of_a_library_symbol_draws_from_its_one_cache_entry_with_its_own_turn_and_mirror() {
    let m = model();
    let text = export_kicad_sch(&design_with(sheet(&m)), &m, &META).expect("the sheet exports");
    let instance = |reference: &str| {
        let at = text.find(&format!("(property \"Reference\" \"{reference}\"")).unwrap();
        let start = text[..at].rfind("\t(symbol").unwrap();
        text[start..at].lines().next().unwrap().to_string()
    };
    assert!(!text.contains("lib_name"), "no copy of the library symbol: {text}");
    assert_eq!(text.matches("\t\t(symbol \"test:GATE\"\n").count(), 1, "one cache entry");
    // the library's pins, unturned: A at (-7.62, 2.54) pointing right
    assert!(text.contains("(pin input line (at -7.62 2.54 0) (length 2.54)"), "{text}");
    // U1 unturned, U2 turned a quarter, U3 mirrored left-right, U4 top-bottom, U5 a quarter and left-right, U6 three quarters and top-bottom: the gate's
    // box (`real_symbol_bbox`: x from -6.35, y up to 5.08) hangs from the corner each is placed by, so the origin is the corner moved by (6.35, 5.08) turned so
    let (x0, _, _, y1) = eda_engine::geometry::real_symbol_bbox(&gate(), 1);
    assert_eq!((x0, y1), (-6.35, 5.08));
    for (reference, tail) in [("U1", "0) (unit 1)"), ("U2", "90) (unit 1)"), ("U3", "0) (mirror y) (unit 1)"), ("U4", "0) (mirror x) (unit 1)"), ("U5", "90) (mirror y) (unit 1)"), ("U6", "270) (mirror x) (unit 1)")] {
        assert!(instance(reference).ends_with(tail), "{reference}: {}", instance(reference));
    }
    assert!(instance("U1").contains("(at 57.15 81.28 0)"), "{}", instance("U1"));
    // a quarter turn takes (6.35, 5.08) below the corner to (5.08, -6.35) (KiCad's `TRANSFORM`, counter-clockwise on the sheet)
    assert!(instance("U2").contains("(at 106.68 69.85 90)"), "{}", instance("U2"));
    assert!(instance("U3").contains("(at 146.05 81.28 0)"), "{}", instance("U3"));
}

fn find_kicad_cli() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("EDA_KICAD_CLI").map(PathBuf::from).filter(|p| p.exists()) {
        return Some(p);
    }
    if let Ok(out) = Command::new("which").arg("kicad-cli").output() {
        let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if out.status.success() && !p.is_empty() {
            return Some(PathBuf::from(p));
        }
    }
    Some(PathBuf::from("/Applications/KiCad/KiCad.app/Contents/MacOS/kicad-cli")).filter(|p| p.exists())
}

/// `net name -> sorted REF.PIN` from kicad-cli's `kicadxml` netlist.
fn xml_nets(netlist: &str) -> BTreeMap<String, Vec<String>> {
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut current: Option<String> = None;
    for line in netlist.lines().map(str::trim) {
        if line.starts_with("<net ") {
            let name = line.split("name=\"").nth(1).and_then(|r| r.split('"').next()).unwrap_or("").trim_start_matches('/').to_string();
            current = Some(name.clone());
            out.entry(name).or_default();
        } else if line.starts_with("</net>") {
            current = None;
        } else if line.starts_with("<node ") {
            let attr = |n: &str| line.split(&format!("{n}=\"")).nth(1).and_then(|r| r.split('"').next()).map(String::from);
            if let (Some(name), Some(r), Some(p)) = (&current, attr("ref"), attr("pin")) {
                out.get_mut(name).unwrap().push(format!("{r}.{p}"));
            }
        }
    }
    for pins in out.values_mut() {
        pins.sort();
    }
    out
}

#[test]
fn kicad_cli_connects_each_turned_symbol_to_the_wires_on_its_own_pins() {
    if std::env::var_os("EDA_SLOW_TESTS").is_none() {
        eprintln!("skipped: slow test; set EDA_SLOW_TESTS=1 to run it");
        return;
    }
    let Some(cli) = find_kicad_cli() else {
        eprintln!("skipped: no kicad-cli");
        return;
    };
    let m = model();
    let text = export_kicad_sch(&design_with(sheet(&m)), &m, &META).expect("the sheet exports");
    let dir = std::env::temp_dir().join(format!("eda_sch_orientations_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("orientations.kicad_sch");
    std::fs::write(&path, text).unwrap();
    let out = dir.join("orientations.xml");
    let run = Command::new(&cli).args(["sch", "export", "netlist", "--format", "kicadxml", "-o"]).arg(&out).arg(&path).output().expect("run kicad-cli");
    assert!(run.status.success() && out.exists(), "kicad-cli could not read the file: {}{}", String::from_utf8_lossy(&run.stdout), String::from_utf8_lossy(&run.stderr));
    let nets = xml_nets(&std::fs::read_to_string(&out).unwrap());
    for reference in ["U1", "U2", "U3", "U4", "U5", "U6"] {
        for pin in ["1", "2", "3"] {
            let net = format!("{reference}_{pin}");
            assert_eq!(nets.get(&net).map(Vec::as_slice), Some(&[format!("{reference}.{pin}")][..]), "{net}: {nets:?}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A two-pin resistor (pin 1 above, pin 2 below its body), from which kicad-cli's SPICE netlist infers an ideal R (`SIM_MODEL::InferSimModel`: the
/// reference's `R` and the value, pins `1=+ 2=-`).
fn resistor() -> LibSymbol {
    LibSymbol {
        lib_id: "test:R".into(),
        graphics: vec![SymbolGraphic::Rectangle { unit: 1, start: SPoint::new(-1.016, 2.54), end: SPoint::new(1.016, -2.54), stroke_mm: 0.254, filled: false }],
        pins: vec![pin("1", "~", "passive", 0.0, 3.81, 270.0), pin("2", "~", "passive", 0.0, -3.81, 90.0)],
        reference_prefix: "R".into(),
        ..gate()
    }
}

fn resistor_model() -> ConstraintModel {
    let pins = ["1", "2"].map(|n| Pin { number: n.into(), name: None, kind: PinKind::Passive }).to_vec();
    let part = |reference: &str| Part {
        reference: reference.into(),
        mpn: None,
        lcsc: None,
        value: Some("1k".into()),
        package: None,
        footprint: Some("Foo:Bar".into()),
        symbol: Some("test:R".into()),
        datasheet: None,
        pins: pins.clone(),
        body_nm: None,
        edge: None,
    };
    ConstraintModel { parts: ["R1", "R2", "R3", "R4", "R5", "R6"].map(part).to_vec(), symbols: vec![resistor()], ..Default::default() }
}

/// UI-LEFT M4 (GAPS.md item 34's "two symbols of one library symbol placed at different angles share one transform"): the simulator's netlist is
/// kicad-cli's SPICE netlist of the derived sheet, so it is settled there. Six resistors of one library symbol, each turned or mirrored its own
/// way, each pin wired to a label of its own: every `R<n>` line of `kicad-cli sch export netlist --format spice` names that resistor's own two
/// labels, pin 1 first (no pin left on another resistor's transform, unconnected, or swapped).
#[test]
fn kicad_cli_s_spice_netlist_gives_each_turned_copy_of_a_library_symbol_its_own_nodes() {
    if std::env::var_os("EDA_SLOW_TESTS").is_none() {
        eprintln!("skipped: slow test; set EDA_SLOW_TESTS=1 to run it");
        return;
    }
    let Some(cli) = find_kicad_cli() else {
        eprintln!("skipped: no kicad-cli");
        return;
    };
    let m = resistor_model();
    let text = export_kicad_sch(&design_with(sheet_of(&m, "R", "test:R", "1k")), &m, &META).expect("the sheet exports");
    let dir = std::env::temp_dir().join(format!("eda_sch_orientations_spice_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("orientations.kicad_sch");
    std::fs::write(&path, &text).unwrap();
    let out = dir.join("orientations.cir");
    let run = Command::new(&cli).args(["sch", "export", "netlist", "--format", "spice", "-o"]).arg(&out).arg(&path).output().expect("run kicad-cli");
    assert!(run.status.success() && out.exists(), "kicad-cli could not read the file: {}{}", String::from_utf8_lossy(&run.stdout), String::from_utf8_lossy(&run.stderr));
    let netlist = std::fs::read_to_string(&out).unwrap();
    for n in 1..=6 {
        let want = format!("R{n} /R{n}_1 /R{n}_2 1k");
        assert!(netlist.lines().any(|l| l.trim() == want), "{want} is not in kicad-cli's SPICE netlist:\n{netlist}");
    }
    // every one draws from the one cache entry, turned by its own `(at ..)` and `(mirror ..)`
    assert!(!text.contains("(lib_name"), "no copy of the library symbol");
    let _ = std::fs::remove_dir_all(&dir);
}

/// KiCad's own libraries (KiCad 10's folder form): `KICAD_PATH`'s, else `$HOME/src/kicad-libs`; `None` without `Device`.
fn kicad_symbols() -> Option<PathBuf> {
    let root = std::env::var_os("KICAD_PATH").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join("src/kicad-libs")))?;
    Some(root.join("symbols")).filter(|p| p.join("Device.kicad_symdir").exists())
}

/// Every orientation KiCad has: the four turns, and each mirror at a turn.
const ALL_ORIENTATIONS: [(u32, bool, bool); 8] = [(0, false, false), (90_000, false, false), (180_000, false, false), (270_000, false, false), (0, true, false), (0, false, true), (90_000, true, false), (270_000, false, true)];

/// `C1` .. `C8` of KiCad's own `Device:C`, as the library loader resolves it, one in each of [`ALL_ORIENTATIONS`], each pin wired out to a label of its own.
fn device_c(root: &std::path::Path) -> (ConstraintModel, SchematicSection) {
    let pins = ["1", "2"].map(|n| Pin { number: n.into(), name: None, kind: PinKind::Passive }).to_vec();
    let part = |i: usize| Part { reference: format!("C{}", i + 1), mpn: None, lcsc: None, value: Some("100n".into()), package: None, footprint: Some("Capacitor_SMD:C_0603_1608Metric".into()), symbol: Some("Device:C".into()), datasheet: None, pins: pins.clone(), body_nm: None, edge: None };
    let mut m = ConstraintModel { parts: (0..ALL_ORIENTATIONS.len()).map(part).collect(), ..Default::default() };
    let warnings = eda_kicad::resolve_library_symbols(&mut m, root);
    assert!(warnings.is_empty(), "{warnings:?}");
    let sch = sheet_in(&m, "C", "Device:C", "100n", &ALL_ORIENTATIONS);
    (m, sch)
}

/// The `(symbol "<name>" ..)` entry of the `(lib_symbols ..)` cache of `text`.
fn cache_entry<'a>(text: &'a str, name: &str) -> &'a str {
    let start = text.find(&format!("\t\t(symbol \"{name}\"\n")).unwrap_or_else(|| panic!("no cache entry {name}"));
    let end = start + text[start..].find("\n\t\t)\n").expect("the entry's end") + 4;
    &text[start..end]
}

/// The symbol's cache entry is the library's own `Device:C` whole (its fields where the library has them, `C` at 0.635 2.54, its flags), and each of the eight
/// placed symbols draws from it with its own turn and mirror.
#[test]
fn kicads_device_c_is_cached_as_its_library_has_it_in_every_orientation() {
    let Some(root) = kicad_symbols() else {
        eprintln!("skipped: no KiCad symbol library with Device (set KICAD_PATH)");
        return;
    };
    let (m, sch) = device_c(&root);
    let text = export_kicad_sch(&design_with(sch), &m, &META).expect("the sheet exports");
    assert!(!text.contains("lib_name"), "no copy of the library symbol");
    let entry = cache_entry(&text, "Device:C");
    assert!(entry.contains("(property \"Reference\" \"C\"") && entry.contains("(at 0.635 2.54 0)"), "{entry}");
    // what the cache holds, read back, is the library's symbol (flattened, `LIB_SYMBOL::Flatten`)
    let mut cached = eda_kicad::parse_library_symbols(entry).expect("the entry parses").symbols.remove(0);
    assert_eq!(cached.lib_id, "Device:C", "named by its lib_id");
    cached.lib_id = "C".into();
    let library = std::fs::read_to_string(root.join("Device.kicad_symdir/C.kicad_sym")).unwrap();
    let library = eda_kicad::parse_library_symbols(&library).expect("the library parses").symbols.remove(0);
    assert_eq!(serde_json::to_value(cached.to_engine_symbol()).unwrap(), serde_json::to_value(library.to_engine_symbol()).unwrap());
    assert_eq!(cached.all_fields(), library.all_fields());
    assert_eq!((cached.in_bom, cached.on_board, cached.exclude_from_sim, cached.exclude_from_pos_files, &cached.keywords, &cached.footprint_filters), (library.in_bom, library.on_board, library.exclude_from_sim, library.exclude_from_pos_files, &library.keywords, &library.footprint_filters));
}

/// kicad-cli reads the eight `Device:C` and connects each pin to the wire the studio drew to it, and its ERC, with KiCad's library beside the sheet, finds every
/// cached symbol equal to the library's (`ERC_TESTER::TestLibSymbolIssues`: no "Symbol 'C' doesn't match copy in library 'Device'").
#[test]
fn kicad_cli_connects_kicads_device_c_in_every_orientation_and_finds_it_equal_to_its_library() {
    if std::env::var_os("EDA_SLOW_TESTS").is_none() {
        eprintln!("skipped: slow test; set EDA_SLOW_TESTS=1 to run it");
        return;
    }
    let Some(cli) = find_kicad_cli() else {
        eprintln!("skipped: no kicad-cli");
        return;
    };
    let Some(root) = kicad_symbols() else {
        eprintln!("skipped: no KiCad symbol library with Device (set KICAD_PATH)");
        return;
    };
    let (m, sch) = device_c(&root);
    let text = export_kicad_sch(&design_with(sch), &m, &META).expect("the sheet exports");
    let dir = std::env::temp_dir().join(format!("eda_sch_orientations_c_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("caps.kicad_sch");
    std::fs::write(&path, text).unwrap();
    // a project, whose library table names KiCad's `Device`
    std::fs::write(dir.join("caps.kicad_pro"), "{\"meta\": {\"filename\": \"caps.kicad_pro\", \"version\": 1}}\n").unwrap();
    std::fs::write(dir.join("sym-lib-table"), format!("(sym_lib_table (version 7)\n  (lib (name \"Device\")(type \"KiCad\")(uri \"{}\")(options \"\")(descr \"\"))\n)\n", root.join("Device.kicad_symdir").display())).unwrap();
    // kicad-cli's own settings in the scratch folder, never the user's
    let run = |args: &[&str], out: &std::path::Path| {
        let r = Command::new(&cli).args(args).arg("-o").arg(out).arg(&path).env("HOME", &dir).env("XDG_CONFIG_HOME", dir.join(".config")).output().expect("run kicad-cli");
        assert!(out.exists(), "kicad-cli could not read the file: {}{}", String::from_utf8_lossy(&r.stdout), String::from_utf8_lossy(&r.stderr));
    };
    let xml = dir.join("caps.xml");
    run(&["sch", "export", "netlist", "--format", "kicadxml"], &xml);
    let nets = xml_nets(&std::fs::read_to_string(&xml).unwrap());
    for i in 1..=ALL_ORIENTATIONS.len() {
        for pin in ["1", "2"] {
            let net = format!("C{i}_{pin}");
            assert_eq!(nets.get(&net).map(Vec::as_slice), Some(&[format!("C{i}.{pin}")][..]), "{net}: {nets:?}");
        }
    }
    let erc = dir.join("caps.json");
    run(&["sch", "erc", "--severity-all", "--format", "json"], &erc);
    let report: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&erc).unwrap()).unwrap();
    let kinds: Vec<String> = report["sheets"].as_array().unwrap().iter().flat_map(|s| s["violations"].as_array().unwrap().iter().map(|v| format!("{}: {}", v["type"], v["description"]))).collect();
    assert!(!kinds.iter().any(|k| k.contains("lib_symbol_mismatch") || k.contains("symbol library 'Device'")), "{kinds:?}");
    let _ = std::fs::remove_dir_all(&dir);
}
