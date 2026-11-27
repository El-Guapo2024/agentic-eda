//! `eda` — the loop runner. Drives intent -> schematic -> placement ->
//! routing through the gates, logging every candidate to JSONL, and
//! writing `design.json` plus renders/exports next to it.
//!
//! No argument-parsing crate: the surface is small and stable.
//!
//! ```text
//! eda lint      <intent.zen|model.yaml>
//! eda schematic <intent> [-o out_dir] [--seed N]
//! eda place     <intent> [-o out_dir] [--seed N] [--design design.json]
//! eda route     <intent> [-o out_dir] [--seed N] [--design design.json]
//! eda pipeline  <intent> [-o out_dir] [--seed N]        # all three, gated
//! eda export    <intent> --design design.json [-o out_dir]   # kicad_sch + circuit json
//! eda check     <intent> --design design.json          # run every gate, print scorecard
//! eda import-pl <intent> --design design.json --pl x.gp.pl [-o out]  # Bookshelf placement (Cypress) -> design.json
//! eda import-kicad <board.kicad_pcb> -o <dir>           # KiCad board -> an `eda board` directory
//! eda import-kicad <file of another EDA> -o <dir>     # Eagle, Altium, CADSTAR, PADS, ... through kicad-cli; a board brings its schematic of the same name
//! ```

mod board;
mod route_stage;
mod net_names;
mod sch_component_classes;
mod board_control_api;
mod board_output_api;
mod body_api;
mod board3d_api;
mod display_api;
mod model3d_api;
mod extruded_body_api;
mod microwave_api;
mod specctra_api;
mod model3d_tab_api;
mod embedded_api;
mod clipboard_api;
mod bom_plugins;
mod cleanup_api;
mod convert_api;
mod fab_api;
mod fill_api;
mod via_stitch_api;
mod rule_editor_api;
mod board_setup_api;
mod fp_art_json;
mod fp_board_items_json;
mod fp_assign_api;
mod fp_json;
mod pad_nets_api;
mod back_annotate_api;
mod append_api;
/// File > Import > Netlist...: Load and Test Netlist, and the library footprints an import carries.
mod netlist_api;
mod cvpcb_api;
mod design_block_api;
mod graphics_api;
mod library_api;
mod library_buffer;
mod library_convert;
mod http_lib;
mod library_index;
mod library_live;
mod library_place;
mod library_save_api;
mod library_search;
mod library_tables;
mod library_verdict;
mod library_watch;
mod parts;
mod rescue_api;
mod legacy_import;
mod legacy_rescue;
mod text_variables;
mod table_json;
mod text_vars_json;
mod variant_view;
mod page_json;
mod drawing_sheet_api;
mod barcode_api;
mod multichannel_api;
mod image_api;
mod pcb_items_json;
mod fp_items_json;
mod dimension_api;
mod sch_api;
mod sch_clipboard_api;
mod sch_control_api;
mod sch_export_api;
mod sch_hierarchy_api;
mod sch_move_api;
mod sch_place_api;
mod sch_label_api;
mod fonts_api;
mod fab_cmd;
#[cfg(test)]
mod gate_vs_kicad;
mod foreign_api;
mod import_settings_api;
mod sch_import_settings_api;
mod altium_variants;
mod import_foreign;
mod import_kicad;
mod route_api;
mod sch_output_api;
mod vcs;
mod sim_api;
mod sim_model_api;
mod sheet_drop_api;
mod sheet_import;
#[cfg(test)]
mod sch_hierarchy_tests;
#[cfg(test)]
mod sch_setup_tests;
#[cfg(test)]
mod u5_dialogs_tests;
mod studio;
mod view_api;
mod workspace;
mod appearance_api;
mod kicad_engine;
mod kicad_lane;
mod tune_api;
mod inspect_api;
mod net_inspector_api;
mod drill_groups_api;
mod board_net_edits;
mod tune_edit;

use eda_model::units::{mm, Nm};
use eda::prelude::*;
use eda::{export_kicad_pcb, export_kicad_sch, hpwl, lint, place, render_schematic, to_circuit_json, PlaceOptions, Placer};
use eda::ExportMeta;
use eda_model::ir::Stage;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;
use eda::model::ir::Point;


struct Args {
    cmd: String,
    intent: PathBuf,
    out: PathBuf,
    seed: u64,
    design: Option<PathBuf>,
    use_pcb_cli: bool,
    pl: Option<PathBuf>,
    /// Placement generator: "anneal" (eda-place, default) or "cypress".
    placer: String,
    /// Run the VLM judge after each stage (pipeline) — needs ANTHROPIC_API_KEY.
    judge: bool,
    /// Also write a fabrication package (gerbers, drill, BOM, placement).
    fab: bool,
    /// Also run kicad-cli's DRC as part of `check`.
    drc: bool,
}

fn parse_args() -> Result<Args, String> {
    let mut it = std::env::args().skip(1);
    let cmd = it.next().ok_or("missing command")?;
    let mut intent: Option<PathBuf> = None;
    let mut out = PathBuf::from("out");
    let mut seed = 0u64;
    let mut design = None;
    let mut use_pcb_cli = false;
    let mut pl = None;
    let mut placer = String::new(); // empty = take the intent's solver.placer
    let mut judge = false;
    let mut fab = false;
    let mut drc = false;
    while let Some(a) = it.next() {
        match a.as_str() {
            "-o" | "--out" => out = PathBuf::from(it.next().ok_or("-o needs a path")?),
            "--seed" => seed = it.next().ok_or("--seed needs a number")?.parse().map_err(|_| "bad --seed")?,
            "--design" => design = Some(PathBuf::from(it.next().ok_or("--design needs a path")?)),
            "--pcb-cli" => use_pcb_cli = true,
            "--pl" => pl = Some(PathBuf::from(it.next().ok_or("--pl needs a path")?)),
            "--placer" => placer = it.next().ok_or("--placer needs anneal|cypress|build|flash")?,
            "--judge" => judge = true,
            "--fab" => fab = true,
            "--drc" => drc = true,
            s if s.starts_with('-') => return Err(format!("unknown flag {s}")),
            s => intent = Some(PathBuf::from(s)),
        }
    }
    Ok(Args { cmd, intent: intent.ok_or("missing intent path")?, out, seed, design, use_pcb_cli, pl, placer, judge, fab, drc })
}

fn usage() -> ExitCode {
    eprintln!("usage: eda <lint|schematic|place|route|pipeline|solve|export|check|import-pl|judge> <intent> [-o out] [--seed N] [--design design.json] [--pl x.pl] [--placer anneal|cypress|build|flash] [--judge] [--fab] [--drc] [--pcb-cli]");
    ExitCode::from(2)
}

fn print_checks(title: &str, checks: &[CheckResult]) -> bool {
    let fails = checks.iter().filter(|c| c.status == CheckStatus::Fail).count();
    let warns = checks.iter().filter(|c| c.status == CheckStatus::Warn).count();
    println!("{title}: {} checks, {fails} fail, {warns} warn", checks.len());
    for c in checks {
        if c.status != CheckStatus::Pass {
            println!("  [{:?}] {} @ {}: {}", c.status, c.check, c.location.as_deref().unwrap_or("-"), c.hint.as_deref().unwrap_or(""));
            if let Some(sg) = c.detail.as_ref().and_then(|d| d.get("suggest")).and_then(|v| v.as_str()) {
                println!("      suggest: {sg}");
            }
        }
    }
    fails == 0
}

/// Run kicad-cli's DRC on the design (derived files in `<out>/.kicad`) and
/// print a scorecard the same shape `print_checks` uses. A `warning`-severity
/// item does not fail the run (KiCad's own default severities); an `error`
/// does.
fn print_drc(d: &eda_model::ir::Design, model: &ConstraintModel, work: &Path) -> Result<bool, Vec<CheckResult>> {
    let report = eda_kicad_engine::drc(d, model, work, false)?;
    // A violation the design waived (`design.drawings.drc_exclusions`) is reported flagged, and is not a finding.
    let all: Vec<_> = report.violations.iter().chain(report.unconnected_items.iter()).filter(|v| !v.excluded).collect();
    let errors = all.iter().filter(|v| v.severity == "error").count();
    let warnings = all.iter().filter(|v| v.severity == "warning").count();
    println!("drc ({}): {} violations, {errors} error, {warnings} warning", report.engine, all.len());
    for v in &all {
        let refs: Vec<String> = v.items.iter().map(|it| it.description.clone()).collect();
        println!("  [{}] {}: {}", v.severity, v.kind, v.description);
        if !refs.is_empty() {
            println!("      {}", refs.join(" <-> "));
        }
    }
    Ok(errors == 0)
}

