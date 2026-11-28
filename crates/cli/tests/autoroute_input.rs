//! The autoroute (`eda board route`: the FreeRouting port) on the board it now builds -- no keep-out for a refdes label, pad-gap
//! keep-outs only between fine-pitch pins -- with and without FreeRouting 2.5's fanout pre-pass (`--fanout`).
//!
//! Slow tier (`EDA_SLOW_TESTS=1`, kicad-cli): kicad-cli's DRC is the judge. The board is `crates/freeroute/tests/design/
//! mcu_board_30plus_anneal1` (its intent and its placed design: 30 SMD parts on two layers). Routed either way, kicad-cli finds no
//! clearance, short, crossing, hole, edge or track-width violation and nothing unconnected.

use std::path::{Path, PathBuf};
use std::process::Command;

fn slow_tests_off() -> bool {
    let off = std::env::var_os("EDA_SLOW_TESTS").is_none();
    if off {
        eprintln!("skipped: slow test; set EDA_SLOW_TESTS=1 to run it");
    }
    off
}

fn eda(dir: &Path, args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_eda")).arg("board").args(args).arg("-C").arg(dir).output().expect("run eda");
    let log = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success(), "eda board {args:?} failed:\n{log}");
    String::from_utf8_lossy(&out.stdout).to_string()
}

/// A board directory made from the case's intent, its design the case's placed one.
fn placed_board(name: &str) -> PathBuf {
    let case = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../freeroute/tests/design/mcu_board_30plus_anneal1");
    let dir = std::env::temp_dir().join(format!("eda_autoroute_input_{}_{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let out = Command::new(env!("CARGO_BIN_EXE_eda")).args(["board", "new"]).arg(case.join("intent.yaml")).arg("-o").arg(&dir).output().expect("run eda");
    assert!(out.status.success(), "eda board new: {}", String::from_utf8_lossy(&out.stderr));
    std::fs::copy(case.join("design.json"), dir.join("design.json")).expect("the placed design");
    dir
}

/// kicad-cli's DRC of the board: the violations' types, and the unconnected items.
fn drc(dir: &Path) -> (Vec<String>, usize) {
    let report: serde_json::Value = serde_json::from_str(&eda(dir, &["drc"])).expect("the DRC report is JSON");
    let types = report["violations"].as_array().into_iter().flatten().filter_map(|v| v["type"].as_str().map(str::to_string)).collect();
    (types, report["unconnected_items"].as_array().map_or(0, Vec::len))
}

/// What the router is answerable for: copper against the edge, other copper and holes, and the connections.
const ROUTER_TYPES: &[&str] = &["copper_edge_clearance", "clearance", "shorting_items", "tracks_crossing", "hole_clearance", "hole_to_hole", "track_width"];

#[test]
fn an_autorouted_board_with_and_without_fanout_is_clean_for_kicad_clis_drc() {
    if slow_tests_off() {
        return;
    }
    for (name, flags) in [("plain", &["route"][..]), ("fanout", &["route", "--fanout"][..])] {
        let dir = placed_board(name);
        eda(&dir, flags);
        let routing: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.join("design.json")).unwrap()).unwrap();
        assert!(routing["routing"]["tracks"].as_array().is_some_and(|t| !t.is_empty()), "{name}: the board is routed");
        let (types, unconnected) = drc(&dir);
        let routed_wrong: Vec<&String> = types.iter().filter(|t| ROUTER_TYPES.contains(&t.as_str())).collect();
        assert!(routed_wrong.is_empty() && unconnected == 0, "{name}: kicad-cli finds {routed_wrong:?} and {unconnected} unconnected item(s) (all: {types:?})");
    }
}
