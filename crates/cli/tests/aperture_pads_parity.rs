//! A part on a library footprint with pads on no copper layer (`Package_TO_SOT_SMD:TDSON-8-1`: eight paste windows and a mask opening, all numbered `""`, and
//! a paste margin on pins 1-4), placed from an intent at 90 degrees, held against kicad-cli: its DRC with `--schematic-parity` finds no difference (a `""` pad
//! is no pin the schematic lacks), no unconnected item names a pad with no copper (`CN_LIST::Add( PAD* )` leaves them out), and the library parity check
//! (`FOOTPRINT::FootprintNeedsUpdate`) finds the board's footprint the library's: every pad and margin of it is there. Before, the board had the five copper pads
//! alone and kicad-cli reported `lib_footprint_mismatch` for it.
//!
//! Slow tier (`EDA_SLOW_TESTS=1`, the real kicad-cli and KiCad's installed footprint libraries).

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

const INTENT: &str = r#"parts:
  - reference: Q1
    value: BSC028N06LS3
    footprint: "Package_TO_SOT_SMD:TDSON-8-1"
    pins: [{ number: "1", kind: passive }, { number: "2", kind: passive }, { number: "3", kind: passive }, { number: "4", kind: passive }, { number: "5", kind: passive }]
  - reference: R1
    value: 10k
    package: "0603"
    pins: [{ number: "1", kind: passive }, { number: "2", kind: passive }]
  - reference: R2
    value: 10k
    package: "0603"
    pins: [{ number: "1", kind: passive }, { number: "2", kind: passive }]
nets:
  - { name: GND, pins: [Q1.1, Q1.2, R1.1] }
  - { name: G, pins: [R1.2, Q1.3] }
  - { name: VCC, pins: [Q1.5, R2.1] }
  - { name: N1, pins: [R2.2, Q1.4] }
"#;

fn eda(args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_eda")).args(args).output().expect("run eda");
    let log = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success(), "eda {}:\n{log}", args.join(" "));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn kicad_cli() -> PathBuf {
    std::env::var_os("EDA_KICAD_CLI").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("kicad-cli"))
}

/// kicad-cli's library parity DRC of the board in `kicad` (its `.kicad` folder) against the installed libraries `libs`: the `lib_footprint_*` violations.
fn library_differences(kicad: &Path, libs: &[&str]) -> Vec<String> {
    let copy = kicad.parent().unwrap().join("library_parity");
    let _ = std::fs::remove_dir_all(&copy);
    std::fs::create_dir_all(&copy).unwrap();
    for name in ["board.kicad_pcb", "board.kicad_pro"] {
        std::fs::copy(kicad.join(name), copy.join(name)).unwrap();
    }
    let pro = std::fs::read_to_string(copy.join("board.kicad_pro")).unwrap();
    let pro = pro.replace("\"lib_footprint_issues\": \"ignore\"", "\"lib_footprint_issues\": \"error\"").replace("\"lib_footprint_mismatch\": \"ignore\"", "\"lib_footprint_mismatch\": \"error\"");
    std::fs::write(copy.join("board.kicad_pro"), pro).unwrap();
    let root = eda_kicad::default_footprint_library_root();
    let mut table = String::from("(fp_lib_table\n  (version 7)\n");
    for lib in libs {
        table.push_str(&format!("  (lib (name \"{lib}\")(type \"KiCad\")(uri \"{}\")(options \"\")(descr \"\"))\n", root.join(format!("{lib}.pretty")).display()));
    }
    table.push_str(")\n");
    std::fs::write(copy.join("fp-lib-table"), table).unwrap();
    let report = copy.join("drc.json");
    Command::new(kicad_cli()).args(["pcb", "drc", "--format", "json", "--severity-all", "-o"]).arg(&report).arg(copy.join("board.kicad_pcb")).output().expect("kicad-cli runs");
    let drc: Value = serde_json::from_str(&std::fs::read_to_string(&report).expect("kicad-cli wrote its DRC")).unwrap();
    drc["violations"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|v| v["type"].as_str().is_some_and(|t| t.starts_with("lib_footprint")))
        .map(|v| format!("{}: {}", v["type"].as_str().unwrap_or("?"), v["items"][0]["description"].as_str().unwrap_or("?")))
        .collect()
}

#[test]
fn kicad_cli_finds_the_aperture_pads_neither_missing_from_the_schematic_nor_unconnected_and_the_footprint_the_librarys() {
    if std::env::var_os("EDA_SLOW_TESTS").is_none() {
        eprintln!("skipped: slow test; set EDA_SLOW_TESTS=1 to run it");
        return;
    }
    if !eda_kicad::default_footprint_library_root().join("Package_TO_SOT_SMD.pretty").join("TDSON-8-1.kicad_mod").is_file() {
        eprintln!("KiCad footprint libraries not found; skipping");
        return;
    }
    let root = std::env::temp_dir().join(format!("eda_aperture_pads_parity_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let intent = root.join("tdson.yaml");
    std::fs::write(&intent, INTENT).unwrap();
    let (placed, b) = (root.join("placed"), root.join("board"));
    eda(&["place", intent.to_str().unwrap(), "-o", placed.to_str().unwrap(), "--seed", "0"]);
    eda(&["board", "new", intent.to_str().unwrap(), "-o", b.to_str().unwrap()]);
    // Q1 turned a quarter
    let mut design: Value = serde_json::from_str(&std::fs::read_to_string(placed.join("design.json")).unwrap()).unwrap();
    for f in design["placement"]["footprints"].as_array_mut().unwrap() {
        if f["id"] == "Q1" {
            f["rot"] = 90_000.into();
        }
    }
    std::fs::write(b.join("design.json"), serde_json::to_string(&design).unwrap()).unwrap();
    let drc: Value = serde_json::from_str(&eda(&["board", "drc", "-C", b.to_str().unwrap(), "--schematic-parity"])).expect("the DRC report is JSON");
    let parity: Vec<String> = drc["schematic_parity"].as_array().into_iter().flatten().map(|v| format!("{}: {}", v["type"].as_str().unwrap_or("?"), v["description"].as_str().unwrap_or("?"))).collect();
    assert!(parity.is_empty(), "kicad-cli's parity DRC: {parity:#?}");
    let pcb = std::fs::read_to_string(b.join(".kicad").join("board.kicad_pcb")).unwrap();
    assert_eq!(pcb.matches("(pad \"\" ").count(), 9, "Q1's 9 pads on no copper are on the board");
    // the unconnected items are the copper pads' (the board is not routed); none is a pad with no number
    let unconnected: Vec<String> = drc["unconnected_items"].as_array().into_iter().flatten().flat_map(|u| u["items"].as_array().cloned().unwrap_or_default()).filter_map(|i| i["description"].as_str().map(str::to_string)).collect();
    assert!(!unconnected.is_empty() && unconnected.iter().all(|d| d.starts_with("Pad ") && !d.starts_with("Pad  ") && !d.starts_with("Pad [")), "{unconnected:#?}");
    let library = library_differences(&b.join(".kicad"), &["Package_TO_SOT_SMD", "Resistor_SMD"]);
    assert!(library.is_empty(), "Update Footprints from Library would change: {library:#?}");
    let _ = std::fs::remove_dir_all(&root);
}
