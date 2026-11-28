//! A board named by a relative `-C` reads the same as one named by its absolute path. KiCad's `KIPRJMOD` is the project's folder as an absolute path
//! (`PROJECT::GetProjectPath`); a relative `-C b` once gave `KIPRJMOD=b`, which the project table's row `${KIPRJMOD}/proj.pretty` expanded to
//! `b/proj.pretty` and then joined to the table's own folder a second time (`b/b/proj.pretty`): every footprint of the project library was lost
//! ("the part has no resolvable footprint", and in the studio "this part resolves to no footprint, so its area is unknown"). A relative `intent` in
//! `board.json` is relative to the board's folder, not to the working directory.

use std::path::{Path, PathBuf};
use std::process::Command;

fn eda_in(cwd: &Path, args: &[&str]) -> (bool, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_eda")).current_dir(cwd).args(args).output().expect("run eda");
    (out.status.success(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

const INTENT: &str = r#"parts:
  - reference: U1
    value: X
    footprint: "proj:Two"
    pins: [{ number: "1", kind: passive }, { number: "2", kind: passive }]
  - reference: R1
    value: 1k
    package: "0603"
    pins: [{ number: "1", kind: passive }, { number: "2", kind: passive }]
nets:
  - { name: N1, pins: [U1.1, R1.1] }
  - { name: N2, pins: [U1.2, R1.2] }
"#;

const FOOTPRINT: &str = r#"(footprint "Two"
	(version 20241229)
	(generator "pcbnew")
	(layer "F.Cu")
	(property "Reference" "REF**" (at 0 -2 0) (layer "F.SilkS") (effects (font (size 1 1) (thickness 0.15))))
	(property "Value" "Two" (at 0 2 0) (layer "F.Fab") (effects (font (size 1 1) (thickness 0.15))))
	(fp_rect (start -2 -1) (end 2 1) (stroke (width 0.05) (type solid)) (fill no) (layer "F.CrtYd"))
	(pad "1" smd rect (at -1 0) (size 1 1) (layers "F.Cu" "F.Paste" "F.Mask"))
	(pad "2" smd rect (at 1 0) (size 1 1) (layers "F.Cu" "F.Paste" "F.Mask"))
)
"#;

/// A board folder `<parent>/b` whose part U1 is in its project footprint library (`fp-lib-table`: `${KIPRJMOD}/proj.pretty`), its intent named by
/// its absolute path (as `eda board new` writes it), or relative to the folder.
fn project_with_its_own_library(tag: &str, relative_intent: bool) -> PathBuf {
    let parent = std::env::temp_dir().join(format!("eda_relative_board_dir_{}_{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&parent);
    let b = parent.join("b");
    std::fs::create_dir_all(b.join("proj.pretty")).unwrap();
    std::fs::write(b.join("b.yaml"), INTENT).unwrap();
    std::fs::write(b.join("proj.pretty/Two.kicad_mod"), FOOTPRINT).unwrap();
    std::fs::write(b.join("fp-lib-table"), "(fp_lib_table\n\t(version 7)\n\t(lib (name \"proj\")(type \"KiCad\")(uri \"${KIPRJMOD}/proj.pretty\")(options \"\")(descr \"\"))\n)\n").unwrap();
    let (ok, log) = eda_in(&parent, &["board", "new", "b/b.yaml", "-o", "b"]);
    assert!(ok, "board new:\n{log}");
    if !relative_intent {
        return parent;
    }
    let meta = std::fs::read_to_string(b.join("board.json")).unwrap();
    let mut meta: serde_json::Value = serde_json::from_str(&meta).unwrap();
    meta["intent"] = serde_json::json!("b.yaml");
    std::fs::write(b.join("board.json"), serde_json::to_string_pretty(&meta).unwrap()).unwrap();
    parent
}

#[test]
fn a_relative_board_dir_finds_the_project_footprint_library() {
    assert_reads_the_same_from_anywhere(&project_with_its_own_library("place", false));
}

#[test]
fn a_relative_intent_is_relative_to_the_board_folder() {
    assert_reads_the_same_from_anywhere(&project_with_its_own_library("intent", true));
}

fn assert_reads_the_same_from_anywhere(parent: &Path) {
    // the outline `eda board new` drew is 6 x 6 mm at (146, 102) on the page; U1's courtyard is 4 x 2 mm
    let (ok, log) = eda_in(parent, &["board", "place", "U1", "--at", "149,105", "-C", "b"]);
    assert!(ok, "U1 is placed from the parent folder with -C b:\n{log}");
    assert!(!log.contains("no resolvable footprint"), "{log}");
    let (ok, log) = eda_in(parent, &["board", "check", "-C", "b"]);
    assert!(ok && log.contains("1/2 placed") && log.contains("no failures"), "board check -C b:\n{log}");
    // the same board from its own folder and by its absolute path reads the same
    let (_, inside) = eda_in(&parent.join("b"), &["board", "check", "-C", "."]);
    let abs = parent.join("b").display().to_string();
    let (_, absolute) = eda_in(Path::new("/"), &["board", "check", "-C", &abs]);
    assert_eq!((inside.trim(), absolute.trim()), (log.trim(), log.trim()));
    let _ = std::fs::remove_dir_all(parent);
}