fn load_model(args: &Args) -> Result<ConstraintModel, Vec<CheckResult>> {
    let m = load_model_unchecked(args)?;
    // Validate at the door, once, so nothing downstream has to invent a
    // value for a board that never made sense. Every reader that used to
    // cope with a zero grid or an empty stackup was quietly deciding what
    // the board meant; this is where that stops being their problem.
    let mut bad = m.board.validate();
    // Validate the footprint each part actually *resolves* to, not just
    // the intent's inline list: `footprint_of` falls back to the built-in
    // library, which is where most parts get their pads, so checking only
    // `m.footprints` would have left the library unchecked and made this
    // gate a near no-op.
    let mut checked: std::collections::HashSet<String> = std::collections::HashSet::new();
    for part in &m.parts {
        if let Some(fp) = m.footprint_of(part) {
            if checked.insert(fp.name.clone()) {
                bad.extend(fp.validate());
            }
        }
    }
    for fp in &m.footprints {
        if checked.insert(fp.name.clone()) {
            bad.extend(fp.validate());
        }
    }
    if !bad.is_empty() {
        return Err(bad);
    }
    Ok(m)
}

fn load_model_unchecked(args: &Args) -> Result<ConstraintModel, Vec<CheckResult>> {
    let ext = args.intent.extension().and_then(|e| e.to_str()).unwrap_or("");
    let mut model: ConstraintModel = match ext {
        "yaml" | "yml" => {
            let text = std::fs::read_to_string(&args.intent).map_err(|e| vec![CheckResult::fail("io", args.intent.display().to_string(), e.to_string())])?;
            serde_yaml::from_str(&text).map_err(|e| vec![CheckResult::fail("yaml", args.intent.display().to_string(), e.to_string())])?
        }
        "json" => {
            let text = std::fs::read_to_string(&args.intent).map_err(|e| vec![CheckResult::fail("io", args.intent.display().to_string(), e.to_string())])?;
            serde_json::from_str(&text).map_err(|e| vec![CheckResult::fail("json", args.intent.display().to_string(), e.to_string())])?
        }
        _ => {
            if args.use_pcb_cli {
                import_zen_cli(&args.intent)?
            } else {
                import_zen(&args.intent)?
            }
        }
    };
    resolve_footprint_libraries(&mut model);
    resolve_symbol_libraries(&mut model);
    Ok(model)
}

/// For every part naming a `"Library:Footprint"` footprint not already in
/// `model.footprints`, try to load it from the KiCad footprint libraries
/// (see `eda::default_footprint_library_root`, overridable with
/// `EDA_KICAD_FOOTPRINTS`) and add it there -- so `model.footprint_of`
/// resolves it exactly as if the intent had defined it inline. Best-effort:
/// a name that does not resolve is left for `footprint_of` to fail on
/// downstream, the same as a typo in a built-in package name already does.
/// The one place every intent this binary loads -- `.yaml`/`.json`/`.zen`,
/// and `eda board new`/`eda board <verb>`'s own intent reads -- passes
/// through, so a part only has to name its footprint once.
pub(crate) fn resolve_footprint_libraries(model: &mut ConstraintModel) {
    let root = eda::default_footprint_library_root();
    for w in eda::resolve_library_footprints(model, &root) {
        eprintln!("footprint library: {w}");
    }
}

/// For every part whose resolved `lib_id` (`symbol:` in the intent, or a
/// sensible default by kind -- see `eda_model::symbol::resolve_lib_id`)
/// names a real KiCad symbol library, try to load it from the installed
/// libraries (`eda::default_symbol_library_root`, overridable with
/// `EDA_KICAD_SYMBOLS`) and add it to `model.symbols` -- so the schematic
/// exporter and the ERC port both see the part's real pin electrical types
/// and real graphics instead of falling all the way back to a synthesized
/// generic box. Best-effort, the same as `resolve_footprint_libraries`: a
/// part that resolves to no real library (most ICs) is untouched here and
/// stays a synthesized box at export time.
pub(crate) fn resolve_symbol_libraries(model: &mut ConstraintModel) {
    let root = eda::default_symbol_library_root();
    for w in eda::resolve_library_symbols(model, &root) {
        eprintln!("symbol library: {w}");
    }
}

/// [`resolve_footprint_libraries`] for the board in `dir`: a `Library:Footprint` is found the way KiCad finds it, through the board's footprint library
/// tables -- KiCad's installed libraries by the global table, the board's own by its project table -- and the tables are read only when a part names one
/// the model does not have yet.
pub(crate) fn resolve_footprint_libraries_of(dir: &Path, model: &mut ConstraintModel) {
    use library_index::{Kind, LibSource};
    let libs = std::cell::OnceCell::new();
    let warnings = eda_kicad::resolve_library_footprints_with(model, |lib_id| {
        let (lib, item) = lib_id.split_once(':')?;
        if !library_index::legal_library_name(item) {
            return None;
        }
        let libs = libs.get_or_init(|| library_tables::libs(dir, Kind::Footprint));
        Some(libs.lib_path(Kind::Footprint, lib).ok()?.join(format!("{item}.kicad_mod"))).filter(|p| p.is_file())
    });
    for w in warnings {
        eprintln!("footprint library: {w}");
    }
}

/// [`resolve_symbol_libraries`] for the board in `dir`: a library's nickname is found through the board's symbol library tables.
pub(crate) fn resolve_symbol_libraries_of(dir: &Path, model: &mut ConstraintModel) {
    use library_index::{Kind, LibSource};
    let libs = std::cell::OnceCell::new();
    let warnings = eda_kicad::resolve_library_symbols_with(model, |lib_name| {
        let libs = libs.get_or_init(|| library_tables::libs(dir, Kind::Symbol));
        // a `.kicad_sym` file, or a `.kicad_symdir` folder (KiCad 10's form, the only one kicad-symbols ships now): `find_symbol_library_file`
        // takes both for the installed root, and a table's row names either
        libs.lib_path(Kind::Symbol, lib_name).ok().filter(|p| p.is_file() || eda_kicad::can_read_symbol_library(p))
    });
    for w in warnings {
        eprintln!("symbol library: {w}");
    }
}

fn intent_hash(path: &Path) -> String {
    std::fs::read(path).map(|b| blake3::hash(&b).to_hex().to_string()).unwrap_or_default()
}

fn write(path: &Path, bytes: &[u8]) -> Result<(), Vec<CheckResult>> {
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p).map_err(|e| vec![CheckResult::fail("io", p.display().to_string(), e.to_string())])?;
    }
    std::fs::write(path, bytes).map_err(|e| vec![CheckResult::fail("io", path.display().to_string(), e.to_string())])
}

fn load_design(path: &Path) -> Result<Design, Vec<CheckResult>> {
    let text = std::fs::read_to_string(path).map_err(|e| vec![CheckResult::fail("io", path.display().to_string(), e.to_string())])?;
    serde_json::from_str(&text).map_err(|e| vec![CheckResult::fail("design_json", path.display().to_string(), e.to_string())])
}

fn save_design(out: &Path, design: &Design) -> Result<(), Vec<CheckResult>> {
    let bytes = design.canonical_bytes().map_err(|e| vec![CheckResult::fail("design_json", "design", e.to_string())])?;
    write(&out.join("design.json"), &bytes)
}

struct Ctx {
    args: Args,
    model: ConstraintModel,
    log: RunLog,
    ihash: String,
    /// What result.json is built from: one entry per gate stage run.
    report: Report,
}

#[derive(Default)]
struct Report {
    stages: Vec<serde_json::Value>,
    strategy: Option<serde_json::Value>,
    started: Option<Instant>,
}

impl Ctx {
    fn record(&mut self, stage: &str, checks: &[CheckResult], t0: Instant) {
        let fails = checks.iter().filter(|c| c.status == CheckStatus::Fail).count();
        let warns = checks.iter().filter(|c| c.status == CheckStatus::Warn).count();
        self.report.stages.push(serde_json::json!({
            "stage": stage, "checks": checks.len(), "fail": fails, "warn": warns,
            "wall_s": (t0.elapsed().as_secs_f64() * 100.0).round() / 100.0,
            "placer": if stage == "placement" { Some(if self.args.placer.is_empty() { self.model.solver.placer.clone() } else { self.args.placer.clone() }) } else { None },
            "layers": if stage == "routing" { Some(self.model.board.layers.len()) } else { None },
        }));
    }
}

