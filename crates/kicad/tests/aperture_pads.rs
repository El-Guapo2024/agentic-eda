//! A library footprint put on the board keeps its pads on no copper layer (`PAD::IsAperturePad`) and its pads' own paste margins (dog_power_supply's
//! `Package_TO_SOT_SMD:TDSON-8-1` MOSFETs, docs/parity/findings/dog-board-todo.md): the library's eight `(pad "" smd .. (layers "F.Paste"))` paste windows over the
//! drain and its `(pad "" smd custom .. (layers "F.Mask"))` mask opening, and the `(solder_paste_margin -0.05)` of pins 1-4. KiCad's board footprint is the library's
//! duplicate (`PCB_BASE_FRAME::loadFootprint`) and `PCB_IO_KICAD_SEXPR::format( const PAD* )` writes every pad of it. Before, the board's footprint had the five copper
//! pads alone: the drain (on `F.Cu` only) under solder mask with no paste, and pins 1-4 with full-size paste.
//!
//! The fast tests read the written board; the slow one (`EDA_SLOW_TESTS=1`) plots its paste and mask with kicad-cli.
use std::path::PathBuf;
use std::process::Command;

use eda_kicad::{export_kicad_pcb, parse_footprint_file, ExportMeta};
use eda_model::ir::{Design, FootprintInstance, PlacementSection, Point, Provenance, Side};
use eda_model::units::mm;
use eda_model::{ConstraintModel, Net, Part, Pin, PinKind};

/// `TDSON-8-1.kicad_mod` as KiCad's footprint library ships it (10.0).
const TDSON: &str = include_str!("fixtures/TDSON-8-1.kicad_mod");
const NAME: &str = "Package_TO_SOT_SMD:TDSON-8-1";

fn part(reference: &str) -> Part {
    Part {
        reference: reference.into(),
        mpn: None,
        lcsc: None,
        value: None,
        package: None,
        footprint: Some(NAME.into()),
        symbol: None,
        datasheet: None,
        pins: ["1", "2", "3", "4", "5"].iter().map(|n| Pin { number: (*n).into(), name: None, kind: PinKind::Passive }).collect(),
        body_nm: None,
        edge: None,
    }
}