/// Per-run score: the numbers an agent ranks passing runs by, and the
/// numbers that say how far a failing one got. All from design.json.
fn score(design: &Design, model: &ConstraintModel) -> serde_json::Value {
    let mut out = serde_json::Map::new();
    if let Some(pl) = &design.placement {
        let outline_area = polygon_area(&pl.outline);
        let mut used: i128 = 0;
        for fp in &pl.footprints {
            if let Some(part) = model.part(&fp.id) {
                if let Some((x0, y0, x1, y1)) = eda_model::footprint::placed_courtyard(model, part, fp) {
                    used += (x1 - x0).area(y1 - y0);
                }
            }
        }
        out.insert("parts".into(), pl.footprints.len().into());
        if outline_area > 0 {
            out.insert("board_use".into(), serde_json::json!((used as f64 / outline_area as f64 * 1000.0).round() / 1000.0));
        }
        if let Some(h) = hpwl(design, model) {
            out.insert("hpwl_nm".into(), h.into());
        }
    }
    if let Some(r) = &design.routing {
        let mut len_by_net: std::collections::BTreeMap<&str, Nm> = Default::default();
        let mut layers: std::collections::BTreeSet<&str> = Default::default();
        for t in &r.tracks {
            layers.insert(&t.layer);
            let l: Nm = t.pts.windows(2).map(|w| (w[1].x - w[0].x).abs() + (w[1].y - w[0].y).abs()).sum();
            *len_by_net.entry(&t.net).or_default() += l;
        }
        let total: Nm = len_by_net.values().copied().sum();
        out.insert("tracks".into(), r.tracks.len().into());
        out.insert("vias".into(), r.vias.len().into());
        out.insert("layers_used".into(), layers.len().into());
        out.insert("track_len_nm".into(), total.into());
        out.insert("routed_nets".into(), len_by_net.len().into());
        // Detour: routed length over the net's own half-perimeter bbox of
        // footprint centres. 1.0 is a straight run; big values are the
        // nets an agent should look at first.
        if let Some(pl) = &design.placement {
            let at: std::collections::HashMap<&str, Point> = pl.footprints.iter().map(|f| (f.id.as_str(), f.at)).collect();
            let mut detours: Vec<(f64, &str)> = Vec::new();
            for net in &model.nets {
                let Some(&len) = len_by_net.get(net.name.as_str()) else { continue };
                let (mut x0, mut y0, mut x1, mut y1) = (Nm::MAX, Nm::MAX, Nm::MIN, Nm::MIN);
                for pin in &net.pins {
                    let refdes = pin.split('.').next().unwrap_or("");
                    if let Some(p) = at.get(refdes) {
                        x0 = x0.min(p.x); y0 = y0.min(p.y); x1 = x1.max(p.x); y1 = y1.max(p.y);
                    }
                }
                if x0 == Nm::MAX { continue }
                let hp = ((x1 - x0) + (y1 - y0)).max(mm(2.0));
                detours.push((len.ratio(hp), net.name.as_str()));
            }
            detours.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap());
            if !detours.is_empty() {
                let mean = detours.iter().map(|d| d.0).sum::<f64>() / detours.len() as f64;
                out.insert("detour_mean".into(), serde_json::json!((mean * 100.0).round() / 100.0));
                out.insert("detour_max".into(), serde_json::json!((detours[0].0 * 100.0).round() / 100.0));
                out.insert("worst_nets".into(), serde_json::json!(detours.iter().take(3).map(|d| serde_json::json!({"net": d.1, "detour": (d.0 * 100.0).round() / 100.0})).collect::<Vec<_>>()));
            }
        }
    }
    serde_json::Value::Object(out)
}

/// The polygon's area, nm^2 (the shoelace formula).
fn polygon_area(pts: &[Point]) -> i128 {
    if pts.len() < 3 { return 0 }
    let mut a: i128 = 0;
    for i in 0..pts.len() {
        let (p, q) = (pts[i], pts[(i + 1) % pts.len()]);
        a += p.x.area(q.y) - q.x.area(p.y);
    }
    a.abs() / 2
}

/// result.json: one machine-readable verdict per run. Written on every
/// exit path so a failed run is as readable as a passed one.
fn write_result(cx: &Ctx, res: &Result<(), Vec<CheckResult>>) {
    // Only commands that produce or judge a design candidate own
    // result.json; `judge`/`export`/`check` are read-only passes that
    // must not clobber the verdict of the run they inspect.
    if matches!(cx.args.cmd.as_str(), "judge" | "export" | "check" | "lint") {
        return;
    }
    let design = load_design(&cx.args.out.join("design.json")).ok();
    let failures: Vec<&CheckResult> = res.as_ref().err().map(|f| f.iter().collect()).unwrap_or_default();
    let v = serde_json::json!({
        "run_id": cx.log.run_id,
        "intent": cx.args.intent.display().to_string(),
        "seed": cx.args.seed,
        "cmd": cx.args.cmd,
        "engine_version": env!("CARGO_PKG_VERSION"),
        "status": if res.is_ok() { "pass" } else { "fail" },
        "wall_s": cx.report.started.map(|t| (t.elapsed().as_secs_f64() * 100.0).round() / 100.0),
        "stages": cx.report.stages,
        "strategy": cx.report.strategy,
        "score": design.as_ref().map(|d| score(d, &cx.model)),
        "failures": failures,
    });
    let _ = write(&cx.args.out.join("result.json"), serde_json::to_string_pretty(&v).unwrap_or_default().as_bytes());
}

fn stage_schematic(cx: &mut Ctx) -> Result<Design, Vec<CheckResult>> {
    let t0 = Instant::now();
    let opts = EngineOptions { seed: cx.args.seed, intent_hash: cx.ihash.clone(), ..Default::default() };
    let design = derive_schematic(&cx.model, &opts)?;
    // The generator's own readability/tidiness checks (grid, overlap, wire
    // length, ...), `eda-lint`'s. Electrical rules are KiCad's: `eda board
    // erc` runs kicad-cli's ERC on the exported schematic.
    let checks = eda_lint::check_schematic(&design, &cx.model);
    cx.log.candidate(Stage::Schematic, 0, cx.args.seed, &design, Tier::Geometry, &checks, serde_json::Value::Null).ok();
    // Always persist the candidate: a failed one is what review reads.
    save_design(&cx.args.out, &design)?;
    let ok = print_checks("schematic gates", &checks);
    cx.record("schematic", &checks, t0);
    write_schematic_svg(cx, &design)?;
    if !ok {
        return Err(checks.into_iter().filter(|c| c.status == CheckStatus::Fail).collect());
    }
    Ok(design)
}

/// `<out>/schematic.svg`: the schematic as KiCad plots it, `kicad-cli sch export svg` on the derived `.kicad_sch` (its files in `<out>/.kicad`,
/// named after the intent like `export`'s). The root sheet is `schematic.svg`; a hierarchy's further sheets are `schematic_<n>.svg`, n = 2, 3, ...
/// in KiCad's page order. Without kicad-cli the picture is not drawn and the stage says why (a picture is not a gate, so the stage goes on);
/// `EDA_RUST_PICTURES=1` draws the INACTIVE `eda-render` sheet instead.
fn write_schematic_svg(cx: &Ctx, design: &Design) -> Result<(), Vec<CheckResult>> {
    let out = &cx.args.out;
    let page_file = |i: usize| if i == 0 { out.join("schematic.svg") } else { out.join(format!("schematic_{}.svg", i + 1)) };
    // A picture an earlier run left must not pass for this one's.
    let mut i = 0;
    while page_file(i).exists() {
        let _ = std::fs::remove_file(page_file(i));
        i += 1;
    }
    if eda::rust_pictures() {
        let svg = render_schematic(design, &cx.model)?;
        return write(&page_file(0), svg.as_bytes());
    }
    let title = cx.args.intent.file_stem().and_then(|s| s.to_str()).unwrap_or("design");
    let work = out.join(".kicad");
    match eda_kicad_engine::schematic_plot(design, &cx.model, &work, &work.join("schematic-svg"), title, eda_kicad_engine::PictureFormat::Svg) {
        Ok(pages) => {
            for (i, page) in pages.iter().enumerate() {
                std::fs::copy(page, page_file(i)).map_err(|e| vec![CheckResult::fail("io", page_file(i).display().to_string(), e.to_string())])?;
            }
            Ok(())
        }
        Err(e) if e.iter().any(|c| c.check == "kicad_cli_missing") => {
            println!("schematic.svg not written: {}", e.iter().filter_map(|c| c.hint.as_deref()).collect::<Vec<_>>().join("; "));
            Ok(())
        }
        Err(e) => Err(e),
    }
}

/// Give the constructive placer an outline to build into.
///
/// The annealer gets one from `fit_outline` as part of its own run; the
/// command-driven placer needs it up front, because every command is
/// resolved against the board's extent. A design that already carries a
/// placement keeps its outline.
fn seed_outline(design: &Design, model: &ConstraintModel) -> Result<Design, Vec<CheckResult>> {
    if design.placement.as_ref().is_some_and(|p| p.outline.len() >= 3) {
        return Ok(design.clone());
    }
    let mut d = design.clone();
    // Size the board for the parts before placing, in both directions.
    //
    // A declared outline states the shape and origin; it is not
    // necessarily the right size. Placing into one that is too large
    // spreads connectors to all four edges, after which nothing can be
    // trimmed -- L2 stayed at its declared 80x55 where the annealer
    // reached 65x45, and both failed placement_board_use for being
    // mostly empty. One too small leaves the placer nowhere to work.
    //
    // The target is just past the gate's floor rather than the full
    // utilisation: board_use fails below fit_target * 0.5, and a
    // constructive placer packs less tightly than an annealer, so
    // fitting to the full target leaves its hub part with no room.
    let want_density = model.solver.fit_board_utilization.max(0.25)
        * eda_gates::pcb::BOARD_USE_MIN_DENSITY_FRACTION
        * 1.3;
    let outline = match model.board.outline.clone() {
        Some(o) if o.len() >= 3 => {
            eda_model::board::sized_for_parts(model, &o, want_density).unwrap_or(o)
        }
        // No declared outline: a square, sized the same way. This used to
        // ask fit_outline, which only shrinks an outline that exists --
        // given none it returned none, and every intent without an outline
        // failed here from the day this placer became the default.
        _ => eda_model::board::square_for_parts(model, want_density).ok_or_else(|| {
            vec![CheckResult::fail("build_precondition", "board.outline", "no board outline in the intent, and no part resolves to a footprint to size one from")]
        })?,
    };
    d.placement = Some(eda_model::ir::PlacementSection { outline, footprints: Vec::new(), modules: Vec::new() });
    Ok(d)
}

fn stage_place(cx: &mut Ctx, design: &Design, seed: u64, board_floor: f64) -> Result<Design, Vec<CheckResult>> {
    let t0 = Instant::now();
    // The intent's `solver` block sets the placer and its tuning; an
    // explicit --placer on the command line overrides the choice only.
    let sv = &cx.model.solver;
    let placer = if cx.args.placer.is_empty() { sv.placer.clone() } else { cx.args.placer.clone() };
    let placed = match placer.as_str() {
        "cypress" => {
            // No fallback: Cypress needs a board extent from the intent.
            if design.placement.is_none() && cx.model.board.outline.is_none() {
                return Err(vec![CheckResult::fail("cypress_precondition", "board.outline", "Cypress needs `board.outline` in the intent (or an existing placement); no auto-sizing")]);
            }
            let mut o = eda::CypressOptions::default();
            o.proximity_weight = sv.cypress_proximity_weight;
            o.fit_board_utilization = sv.fit_board_utilization;
            eda::Cypress(o).place(design, &cx.model, seed)?
        }
        "anneal" => place(
            design,
            &cx.model,
            &PlaceOptions {
                seed,
                spacing: sv.place_spacing_nm,
                moves_per_part: sv.place_moves_per_part,
                snap: sv.place_snap_nm,
                fit_floor: board_floor,
                ..Default::default()
            },
        )?,
        // Constructive placement: parts go down one at a time, each
        // beside one already placed, with the gates run after every
        // step. `build` chooses by gate outcome; `ai` asks the
        // evaluation model which neighbour and side, knowing what the
        // circuit is. They share all their geometry, so a difference
        // between them is a difference in judgement and nothing else.
        "build" | "flash" => {
            let seeded = seed_outline(design, &cx.model)?;
            let mut greedy = eda_ops::build::Greedy;
            let mut flash = eda_ops::flash::Flash::new();
            let chooser: &mut dyn eda_ops::build::Chooser = match placer.as_str() {
                "flash" => &mut flash,
                _ => &mut greedy,
            };
            let (d, report) = eda_ops::build::build(seeded, &cx.model, sv.place_snap_nm, sv.place_spacing_nm, chooser)?;
            eprintln!(
                "place {}: {} of {} parts in {} steps, {} rip(s), {} gate failure(s)",
                report.chooser, report.placed, report.total, report.steps, report.ripped, report.failures
            );
            if placer == "flash" {
                eprintln!("place flash: {} part(s) scored in {} request(s)", flash.scored, flash.requests);
            }
            d
        }
        other => return Err(vec![CheckResult::fail("cli", other, "unknown placer (anneal|cypress|build|flash)")]),
    };
    save_design(&cx.args.out, &placed)?;
    let mut checks = check_placement(&placed, &cx.model);
    checks.extend(eda::preflight(&placed, &cx.model, &cx.model.board));
    // Courtyard overlap and pad-to-edge clearance are KiCad's: one kicad-cli run.
    checks.extend(eda_gates::kicad::check_placement(&placed, &cx.model));
    let metrics = serde_json::json!({
        "hpwl_nm": hpwl(&placed, &cx.model),
        "features": placement_features(&placed, &cx.model),
    });
    cx.log.candidate(Stage::Placement, 0, seed, &placed, Tier::Geometry, &checks, metrics).ok();
    cx.record("placement", &checks, t0);
    if !print_checks("placement gates", &checks) {
        return Err(checks.into_iter().filter(|c| c.status == CheckStatus::Fail).collect());
    }
    Ok(placed)
}

/// Whether another placement seed could plausibly clear these failures.
///
/// A near miss on a distance rule, a stub crossing or a compactness
/// complaint is a *different arrangement* problem, and a different seed is
/// a different arrangement. A part that will not fit, connectors that
/// overflow the edges, or Cypress refusing to run are not: those need a
/// different rung of the ladder, and re-seeding only burns placements.
///
/// The "far miss" test reads the suggestion the proximity gate already
/// writes into its detail. Those hints existed and nothing acted on them.
fn reseed_may_help(fails: &[CheckResult]) -> bool {
    const STRUCTURAL: &[&str] = &[
        "cypress_precondition", "cypress_unavailable", "cypress_io", "cypress_failed", "cypress_diverged",
        "edge_connectors_overflow", "placement_outline", "placement_present", "placement_within_outline", "cli",
    ];
    !fails.iter().any(|c| {
        STRUCTURAL.contains(&c.check.as_str())
            || c.detail
                .as_ref()
                .and_then(|d| d.get("suggest"))
                .and_then(|v| v.as_str())
                .is_some_and(|s| s.starts_with("far miss"))
    })
}

/// Failures no amount of retrying can fix.
///
/// The placement loop has two recovery moves: a new seed, and a bigger
/// board. Both are useless against a part that has no land pattern -- no
/// seed conjures geometry and no amount of space helps -- yet
/// `place_precondition` used to fall through to both, so an impossible
/// board burned three full placement attempts before reporting the thing
/// it knew on the first. On one board that is a slow failure; across a
/// fleet it is three times the work spent proving the same impossibility.
///
/// These are failures about the *input*, not the search. The right
/// response is to stop and say so.
fn hopeless(fails: &[CheckResult]) -> bool {
    const HOPELESS: &[&str] = &[
        // No footprint geometry: the part is not physically realisable.
        "place_precondition",
        // The intent itself is wrong; every stage would fail the same way.
        "board_rules", "footprint", "source_pin_has_no_pad", "source_footprint_body_mismatch",
        // The tool is missing, not the answer.
        "cypress_unavailable",
    ];
    fails.iter().any(|c| HOPELESS.contains(&c.check.as_str()))
}