/// Q1..Q4: TDSON-8-1 on the top at 90 degrees, and on the bottom at 0, 180 and 270, each with its source on S and its drain on D.
fn board() -> (Design, ConstraintModel) {
    let fp = parse_footprint_file(TDSON, NAME).unwrap();
    let poses = [("Q1", 90_000, Side::Top), ("Q2", 0, Side::Bottom), ("Q3", 180_000, Side::Bottom), ("Q4", 270_000, Side::Bottom)];
    let mut nets = vec![Net { name: "S".into(), pins: vec![] }, Net { name: "D".into(), pins: vec![] }];
    for (r, _, _) in poses {
        nets[0].pins.extend(["1", "2", "3"].iter().map(|n| format!("{r}.{n}")));
        nets[1].pins.push(format!("{r}.5"));
    }
    let model = ConstraintModel { parts: poses.iter().map(|(r, _, _)| part(r)).collect(), nets, footprints: vec![fp], ..Default::default() };
    let at = |x: f64, y: f64| Point { x: mm(x), y: mm(y) };
    let design = Design {
        schema: eda_model::ir::SCHEMA_VERSION,
        provenance: Provenance { engine_version: "0".into(), intent_hash: "aperture_pads".into(), seed: 0, stage_hashes: vec![] },
        schematic: None,
        nets: None,
        placement: Some(PlacementSection {
            outline: vec![at(0.0, 0.0), at(60.0, 0.0), at(60.0, 30.0), at(0.0, 30.0)],
            footprints: poses.iter().enumerate().map(|(i, (r, rot, side))| FootprintInstance { id: (*r).into(), at: at(10.0 + 13.0 * i as f64, 15.0), rot: *rot, side: *side, label: Default::default() }).collect(),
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

/// The `(pad ..)` lines of a footprint block.
fn pads(block: &str) -> Vec<&str> {
    block.lines().map(str::trim).filter(|l| l.starts_with("(pad ")).collect()
}

#[test]
fn the_library_footprint_keeps_its_aperture_pads_and_pad_margins() {
    let fp = parse_footprint_file(TDSON, NAME).unwrap();
    assert_eq!(fp.pads.iter().map(|p| p.number.as_str()).collect::<Vec<_>>(), ["1", "2", "3", "4", "5"], "the copper pads, the ones connectivity and the schematic see");
    let lib = fp.library.as_deref().unwrap();
    assert_eq!(lib.aperture_pads.len(), 9, "8 paste windows and the drain's mask opening");
    assert!(lib.aperture_pads.iter().all(|a| a.pad.number.is_empty()));
    assert_eq!(lib.aperture_pads.iter().filter(|a| a.layers == ["F.Paste"]).count(), 8);
    let mask: Vec<_> = lib.aperture_pads.iter().filter(|a| a.layers == ["F.Mask"]).collect();
    assert_eq!(mask.len(), 1);
    assert_eq!(mask[0].pad.shape, eda_model::PadShape::Custom);
    assert_eq!(mask[0].pad.ext.custom.as_ref().map(|c| c.primitives.len()), Some(4), "its four primitives");
    assert_eq!(mask[0].tokens, ["(zone_connect 0)", "(thermal_bridge_angle 45)"]);
    // pins 1-4: paste margin -0.05; the drain pad: on F.Cu alone
    for (i, p) in lib.pads.iter().enumerate() {
        assert_eq!(p.solder_paste_margin, (i < 4).then(|| mm(-0.05)), "pad {}", fp.pads[i].number);
    }
    assert!(lib.pads[4].no_paste && lib.pads[4].no_mask);
}

#[test]
fn the_written_board_has_every_pad_of_the_library_footprint_on_either_side_at_any_angle() {
    let (design, model) = board();
    let text = export_kicad_pcb(&design, &model, &ExportMeta { date: "2026-01-01", title: "aperture_pads" }).unwrap();
    let mut uuids = std::collections::BTreeSet::new();
    for (r, side) in [("Q1", Side::Top), ("Q2", Side::Bottom), ("Q3", Side::Bottom), ("Q4", Side::Bottom)] {
        let b = block(&text, r);
        let all = pads(b);
        assert_eq!(all.len(), 14, "{r}: 5 copper pads and 9 with none: {b}");
        let (paste, mask) = if side == Side::Top { ("F.Paste", "F.Mask") } else { ("B.Paste", "B.Mask") };
        let aperture: Vec<&str> = all.iter().copied().filter(|l| l.starts_with("(pad \"\" ")).collect();
        assert_eq!(aperture.len(), 9, "{r}");
        assert_eq!(aperture.iter().filter(|l| l.contains(&format!("(layers \"{paste}\")"))).count(), 8, "{r}: the paste windows on its side: {aperture:#?}");
        let opening: Vec<&&str> = aperture.iter().filter(|l| l.contains(&format!("(layers \"{mask}\")"))).collect();
        assert_eq!(opening.len(), 1, "{r}: the drain's mask opening");
        assert!(opening[0].starts_with("(pad \"\" smd custom") && opening[0].contains("(options (clearance outline) (anchor rect))") && opening[0].matches("(gr_poly").count() == 4, "{r}: {}", opening[0]);
        assert!(opening[0].contains("(zone_connect 0) (thermal_bridge_angle 45)"), "{r}: {}", opening[0]);
        // no net on a pad with no copper
        assert!(aperture.iter().all(|l| !l.contains("(net ")), "{r}");
        // pins 1-4 keep the library's paste margin
        for n in ["1", "2", "3", "4"] {
            let line = all.iter().find(|l| l.starts_with(&format!("(pad \"{n}\" "))).unwrap();
            assert!(line.contains("(solder_paste_margin -0.05)"), "{r}.{n}: {line}");
        }
        assert!(!all.iter().find(|l| l.starts_with("(pad \"5\" ")).unwrap().contains("solder_paste_margin"), "{r}.5");
        // every pad its own uuid
        for l in &all {
            let u = l.split("(uuid \"").nth(1).and_then(|t| t.split('"').next()).unwrap().to_string();
            assert!(uuids.insert(u), "{r}: a uuid used twice: {l}");
        }
        // the angle of an aperture pad is the footprint's on the board, like a copper pad's (`(at x y angle)`; a custom pad on the bottom is written half a turn
        // round in its own frame, as a copper one is, `half_turn_pad`)
        let angle_of = |l: &str| l.split("(at ").nth(1).unwrap().split(')').next().unwrap().split_whitespace().nth(2).map(str::to_string);
        let copper_angle = angle_of(all.iter().find(|l| l.starts_with("(pad \"1\" ")).unwrap());
        assert!(aperture.iter().filter(|l| !l.contains(" custom ")).all(|l| angle_of(l) == copper_angle), "{r}: {copper_angle:?} {aperture:#?}");
    }
}

/// The board read back by the board's reader: the aperture pads are its footprint's pads on no copper (`FootprintExtra::aux_pads`), and its copper pads are the five.
#[test]
fn the_written_board_reads_back_with_the_same_pads() {
    let (design, model) = board();
    let text = export_kicad_pcb(&design, &model, &ExportMeta { date: "2026-01-01", title: "aperture_pads" }).unwrap();
    let (back, back_model, _) = eda_kicad::import_kicad_pcb(&text).expect("reads");
    for r in ["Q1", "Q2", "Q3", "Q4"] {
        let extra = back.drawings.as_ref().unwrap().footprint_extras.iter().find(|e| e.id == r).unwrap();
        assert_eq!(extra.aux_pads.len(), 9, "{r}");
        let name = back_model.parts.iter().find(|p| p.reference == r).and_then(|p| p.footprint.clone()).unwrap();
        let fp = back_model.footprints.iter().find(|f| f.name == name).unwrap();
        assert_eq!(fp.pads.len(), 5, "{r}");
    }
}

// ------------------------------------------------------------------------------------------------- kicad-cli

fn kicad_cli() -> PathBuf {
    std::env::var_os("EDA_KICAD_CLI").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("kicad-cli"))
}

/// The objects a Gerber file draws: each flash (`D03`) as the box of its aperture (`%ADD..%`: `C`, `R`, `O`, the `RoundRect` macro KiCad defines, a custom
/// pad's `FreePoly<n>` outline turned by its angle) round its place, and each region (`G36` .. `G37`) as the box of its points. Millimetres, `%FSLAX46Y46*%`.
fn gerber_boxes(text: &str) -> Vec<(f64, f64, f64, f64)> {
    let num = |s: &str| s.parse::<f64>().unwrap_or(0.0);
    let mut apertures: std::collections::BTreeMap<String, (f64, f64)> = Default::default();
    let (mut current, mut x, mut y, mut region): (String, f64, f64, Option<Vec<(f64, f64)>>) = (String::new(), 0.0, 0.0, None);
    let mut out = Vec::new();
    // the outline primitives (`4,1,n,x0,y0,..,angle`) of each aperture macro but `RoundRect`: KiCad's `FreePoly<n>` of a custom pad
    let mut macros: std::collections::BTreeMap<String, Vec<(f64, f64)>> = Default::default();
    let mut in_macro: Option<String> = None;
    for raw in text.split('\n') {
        let line = raw.trim();
        if let Some(name) = line.strip_prefix("%AM") {
            in_macro = Some(name.trim_end_matches('*').to_string());
            continue;
        }
        if let Some(name) = in_macro.clone() {
            if let Some(prim) = line.strip_prefix("4,1,") {
                let p: Vec<f64> = prim.trim_end_matches('%').trim_end_matches('*').split(',').map(num).collect();
                let n = p[0] as usize + 1;
                macros.entry(name).or_default().extend((0..n).map(|i| (p[1 + 2 * i], p[2 + 2 * i])));
            }
            if line.ends_with('%') {
                in_macro = None;
            }
            continue;
        }
        if let Some(def) = line.strip_prefix("%ADD") {
            let def = def.trim_end_matches("*%");
            let digits: String = def.chars().take_while(|c| c.is_ascii_digit()).collect();
            let rest = &def[digits.len()..];
            let (kind, params) = rest.split_once(',').unwrap_or((rest, ""));
            let p: Vec<f64> = params.split('X').map(num).collect();
            let size = match kind {
                "C" => (p[0], p[0]),
                "R" | "O" => (p[0], p[1]),
                // `RoundRect,r,x1,y1,x2,y2,x3,y3,x4,y4[,angle]`: the four corner circles' centres
                "RoundRect" => {
                    let (r, xs, ys) = (p[0], [p[1], p[3], p[5], p[7]], [p[2], p[4], p[6], p[8]]);
                    let w = xs.iter().cloned().fold(f64::MIN, f64::max) - xs.iter().cloned().fold(f64::MAX, f64::min) + 2.0 * r;
                    let h = ys.iter().cloned().fold(f64::MIN, f64::max) - ys.iter().cloned().fold(f64::MAX, f64::min) + 2.0 * r;
                    (w, h)
                }
                // a custom pad's macro, turned by its parameter (degrees, anticlockwise)
                name => match macros.get(name) {
                    Some(pts) => {
                        let (sin, cos) = p.first().copied().unwrap_or(0.0).to_radians().sin_cos();
                        let turned: Vec<(f64, f64)> = pts.iter().map(|(x, y)| (x * cos - y * sin, x * sin + y * cos)).collect();
                        let (x0, x1) = turned.iter().fold((f64::MAX, f64::MIN), |(a, b), p| (a.min(p.0), b.max(p.0)));
                        let (y0, y1) = turned.iter().fold((f64::MAX, f64::MIN), |(a, b), p| (a.min(p.1), b.max(p.1)));
                        (x1 - x0, y1 - y0)
                    }
                    None => (0.0, 0.0),
                },
            };
            apertures.insert(format!("D{digits}"), size);
            continue;
        }
        if line.starts_with('%') {
            continue;
        }
        if line.starts_with("G36") {
            region = Some(Vec::new());
            continue;
        }
        if line.starts_with("G37") {
            if let Some(pts) = region.take().filter(|p| !p.is_empty()) {
                let (x0, x1) = pts.iter().fold((f64::MAX, f64::MIN), |(a, b), p| (a.min(p.0), b.max(p.0)));
                let (y0, y1) = pts.iter().fold((f64::MAX, f64::MIN), |(a, b), p| (a.min(p.1), b.max(p.1)));
                out.push((x0, y0, x1, y1));
            }
            continue;
        }
        let body = line.trim_end_matches('*');
        if body.starts_with('D') && body[1..].chars().all(|c| c.is_ascii_digit()) && body.len() > 1 && num(&body[1..]) >= 10.0 {
            current = body.to_string();
            continue;
        }
        if body.starts_with('X') || body.starts_with('Y') {
            let take = |tag: char| -> Option<f64> {
                let i = body.find(tag)?;
                let digits: String = body[i + 1..].chars().take_while(|c| c.is_ascii_digit() || *c == '-').collect();
                Some(num(&digits) / 1e6)
            };
            x = take('X').unwrap_or(x);
            y = take('Y').unwrap_or(y);
            if let Some(pts) = region.as_mut() {
                pts.push((x, y));
            } else if body.ends_with("D03") {
                let (w, h) = apertures.get(&current).copied().unwrap_or((0.0, 0.0));
                out.push((x - w / 2.0, y - h / 2.0, x + w / 2.0, y + h / 2.0));
            }
        }
    }
    out
}

/// kicad-cli plots the board's paste and mask: on Q1 (top, 90 degrees) the drain's mask opening (its anchor 3.75 x 4.41 mm, the four tabs to 2.675 mm) and the eight
/// paste windows (four 1.5 mm squares and four 0.75 x 0.5 mm), and pins 1-4's paste at 0.75 x 0.4 mm (0.85 x 0.5 less 0.05 each side); the same on Q2's bottom.
#[test]
fn kicad_cli_plots_the_stencil_windows_and_the_drain_mask_opening() {
    if std::env::var_os("EDA_SLOW_TESTS").is_none() {
        eprintln!("skipped: slow test; set EDA_SLOW_TESTS=1 to run it");
        return;
    }
    let (design, model) = board();
    let text = export_kicad_pcb(&design, &model, &ExportMeta { date: "2026-01-01", title: "aperture_pads" }).unwrap();
    let dir = std::env::temp_dir().join(format!("eda_aperture_pads_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let pcb = dir.join("board.kicad_pcb");
    std::fs::write(&pcb, &text).unwrap();
    let run = Command::new(kicad_cli()).env("HOME", &dir).env("KICAD_CONFIG_HOME", dir.join("cfg")).args(["pcb", "export", "gerbers", "--layers", "F.Paste,F.Mask,B.Paste,B.Mask", "--no-protel-ext", "-o"]).arg(&dir).arg(&pcb).output().expect("kicad-cli runs");
    assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
    let read = |layer: &str| std::fs::read_to_string(dir.join(format!("board-{}.gbr", layer.replace('.', "_")))).expect("the plot");
    // the objects within 4 mm of a footprint's place (Q1 at x 10, Q2 at x 23; the file's y is up, the board's down)
    let near = |boxes: &[(f64, f64, f64, f64)], cx: f64| -> Vec<(f64, f64)> {
        let mut v: Vec<(f64, f64)> = boxes.iter().filter(|b| ((b.0 + b.2) / 2.0 - cx).abs() < 4.0 && ((b.1 + b.3) / 2.0 + 15.0).abs() < 4.0).map(|b| (b.2 - b.0, b.3 - b.1)).collect();
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        v
    };
    let round = |v: Vec<(f64, f64)>| -> Vec<(i64, i64)> { v.into_iter().map(|(w, h)| ((w * 100.0).round() as i64, (h * 100.0).round() as i64)).collect() };
    for (layer_paste, layer_mask, cx, turned) in [("F.Paste", "F.Mask", 10.0, true), ("B.Paste", "B.Mask", 23.0, false)] {
        let paste = round(near(&gerber_boxes(&read(layer_paste)), cx));
        // (w, h) in hundredths of a mm on the board: Q1 is turned a quarter, Q2 is not
        let sw = |w: i64, h: i64| if turned { (h, w) } else { (w, h) };
        let mut want = vec![sw(75, 40); 4];
        want.extend(vec![(150, 150); 4]);
        want.extend(vec![sw(75, 50); 4]);
        want.sort();
        assert_eq!(paste, want, "{layer_paste}: pins 1-4's paste and the eight windows");
        let mask = near(&gerber_boxes(&read(layer_mask)), cx);
        // pins 1-4's openings, and the drain's: its anchor and tabs together span 4.55 x 4.41 mm (x -1.875 .. 2.675, y -2.205 .. 2.205 round the pad)
        let big: Vec<&(f64, f64)> = mask.iter().filter(|(w, h)| w.max(*h) > 3.0).collect();
        assert!(!big.is_empty(), "{layer_mask}: the drain's mask opening: {mask:?}");
        let (w, h) = mask.iter().fold((0.0f64, 0.0f64), |(a, b), (w, h)| if w.max(*h) > 3.0 { (a.max(*w), b.max(*h)) } else { (a, b) });
        let (w, h) = if turned { (h, w) } else { (w, h) };
        assert!((w - 4.55).abs() < 0.01 && (h - 4.41).abs() < 0.01, "{layer_mask}: the drain's opening is {w} x {h}: {mask:?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