/// Placement as its own feedback loop, inside one rung of the ladder.
///
/// Placement is the cheap stage to repeat and the one whose failures are
/// most often a near miss: on L4 the annealer misses a proximity rule by
/// 1.5 mm on seed 0 and clears every gate on seed 2. Escalating to the
/// next rung throws the rung away and re-places anyway under coarser
/// settings, so try a few seeds here first and only escalate when the
/// failure says another arrangement will not help.
fn stage_place_looping(cx: &mut Ctx, schematic: &Design) -> Result<Design, Vec<CheckResult>> {
    // `build` takes no seed and no board floor (seed_outline sizes from
    // the parts), so a second attempt is the first one again: three
    // identical boards and three identical failures, reported as if
    // something different had been tried.
    let placer = if cx.args.placer.is_empty() { &cx.model.solver.placer } else { &cx.args.placer };
    let attempts = if placer == "build" { 1 } else { cx.model.solver.place_attempts.max(1) };
    let mut last: Vec<CheckResult> = Vec::new();
    // Lower bound on the fitted board as a fraction of the intent outline.
    // Starts unbounded (shrink as far as the utilisation target wants) and
    // ratchets up when the parts turn out not to fit.
    let mut board_floor = 0.0f64;
    for k in 0..attempts {
        // Spread the derived seeds far apart so attempt 1 is not attempt 0
        // with one part nudged; still a pure function of --seed.
        let seed = cx.args.seed.wrapping_add(k as u64 * 1_000_003);
        if k > 0 {
            let why: Vec<&str> = last.iter().map(|c| c.check.as_str()).collect();
            let grew = if board_floor > 0.0 { format!(", board >= {:.0}% of the intent outline", board_floor * 100.0) } else { String::new() };
            let line = format!("placement attempt {} of {attempts}, seed {seed}{grew} (previous: {})", k + 1, why.join(", "));
            println!("{line}");
            cx.log.note(line).ok();
        }
        match stage_place(cx, schematic, seed, board_floor) {
            Ok(d) => return Ok(d),
            Err(f) => {
                if hopeless(&f) {
                    return Err(f);
                }
                if !reseed_may_help(&f) {
                    // A board fitted too tightly reads as structural -- the
                    // parts genuinely do not fit what we shrank it to. Grow
                    // it and try again rather than escalating the ladder,
                    // which would only re-place under coarser rules.
                    if board_floor < 1.0 {
                        board_floor = (board_floor + 0.25).min(1.0);
                        last = f;
                        continue;
                    }
                    return Err(f);
                }
                last = f;
            }
        }
    }
    Err(last)
}

/// Bounding box of the intent's declared outline. The floorplan stage
/// needs a board before any placement exists, so an intent with no outline
/// has nothing to plan on and says so rather than inventing one.
fn board_bb(model: &eda_model::ConstraintModel) -> (eda_model::ir::Nm, eda_model::ir::Nm, eda_model::ir::Nm, eda_model::ir::Nm) {
    match model.board.outline.as_ref().filter(|o| !o.is_empty()) {
        Some(o) => {
            let (xs, ys): (Vec<_>, Vec<_>) = o.iter().map(|p| (p.x, p.y)).unzip();
            (*xs.iter().min().unwrap(), *ys.iter().min().unwrap(), *xs.iter().max().unwrap(), *ys.iter().max().unwrap())
        }
        None => (Nm::ZERO, Nm::ZERO, Nm::ZERO, Nm::ZERO),
    }
}

/// One rung of the solver's ladder: a board-rule variant plus a placer.
#[derive(Clone, Debug)]
struct Strategy {
    name: String,
    placer: String,
    board: eda_model::BoardRules,
}

/// Cheapest-first ladder inside the intent's allowances: as written, then
/// the other permitted placer, then tighter track/clearance (free at the
/// fab if the user allowed them), then more layers (not free), then both.
fn strategies(model: &ConstraintModel, base_placer: &str) -> Vec<Strategy> {
    let a = &model.allow;
    let base = model.board.clone();
    let mut placers: Vec<String> = vec![base_placer.to_string()];
    for p in &a.placers {
        if !placers.contains(p) {
            placers.push(p.clone());
        }
    }
    let mut rule_variants: Vec<(String, eda_model::BoardRules)> = vec![("as written".into(), base.clone())];
    let tight = {
        let mut b = base.clone();
        let mut changed = false;
        if let Some(t) = a.min_track {
            if t < b.track_width { b.track_width = t; changed = true; }
        }
        if let Some(c) = a.min_clearance {
            if c < b.clearance { b.clearance = c; changed = true; }
        }
        changed.then_some(b)
    };
    if let Some(b) = &tight {
        rule_variants.push((format!("track {} / clearance {}", b.track_width, b.clearance), b.clone()));
    }
    if let Some(ml) = a.max_layers {
        if ml >= 4 && base.layers.len() < 4 {
            let four = vec!["F.Cu".to_string(), "In1.Cu".into(), "In2.Cu".into(), "B.Cu".into()];
            let mut b = base.clone();
            b.layers = four.clone();
            rule_variants.push(("4 layers".into(), b));
            if let Some(t) = &tight {
                let mut b = t.clone();
                b.layers = four;
                rule_variants.push((format!("4 layers, track {} / clearance {}", b.track_width, b.clearance), b));
            }
        }
    }
    let mut out = Vec::new();
    for (rname, board) in rule_variants {
        for p in &placers {
            out.push(Strategy { name: format!("{rname}, placer {p}"), placer: p.clone(), board: board.clone() });
        }
    }
    out
}

/// Walk the ladder: place + route under each strategy until one passes
/// every gate. No fallback inside a rung — each is a full hard-gated run.
/// Every attempt is logged; none passing is a hard fail with the table.
fn stage_solve(cx: &mut Ctx, schematic: &Design) -> Result<Design, Vec<CheckResult>> {
    let base = if cx.args.placer.is_empty() { cx.model.solver.placer.clone() } else { cx.args.placer.clone() };
    let ladder = strategies(&cx.model, &base);
    let base_board = cx.model.board.clone();
    let base_placer = cx.args.placer.clone();
    let mut table: Vec<String> = Vec::new();
    let mut last_fails: Vec<CheckResult> = Vec::new();
    for (i, st) in ladder.iter().enumerate() {
        cx.model.board = st.board.clone();
        cx.args.placer = st.placer.clone();
        println!("== strategy {i}: {}", st.name);
        cx.log.note(format!("strategy {i} start: {}", st.name)).ok();
        let t = std::time::Instant::now();
        let result = stage_place_looping(cx, schematic).and_then(|d| stage_route(cx, &d));
        match result {
            Ok(d) => {
                let line = format!("strategy {i}: {} -> PASS in {:.1}s", st.name, t.elapsed().as_secs_f64());
                cx.report.strategy = Some(serde_json::json!({ "index": i, "name": st.name, "tried": i + 1, "layers": st.board.layers.len(), "placer": st.placer }));
                println!("{line}");
                cx.log.note(line.clone()).ok();
                table.push(line);
                write(&cx.args.out.join("strategy.txt"), table.join("
").as_bytes())?;
                return Ok(d);
            }
            Err(fails) => {
                let why: Vec<String> = fails.iter().take(3).map(|c| format!("{}@{}", c.check, c.location.as_deref().unwrap_or("-"))).collect();
                let line = format!("strategy {i}: {} -> FAIL ({} fails: {}) in {:.1}s", st.name, fails.len(), why.join(", "), t.elapsed().as_secs_f64());
                println!("{line}");
                // Router failures come back from route_partial without
                // passing print_checks; show them (and their suggestion)
                // so the log carries the same facts as result.json.
                print_checks(&format!("strategy {i} failures"), &fails);
                cx.log.note(line.clone()).ok();
                table.push(line);
                last_fails = fails;
            }
        }
    }
    cx.report.strategy = Some(serde_json::json!({ "index": null, "tried": ladder.len() }));
    cx.model.board = base_board;
    cx.args.placer = base_placer;
    write(&cx.args.out.join("strategy.txt"), table.join("
").as_bytes())?;
    // The last rung's failures keep their detail: that is what the agent
    // acts on. The solve summary goes first so the headline stays clear.
    let mut out = vec![CheckResult::fail("solve", "design", format!("no strategy inside the allowances passed every gate ({} tried; see strategy.txt)", ladder.len()))];
    out.extend(last_fails);
    Err(out)
}

fn stage_route(cx: &mut Ctx, design: &Design) -> Result<Design, Vec<CheckResult>> {
    let t0 = Instant::now();
    let routed = match eda::route_checked(design, &cx.model, &cx.model.board, cx.args.seed) {
        (Some(d), fails) if fails.is_empty() => d,
        (partial, fails) => {
            // Persist the partial result for review, then fail the stage.
            if let Some(d) = partial {
                save_design(&cx.args.out, &d)?;
                export(cx, &d).ok();
            }
            cx.record("routing", &fails, t0);
            return Err(fails);
        }
    };
    // Always persist the candidate: a gate-failed one is what review reads.
    save_design(&cx.args.out, &routed)?;
    let mut checks = check_routing(&routed, &cx.model);
    // Copper-to-edge clearance is KiCad's: one kicad-cli run.
    checks.extend(eda_gates::kicad::check_routing(&routed, &cx.model));
    let r = routed.routing.as_ref().unwrap();
    let metrics = serde_json::json!({ "tracks": r.tracks.len(), "vias": r.vias.len() });
    cx.log.candidate(Stage::Routing, 0, cx.args.seed, &routed, Tier::Geometry, &checks, metrics).ok();
    cx.record("routing", &checks, t0);
    if !print_checks("routing gates", &checks) {
        return Err(checks.into_iter().filter(|c| c.status == CheckStatus::Fail).collect());
    }
    Ok(routed)
}

/// Bookshelf integer unit used for Cypress export/import (100 µm).
const BOOKSHELF_UNIT_NM: Nm = Nm::new(100_000);

/// A placement's shape, as numbers, for every candidate we log.
///
/// The run log already records which gates passed, which is a row of
/// booleans -- and a board that *barely* passes placement is exactly the
/// one that fails routing, so the booleans throw away the signal worth
/// having. These are the continuous quantities behind them.
///
/// Deliberately computed from the finished `Design` and never from the
/// annealer's internals: a feature only the annealer can produce is
/// useless for judging a Cypress placement, and a predictor that cannot
/// compare the two placers is not worth training.
///
/// Nothing consumes these yet. They are here so that every run a fleet
/// does accumulates (features -> outcome) rows for free; the model comes
/// after there is data, not before.
fn placement_features(design: &Design, model: &ConstraintModel) -> serde_json::Value {
    let Some(pl) = design.placement.as_ref() else { return serde_json::Value::Null };
    let (xs, ys): (Vec<_>, Vec<_>) = pl.outline.iter().map(|p| (p.x, p.y)).unzip();
    let (bx0, bx1) = (xs.iter().min().copied().unwrap_or(Nm::ZERO), xs.iter().max().copied().unwrap_or(Nm::ZERO));
    let (by0, by1) = (ys.iter().min().copied().unwrap_or(Nm::ZERO), ys.iter().max().copied().unwrap_or(Nm::ZERO));
    let board_area = (bx1 - bx0).mm() * (by1 - by0).mm(); // mm^2

    let mut court_area = 0.0f64;
    let mut pads = 0usize;
    let mut worst_edge_gap = Nm::ZERO;
    let mut rects: Vec<(String, (Nm, Nm, Nm, Nm))> = Vec::new();
    for fp in &pl.footprints {
        let Some(part) = model.part(&fp.id) else { continue };
        pads += part.pins.len();
        if let Some(r) = eda_model::footprint::placed_courtyard(model, part, fp) {
            court_area += (r.2 - r.0).mm() * (r.3 - r.1).mm();
            rects.push((fp.id.clone(), r));
            if eda_model::footprint::is_edge_connector(part) {
                worst_edge_gap = worst_edge_gap.max(eda_model::footprint::edge_connector_gap(r, (bx0, by0, bx1, by1)));
            }
        }
    }

    // Tightest courtyard gap on the board: how much room legalisation had
    // left over, which is the thing that decides whether the router can
    // get a track between two parts at all.
    let mut min_gap = Nm::MAX;
    for a in 0..rects.len() {
        for b in a + 1..rects.len() {
            let (ra, rb) = (rects[a].1, rects[b].1);
            let dx = (rb.0 - ra.2).max(ra.0 - rb.2).max(Nm::ZERO);
            let dy = (rb.1 - ra.3).max(ra.1 - rb.3).max(Nm::ZERO);
            min_gap = min_gap.min(dx.max(dy));
        }
    }

    // Worst per-net stretch against its packed bound -- the same quantity
    // `placement_net_compactness` thresholds at 1.6x, kept as the ratio.
    let mut worst_compact = 0.0f64;
    for net in &model.nets {
        let mut refs: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
        for pin in &net.pins {
            if let Some((r, _)) = pin.split_once('.') {
                refs.insert(r);
            }
        }
        if refs.len() < 2 || refs.len() > 6 {
            continue;
        }
        let mut area = 0.0f64;
        let (mut nx0, mut ny0, mut nx1, mut ny1) = (Nm::MAX, Nm::MAX, Nm::MIN, Nm::MIN);
        let mut ok = true;
        for r in &refs {
            match rects.iter().find(|(id, _)| id == r) {
                Some((_, c)) => {
                    area += (c.2 - c.0).as_f64() * (c.3 - c.1).as_f64();
                    nx0 = nx0.min(c.0); ny0 = ny0.min(c.1); nx1 = nx1.max(c.2); ny1 = ny1.max(c.3);
                }
                None => { ok = false; break; }
            }
        }
        if !ok || area <= 0.0 {
            continue;
        }
        let bound = (2.0 * area.sqrt()).max(6_000_000.0);
        let span = ((nx1 - nx0) + (ny1 - ny0)).as_f64();
        worst_compact = worst_compact.max(span / bound);
    }

    serde_json::json!({
        "parts": pl.footprints.len(),
        "nets": model.nets.len(),
        "pads": pads,
        "board_mm2": (board_area * 100.0).round() / 100.0,
        "courtyard_fill": if board_area > 0.0 { (court_area / board_area * 1000.0).round() / 1000.0 } else { 0.0 },
        "pad_density_per_mm2": if board_area > 0.0 { (pads as f64 / board_area * 1000.0).round() / 1000.0 } else { 0.0 },
        "min_courtyard_gap_nm": if min_gap == Nm::MAX { serde_json::Value::Null } else { min_gap.into() },
        "worst_compact_ratio": (worst_compact * 1000.0).round() / 1000.0,
        "worst_edge_gap_nm": worst_edge_gap,
    })
}

fn export(cx: &Ctx, design: &Design) -> Result<(), Vec<CheckResult>> {
    if design.schematic.is_some() {
        let title = cx.args.intent.file_stem().and_then(|s| s.to_str()).unwrap_or("design");
        let date = eda::now_rfc3339();
        let sch = export_kicad_sch(design, &cx.model, &ExportMeta { date: &date[..10], title })?;
        write(&cx.args.out.join(format!("{title}.kicad_sch")), sch.as_bytes())?;
    }
    if design.placement.is_some() {
        let title = cx.args.intent.file_stem().and_then(|s| s.to_str()).unwrap_or("design");
        let date = eda::now_rfc3339();
        let pcb = export_kicad_pcb(design, &cx.model, &ExportMeta { date: &date[..10], title })?;
        write(&cx.args.out.join(format!("{title}.kicad_pcb")), pcb.as_bytes())?;
        // Without a sibling project file, `kicad-cli pcb drc` has no
        // project to load and checks the board against its own hard-coded
        // design-rule floors instead of this board's own -- see
        // `export_kicad_pro`.
        write(&cx.args.out.join(format!("{title}.kicad_pro")), eda::export_kicad_pro(&cx.model).as_bytes())?;
    }
    if design.placement.is_some() {
        let title = cx.args.intent.file_stem().and_then(|s| s.to_str()).unwrap_or("design");
        let bs = eda::to_bookshelf(design, &cx.model, title, BOOKSHELF_UNIT_NM)?;
        for (name, content) in bs.files(title) {
            write(&cx.args.out.join("bookshelf").join(name), content.as_bytes())?;
        }
    }
    let cj = to_circuit_json(design, &cx.model)?;
    write(&cx.args.out.join("circuit.json"), serde_json::to_string_pretty(&cj).unwrap_or_default().as_bytes())?;
    if cx.args.fab {
        export_fab(cx, design)?;
    }
    Ok(())
}

/// Write the files a board house reads, into `<out>/fab/`, all by kicad-cli
/// from the `.kicad_pcb`/`.kicad_sch` `export` just wrote: Gerbers, drill,
/// position file and BOM (JLCPCB's column layout).
///
/// Gated first, and the gate fails rather than warns: a package missing a
/// part number is not a good order with a note on it, it is an order the
/// assembler cannot fill. Getting that back from the factory costs days;
/// getting it back from here costs nothing.
fn export_fab(cx: &Ctx, design: &Design) -> Result<(), Vec<CheckResult>> {
    let checks = eda_lint::fab::check(design, &cx.model);
    if !print_checks("fab gates", &checks) {
        return Err(checks.into_iter().filter(|c| c.status == CheckStatus::Fail).collect());
    }
    let title = cx.args.intent.file_stem().and_then(|s| s.to_str()).unwrap_or("design");
    let dir = cx.args.out.join("fab");

    // The copper shipped is the copper the DRC gates checked. Missing
    // kicad-cli is a hard failure: silently shipping a BOM and calling it a
    // fab package is exactly the half-done output that gets discovered at
    // the factory.
    let pcb = cx.args.out.join(format!("{title}.kicad_pcb"));
    if !pcb.exists() {
        return Err(vec![CheckResult::fail("fab_no_board", title, "no .kicad_pcb to plot: a fab package without copper is not a package")]);
    }
    let cli = eda_kicad_engine::find_cli().ok_or_else(|| {
        vec![CheckResult::fail(
            "fab_no_kicad_cli",
            "kicad-cli",
            "kicad-cli was not found, so the gerbers and drill file cannot be plotted. The BOM and positions alone are not a fabrication package; install KiCad or drop --fab.",
        )]
    })?;
    std::fs::create_dir_all(&dir).map_err(|e| vec![CheckResult::fail("io", dir.display().to_string(), e.to_string())])?;
    let sch = cx.args.out.join(format!("{title}.kicad_sch"));
    let gerber_layers = fab_api::default_gerber_layers(&cx.model.board.layers);
    let dir_out = format!("{}/", dir.display());
    let pos_out = dir.join(format!("{title}-positions.csv")).display().to_string();
    let bom_out = dir.join(format!("{title}-bom.csv")).display().to_string();
    let mut jobs: Vec<(&str, Vec<String>, std::path::PathBuf)> = vec![
        ("gerbers", [vec!["pcb".to_string(), "export".into(), "gerbers".into()], fab_api::gerber_args(&gerber_layers, &fab_api::plot_params_of(design)), vec!["-o".into(), dir_out.clone()]].concat(), pcb.clone()),
        ("drill", [vec!["pcb".to_string(), "export".into(), "drill".into()], fab_api::drill_args(false, false, false), vec!["-o".into(), dir_out]].concat(), pcb.clone()),
        ("positions", [vec!["pcb".to_string(), "export".into(), "pos".into()], fab_api::pos_args("csv", "both", true, false, false), vec!["--exclude-dnp".into(), "-o".into(), pos_out]].concat(), pcb.clone()),
    ];
    if sch.exists() {
        jobs.push(("bom", [vec!["sch".to_string(), "export".into(), "bom".into()], fab_api::bom_args(), vec!["-o".into(), bom_out]].concat(), sch));
    }
    for (what, args, input) in jobs {
        let out = eda_kicad_engine::cli_command(&cli, None)
            .args(&args)
            .arg(&input)
            .output()
            .map_err(|e| vec![CheckResult::fail("fab_plot", what, format!("could not run kicad-cli: {e}"))])?;
        if !out.status.success() {
            return Err(vec![CheckResult::fail(
                "fab_plot",
                what,
                format!("kicad-cli {} failed: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim()),
            )]);
        }
    }
    println!("fab package written to {}", dir.display());
    Ok(())
}

fn run(args: Args) -> Result<(), Vec<CheckResult>> {
    let model = load_model(&args)?;
    if args.cmd == "lint" {
        let checks = lint(&model);
        return if print_checks("lint", &checks) { Ok(()) } else { Err(checks) };
    }
    let ihash = intent_hash(&args.intent);
    let run_id = format!("{}-{}", &ihash[..8.min(ihash.len())], args.seed);
    let mut log = RunLog::open(&args.out.join("runs.jsonl"), run_id.clone())
        .map_err(|e| vec![CheckResult::fail("io", args.out.display().to_string(), e.to_string())])?;
    log.write(&Event::RunStarted {
        run_id,
        ts: eda::now_rfc3339(),
        intent_path: args.intent.display().to_string(),
        intent_hash: ihash.clone(),
        engine_version: env!("CARGO_PKG_VERSION").into(),
    })
    .ok();
    let mut cx = Ctx { args, model, log, ihash, report: Report { started: Some(Instant::now()), ..Default::default() } };

    let lint_checks = lint(&cx.model);
    if !print_checks("lint", &lint_checks) {
        write_result(&cx, &Err(lint_checks.clone()));
        return Err(lint_checks);
    }
    let res = run_cmd(&mut cx);
    write_result(&cx, &res);
    res
}

fn run_cmd(cx: &mut Ctx) -> Result<(), Vec<CheckResult>> {
    let prior = match &cx.args.design {
        Some(p) => Some(load_design(p)?),
        None => None,
    };
    let blank = || Design {
        schema: eda_model::ir::SCHEMA_VERSION,
        provenance: eda_model::ir::Provenance { engine_version: env!("CARGO_PKG_VERSION").into(), intent_hash: cx.ihash.clone(), seed: cx.args.seed, stage_hashes: vec![] },
        schematic: None, nets: None,
        placement: None,
        routing: None,
        drawings: None,
        footprint_library: None, sheet_contents: None, bus_aliases: vec![], symbol_library: None,
    };

    let design = match cx.args.cmd.as_str() {
        "schematic" => stage_schematic(cx)?,
        "place" => {
            let base = prior.unwrap_or_else(blank);
            stage_place_looping(cx, &base)?
        }
        "floorplan" => {
            let bb = board_bb(&cx.model);
            let fp = eda_model::floorplan::plan(&cx.model, bb, mm(0.5), cx.args.seed)
                .map_err(|e| vec![CheckResult::fail("floorplan", "arrange", e)])?;
            println!("{} modules, {} free parts, board {:.1} x {:.1} mm",
                fp.modules.len(), fp.free.len(), (bb.2 - bb.0).mm(), (bb.3 - bb.1).mm());
            for m in &fp.modules {
                println!("  {:<10} {:>5.1} x {:>5.1} mm at ({:>5.1}, {:>5.1})  {} parts: {}",
                    m.name, (m.rect.2 - m.rect.0).mm(), (m.rect.3 - m.rect.1).mm(),
                    m.rect.0.mm(), m.rect.1.mm(), m.refs.len(), m.refs.join(" "));
            }
            if !fp.free.is_empty() {
                println!("  free (no proximity rule ties them anywhere): {}", fp.free.join(" "));
            }
            return Ok(());
        }
        "route" => {
            let base = prior.ok_or_else(|| vec![CheckResult::fail("cli", "route", "route needs --design with a placement")])?;
            stage_route(cx, &base)?
        }
        "solve" => {
            let d = stage_schematic(cx)?;
            if cx.args.judge { run_judge(cx, &d, eda_judge::Stage::Schematic)?; }
            stage_solve(cx, &d)?
        }
        "pipeline" => {
            let d = stage_schematic(cx)?;
            if cx.args.judge { run_judge(cx, &d, eda_judge::Stage::Schematic)?; }
            // An intent that declares `allow:` is stating what the fab may
            // do -- four layers, a tighter track -- if the board as written
            // will not route. Running place+route straight through here
            // ignored all of it, so `pipeline` failed boards that `solve`
            // routed, and the difference was invisible: nothing said the
            // allowance had been skipped. The ladder is the same single
            // as-written run when no allowance widens it, so this changes
            // nothing for an intent that declares none.
            let ladder = strategies(&cx.model, &if cx.args.placer.is_empty() { cx.model.solver.placer.clone() } else { cx.args.placer.clone() });
            let d = if ladder.len() > 1 {
                stage_solve(cx, &d)?
            } else {
                let d = stage_place_looping(cx, &d)?;
                if cx.args.judge { run_judge(cx, &d, eda_judge::Stage::Placement)?; }
                stage_route(cx, &d)?
            };
            if cx.args.judge {
                // stage_solve judges nothing inside the ladder: a rung that
                // fails its gates is not a candidate worth an opinion. The
                // winner gets both passes here.
                if ladder.len() > 1 { run_judge(cx, &d, eda_judge::Stage::Placement)?; }
                run_judge(cx, &d, eda_judge::Stage::Routing)?;
            }
            d
        }
        "judge" => {
            let d = prior.ok_or_else(|| vec![CheckResult::fail("cli", "judge", "judge needs --design")])?;
            let mut fails = Vec::new();
            for (present, stage) in [(d.schematic.is_some(), eda_judge::Stage::Schematic), (d.placement.is_some(), eda_judge::Stage::Placement), (d.routing.is_some(), eda_judge::Stage::Routing)] {
                if present {
                    if let Err(f) = run_judge(cx, &d, stage) { fails.extend(f); }
                }
            }
            return if fails.is_empty() { Ok(()) } else { Err(fails) };
        }
        "export" => {
            let d = prior.ok_or_else(|| vec![CheckResult::fail("cli", "export", "export needs --design")])?;
            export(cx, &d)?;
            return Ok(());
        }
        "import-pl" => {
            let d = prior.ok_or_else(|| vec![CheckResult::fail("cli", "import-pl", "import-pl needs --design (for the outline)")])?;
            let pl_path = cx.args.pl.clone().ok_or_else(|| vec![CheckResult::fail("cli", "import-pl", "import-pl needs --pl")])?;
            let pl = std::fs::read_to_string(&pl_path).map_err(|e| vec![CheckResult::fail("io", pl_path.display().to_string(), e.to_string())])?;
            let placed = eda::from_bookshelf_pl(&pl, &d, &cx.model, BOOKSHELF_UNIT_NM)?;
            save_design(&cx.args.out, &placed)?;
            let mut checks = check_placement(&placed, &cx.model);
    checks.extend(eda::preflight(&placed, &cx.model, &cx.model.board));
            checks.extend(eda_gates::kicad::check_placement(&placed, &cx.model));
            let metrics = serde_json::json!({ "hpwl_nm": hpwl(&placed, &cx.model), "source": "bookshelf" });
            cx.log.candidate(Stage::Placement, 0, cx.args.seed, &placed, Tier::Geometry, &checks, metrics).ok();
            println!("hpwl_nm {}", hpwl(&placed, &cx.model).unwrap_or(Nm::new(-1)));
            if !print_checks("placement gates", &checks) {
                return Err(checks.into_iter().filter(|c| c.status == CheckStatus::Fail).collect());
            }
            placed
        }
        "check" => {
            let d = prior.ok_or_else(|| vec![CheckResult::fail("cli", "check", "check needs --design")])?;
            let mut ok = true;
            if d.schematic.is_some() {
                ok &= print_checks("schematic gates", &eda_lint::check_schematic(&d, &cx.model));
            }
            if d.placement.is_some() {
                ok &= print_checks("placement gates", &{ let mut c = check_placement(&d, &cx.model); c.extend(eda::preflight(&d, &cx.model, &cx.model.board)); c });
            }
            if d.routing.is_some() {
                ok &= print_checks("routing gates", &check_routing(&d, &cx.model));
            }
            if d.placement.is_some() {
                // KiCad's own gates (courtyard overlap, copper-to-edge
                // clearance): one kicad-cli run on the design as it is.
                ok &= print_checks("kicad gates", &eda_gates::kicad::check(&d, &cx.model));
            }
            if cx.args.drc {
                ok &= print_drc(&d, &cx.model, &cx.args.out.join(".kicad"))?;
            }
            return if ok { Ok(()) } else { Err(vec![CheckResult::fail("check", "design", "gate failures above")]) };
        }
        other => return Err(vec![CheckResult::fail("cli", other, "unknown command")]),
    };
    save_design(&cx.args.out, &design)?;
    export(cx, &design)?;
    println!("wrote {}", cx.args.out.join("design.json").display());
    Ok(())
}

/// VLM judge on a gate-clean candidate: verdict → CheckResults, logged at
/// Tier::Critic. Fails the run on judge_unavailable or judge fails.
fn run_judge(cx: &mut Ctx, d: &Design, stage: eda_judge::Stage) -> Result<(), Vec<CheckResult>> {
    let opts = eda_judge::JudgeOptions::default();
    let title = cx.args.intent.file_stem().and_then(|s| s.to_str()).unwrap_or("design");
    let (verdict, checks) = eda_judge::judge_stage(stage, d, &cx.model, &cx.args.out, title, &opts)?;
    let log_stage = match stage { eda_judge::Stage::Schematic => Stage::Schematic, eda_judge::Stage::Placement => Stage::Placement, eda_judge::Stage::Routing => Stage::Routing };
    let metrics = serde_json::json!({ "judge_score": verdict.score, "rubric_version": verdict.rubric_version, "judge_model": verdict.model, "summary": verdict.summary });
    cx.log.candidate(log_stage, 0, cx.args.seed, d, Tier::Critic, &checks, metrics).ok();
    let label = format!("{} judge ({} {:.1}/10)", stage.name(), verdict.model, verdict.score);
    if !print_checks(&label, &checks) {
        return Err(checks.into_iter().filter(|c| c.status == CheckStatus::Fail).collect());
    }
    Ok(())
}

fn main() -> ExitCode {
    // File > Import > Specctra Session (`Cmd::Specctra`) by KiCad's own `ImportSpecctraSession` where this kicad-cli has `api-server`.
    eda_ops::set_session_importer(specctra_api::kicad_session_importer);
    let code = run_main();
    // The kicad-cli api-server this run started, if any (`eda_kicad_engine::api`): stopped now rather than when the pipe to it closes with this process.
    eda_kicad_engine::api::shutdown();
    code
}

fn run_main() -> ExitCode {
    // `eda board ...` is its own surface: a board held in a directory
    // and advanced one command at a time, rather than a pipeline stage.
    // It is dispatched before the usual argument parsing because its
    // verbs and flags are its own.
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.first().map(String::as_str) == Some("import-kicad") {
        return match import_kicad::run(&argv[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(fails) => {
                for f in &fails {
                    eprintln!("FAIL {} @ {}: {}", f.check, f.location.as_deref().unwrap_or("-"), f.hint.as_deref().unwrap_or(""));
                }
                ExitCode::FAILURE
            }
        };
    }
    if argv.first().map(String::as_str) == Some("fab") {
        return match fab_cmd::run(&argv[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(fails) => {
                for f in &fails {
                    eprintln!("FAIL {} @ {}: {}", f.check, f.location.as_deref().unwrap_or("-"), f.hint.as_deref().unwrap_or(""));
                }
                ExitCode::FAILURE
            }
        };
    }
    // `eda workspace list|new|open`: the projects of a workspace folder (`crate::workspace`), the CLI face of File > New / Open Project...
    if argv.first().map(String::as_str) == Some("workspace") {
        return match workspace::run(&argv[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(fails) => {
                for f in &fails {
                    eprintln!("FAIL {} @ {}: {}", f.check, f.location.as_deref().unwrap_or("-"), f.hint.as_deref().unwrap_or(""));
                }
                ExitCode::FAILURE
            }
        };
    }
    // `eda parts ...`: the parts cache (`crate::parts`), its own surface like `fab`
    if argv.first().map(String::as_str) == Some("parts") {
        return parts::cmd::run(&argv[1..]);
    }
    if argv.first().map(String::as_str) == Some("board") {
        let r = board::run(&argv[1..], |model| {
            let empty = Design {
                schema: eda_model::ir::SCHEMA_VERSION,
                provenance: eda_model::ir::Provenance {
                    engine_version: env!("CARGO_PKG_VERSION").into(),
                    intent_hash: String::new(),
                    seed: 0,
                    stage_hashes: vec![],
                },
                schematic: None, nets: None,
                placement: None,
                routing: None,
                drawings: None,
                footprint_library: None, sheet_contents: None, bus_aliases: vec![], symbol_library: None,
            };
            seed_outline(&empty, model)
        });
        return match r {
            Ok(()) => ExitCode::SUCCESS,
            Err(fails) => {
                for f in &fails {
                    eprintln!("FAIL {} @ {}: {}", f.check, f.location.as_deref().unwrap_or("-"), f.hint.as_deref().unwrap_or(""));
                }
                ExitCode::FAILURE
            }
        };
    }
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("error: {e}");
            return usage();
        }
    };
    match run(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(fails) => {
            for f in &fails {
                eprintln!("FAIL {} @ {}: {}", f.check, f.location.as_deref().unwrap_or("-"), f.hint.as_deref().unwrap_or(""));
            }
            ExitCode::FAILURE
        }
    }
}
