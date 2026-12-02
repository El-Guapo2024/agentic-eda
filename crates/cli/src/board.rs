//! A board built one command at a time.
//!
//! `eda place` is one shot: an intent goes in and a finished board comes
//! out, and nothing can get inside the loop. These commands open it up.
//! Each one loads the board, applies a single [`eda_ops::Cmd`], lets the
//! gates judge it, and writes it back -- so a caller decides, sees what
//! it cost, and decides again.
//!
//! ```text
//! eda board new examples/ladder/l4_control_hub.yaml -o work
//! eda board status -C work
//! eda board place U4 --region centre -C work
//! eda board place C10 --near U4 --side north -C work
//! eda board move U12 --toward J23 -C work
//! eda board move U12 --to 42.5,18 -C work
//! eda board check -C work
//! eda board route -C work
//! eda board serve -C work --port 8765
//! ```
//!
//! `serve` shows the board in a browser and lets a person edit it with
//! the same verbs: a drag is `move --to`, a key press `rotate`. Whoever
//! issues a command -- the CLI or the page -- it goes through [`step`]
//! and into `activity.jsonl`, so each sees what the other did.
//!
//! The state lives in the directory: `design.json` is the board and
//! `board.json` remembers which intent it came from, so every command
//! after `new` needs only the directory.
//!
//! # Why this shape
//!
//! It is the action space, exposed. The same verbs the constructive
//! placer issues internally are issued here by whoever is driving, and
//! judged identically -- a command that makes the board worse is
//! reported, and with `--strict` refused. A decision layer driving this
//! CLI and a placer driving `Board` directly are doing the same thing,
//! which means what is learned from one applies to the other.
//!
//! Every command appends to the episode log when `EDA_EPISODE` is set,
//! so a corpus accumulates from ordinary use rather than from a
//! separate harness that would drift from the real thing.

use eda_model::units::Nm;
use eda_model::ir::{Point, Shape, Text, TextJustify};
use eda_model::{CheckResult, CheckStatus, ConstraintModel};
use eda_ops::{Board, Cmd, Dir, Domain, Region};
use std::path::{Path, PathBuf};

// Duplicate and Paste, and the drop that ends them, are one undo step; Escape leaves nothing behind (`crates/cli/src/carry.rs`).
#[path = "carry.rs"]
pub(crate) mod carry;
#[cfg(test)]
#[path = "pcb_edit_details_tests.rs"]
mod edit_details_tests;
#[cfg(test)]
#[path = "design_block_tests.rs"]
mod design_block_tests;
#[cfg(test)]
#[path = "fp_assign_tests.rs"]
mod fp_assign_tests;
#[cfg(test)]
#[path = "pad_nets_tests.rs"]
mod pad_nets_tests;
#[cfg(test)]
#[path = "back_annotate_api_tests.rs"]
mod back_annotate_api_tests;
#[cfg(test)]
#[path = "net_edit_tests.rs"]
mod net_edit_tests;
#[cfg(test)]
#[path = "fp_library_tests.rs"]
mod fp_library_tests;
#[cfg(test)]
#[path = "fp_models_tests.rs"]
mod fp_models_tests;
#[cfg(test)]
#[path = "embedded_api_tests.rs"]
mod embedded_api_tests;
#[cfg(test)]
#[path = "lib_editors_tests.rs"]
mod lib_editors_tests;
#[cfg(test)]
#[path = "review_tests.rs"]
mod review_tests;
#[cfg(test)]
#[path = "review_drc_tests.rs"]
mod review_drc_tests;
#[cfg(test)]
#[path = "rule_editor_tests.rs"]
mod rule_editor_tests;
#[cfg(test)]
#[path = "component_classes_tests.rs"]
mod component_classes_tests;
#[cfg(test)]
#[path = "pcb_items_tests.rs"]
mod pcb_items_tests;
#[cfg(test)]
#[path = "fp_board_items_tests.rs"]
mod fp_board_items_tests;
#[cfg(test)]
#[path = "fp_keep_tests.rs"]
mod fp_keep_tests;
#[cfg(test)]
#[path = "fp_library_record_tests.rs"]
mod fp_library_record_tests;
#[cfg(test)]
#[path = "aperture_pads_tests.rs"]
mod aperture_pads_tests;
#[cfg(test)]
#[path = "board_file_footprint_tests.rs"]
mod board_file_footprint_tests;
#[cfg(test)]
#[path = "microwave_tests.rs"]
mod microwave_tests;
#[cfg(test)]
#[path = "autoplace_tests.rs"]
mod autoplace_tests;
#[cfg(test)]
#[path = "multichannel_board_tests.rs"]
mod multichannel_board_tests;
#[cfg(test)]
#[path = "table_tests.rs"]
mod table_tests;
#[cfg(test)]
#[path = "netlist_import_tests.rs"]
mod netlist_import_tests;

/// What a board directory remembers between commands.
#[derive(serde::Serialize)]
pub(crate) struct Meta {
    /// The intent this board was started from.
    pub(crate) intent: String,
    /// Snap and spacing, kept so every command uses the same grid the
    /// board was created on.
    pub(crate) snap_nm: Nm,
    pub(crate) spacing_nm: Nm,
}

/// A `board.json` as it is on disk: `snap_nm`/`spacing_nm`, or the `snap_um`/`spacing_um` a board written before the IR was in
/// nanometres has (read x1000; the next save writes the nanometres).
impl<'de> serde::Deserialize<'de> for Meta {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(serde::Deserialize)]
        struct OnDisk {
            intent: String,
            snap_nm: Option<Nm>,
            spacing_nm: Option<Nm>,
            snap_um: Option<i64>,
            spacing_um: Option<i64>,
        }
        let m = OnDisk::deserialize(d)?;
        let pick = |nm: Option<Nm>, um: Option<i64>, name: &'static str| {
            nm.or(um.map(|v| Nm::new(v * eda_model::units::NM_PER_UM))).ok_or_else(|| serde::de::Error::missing_field(name))
        };
        Ok(Meta { snap_nm: pick(m.snap_nm, m.snap_um, "snap_nm")?, spacing_nm: pick(m.spacing_nm, m.spacing_um, "spacing_nm")?, intent: m.intent })
    }
}

fn fail(check: &str, what: &str, msg: impl Into<String>) -> Vec<CheckResult> {
    vec![CheckResult::fail(check, what, msg)]
}

fn meta_path(dir: &Path) -> PathBuf {
    dir.join("board.json")
}

fn design_path(dir: &Path) -> PathBuf {
    dir.join("design.json")
}

/// The design a directory holds, read from `design.json` alone: no model is built (what a reader of the design's own sections -- its library marks -- needs).
pub(crate) fn read_design(dir: &Path) -> Result<eda_model::ir::Design, Vec<CheckResult>> {
    let text = std::fs::read_to_string(design_path(dir)).map_err(|e| fail("board_no_design", "design.json", format!("the board has no design: {e}")))?;
    serde_json::from_str(&text).map_err(|e| fail("board_bad_design", "design.json", format!("the design is unreadable: {e}")))
}

/// Load the board a directory holds.
pub(crate) fn load(dir: &Path) -> Result<(Meta, eda_model::ir::Design, ConstraintModel), Vec<CheckResult>> {
    let meta: Meta = serde_json::from_str(
        &std::fs::read_to_string(meta_path(dir))
            .map_err(|e| fail("board_no_dir", &dir.display().to_string(), format!("no board here: {e}. Start one with `eda board new`.")))?,
    )
    .map_err(|e| fail("board_bad_meta", "board.json", format!("the board's metadata is unreadable: {e}")))?;
    // a relative intent is relative to the board's folder, not to the process's working directory (`eda board new` and the importers write an absolute one)
    let meta = Meta { intent: in_board(dir, &meta.intent), ..meta };
    let mut design: eda_model::ir::Design = serde_json::from_str(
        &std::fs::read_to_string(design_path(dir))
            .map_err(|e| fail("board_no_design", "design.json", format!("the board has no design: {e}")))?,
    )
    .map_err(|e| fail("board_bad_design", "design.json", format!("the design is unreadable: {e}")))?;
    // A design.json written before tracks/vias/zones/shapes/text carried
    // ids has none; back-fill them the same deterministic way a fresh
    // route or a hand-add would get, so every board is addressable from
    // the moment it is opened. A no-op once every id is already set.
    design.assign_missing_ids();
    let model = build_model(dir, &meta, &design)?;
    // A design routed under the intent's net names takes KiCad's, which the model has now (`net_names`). A drawing of its own with no net list stored yet
    // (a board from before `Design::nets`) gets the list it reads as, under those names: a later edit that only moves a symbol, and leaves a net drawn in
    // pieces, does not give the net its old name back.
    crate::net_names::rename_design(&mut design, &model, &model.intent_net_names.iter().map(|(kicad, intent)| (intent.clone(), kicad.clone())).collect());
    if design.schematic.is_some() && design.nets.is_none() && !model.intent_net_names.is_empty() {
        design.nets = Some(model.nets.clone());
    }
    // copper still on a net no name of this load leads to takes the net of the pads it reaches
    crate::net_names::heal_stale_nets(&mut design, &model);
    Ok((meta, design, model))
}

/// The file the design's model starts from: the intent `board.json` names, or the one a board imported from another EDA format brought (`DrawingsSection::intent_file`, a
/// file under the board's folder that File > Import > Non-KiCad Board File wrote: `Cmd::ReplaceBoard`).
pub(crate) fn intent_path(dir: &Path, meta: &Meta, design: &eda_model::ir::Design) -> String {
    match design.drawings.as_ref().and_then(|d| d.intent_file.as_deref()).filter(|f| !f.is_empty()) {
        Some(file) => dir.join(file).display().to_string(),
        None => in_board(dir, &meta.intent),
    }
}

/// A path `board.json` names, relative to the board's folder unless it is absolute.
fn in_board(dir: &Path, path: &str) -> String {
    if path.is_empty() || Path::new(path).is_absolute() { path.to_string() } else { dir.join(path).display().to_string() }
}

/// The model a design is judged against: the intent the board came from, with the design's overlays laid over it ("design.json wins over the frozen
/// intent"). [`load`] builds it; a command that changes what the overlays say (a rename, a footprint exchange) builds it again for the design that results.
pub(crate) fn build_model(dir: &Path, meta: &Meta, design: &eda_model::ir::Design) -> Result<ConstraintModel, Vec<CheckResult>> {
    let intent = intent_path(dir, meta, design);
    let mut model: ConstraintModel = serde_yaml::from_str(
        &std::fs::read_to_string(&intent)
            .map_err(|e| fail("board_no_intent", &intent, format!("the intent this board came from is gone: {e}")))?,
    )
    .map_err(|e| fail("board_bad_intent", &intent, format!("the intent does not parse: {e}")))?;
    // The intent's parts that were renamed here (Edit Reference, Annotate, Reannotate) have their new reference before anything is keyed by one: the
    // nets below, the libraries, the instance footprints and the art.
    eda_model::fp_assign::apply_part_renames(design, &mut model);
    crate::resolve_footprint_libraries_of(dir, &mut model);
    crate::resolve_symbol_libraries_of(dir, &mut model);
    // Once a schematic `Cmd` has run on this board, its own derived net
    // list (see `Design::nets`'s doc) is the one netlist -- it overrides
    // whatever the intent file says, exactly the way a real KiCad project
    // only ever trusts its *current* schematic, not the spec it started
    // from. `None` (every board nothing has ever hand-edited, which is
    // every board in this project's own test/parity corpus) leaves
    // `model.nets` exactly as the intent declared it, unchanged from
    // before this field existed.
    // (the intent's own nets, which a net of the same pins in the design's list was named by: see `net_names::remember_intent_names` below)
    let intent_nets = model.nets.clone();
    if let Some(nets) = design.nets.clone() {
        model.nets = nets;
    }
    // GAPS.md #8: a *published* footprint-library entry overrides whatever
    // the intent/real-library resolution would otherwise give that name --
    // the same "design.json wins over the frozen intent" precedent `nets`
    // above already sets. Un-published entries (the overwhelming common
    // case while a footprint is still being edited) are deliberately left
    // out of `model.footprints` entirely: `Cmd::UpdateFootprintOnBoard` is
    // the one explicit switch that makes an edit visible to anything
    // already on the board -- see `LibraryFootprint::published`'s own doc.
    if let Some(lib) = &design.footprint_library {
        for lib_fp in lib.footprints.iter().filter(|f| f.published) {
            model.footprints.retain(|f| f.name != lib_fp.name);
            model.footprints.push(lib_fp.to_engine_footprint());
        }
    }
    // The Symbol Editor tab's own equivalent overlay: a *published*
    // symbol-library entry overrides whatever `model.symbol_of` would
    // otherwise resolve for that `lib_id` -- same "design.json wins over
    // the frozen intent/real-library resolution" precedent the footprint
    // overlay just above already sets. Every reader of `model.symbols`
    // (schematic rendering's `lib_symbols`, ERC, the `.kicad_sch`
    // exporter) goes through `ConstraintModel::symbol_of`, so this one
    // overlay is what makes "Update Symbol from Library" actually update
    // a placed instance -- see `LibrarySymbol::published`'s own doc.
    publish_overlay(design, &mut model);
    // Board Setup's edits to the rules (net classes, constraints, mask and paste, text defaults, the stackup, violation
    // severities, custom rules): the same "design.json wins over the frozen intent" precedent, applied page by page
    // (`eda_model::rules::RulesOverlay`). The router, the gates, the studio and the derived `.kicad_pro`/`.kicad_pcb`/
    // `.kicad_dru` kicad-cli reads all see the model this leaves behind, so an edit reaches DRC.
    if let Some(overlay) = design.drawings.as_ref().and_then(|d| d.rules.as_ref()) {
        overlay.apply(&mut model);
        // The overlay holds the custom rules as text; the parsed subset the router and gates read comes from the same
        // parser an imported `.kicad_dru` goes through.
        if let Some(text) = overlay.custom_rules.as_deref().filter(|t| !t.trim().is_empty()) {
            eda_kicad::merge_custom_rules(&mut model, text);
        }
    }
    // A label's net class field puts its net in that class (`checkNetclassDrivers`, the project's `netclass_assignments`), its text variables resolved against
    // the project's (UI-LEFT-3 B3-7).
    let project = eda_model::text_vars::Project {
        name: eda_kicad_engine::file_stem(std::path::Path::new(&meta.intent).file_stem().and_then(|s| s.to_str()).unwrap_or("board")),
        variables: crate::text_variables::project_variables(dir),
        clock: Default::default(),
    };
    fold_label_netclasses(design, &mut model, &project);
    // A symbol placed with `AddSymbol` has no part in the intent: its synthesized one (see `reconcile_schematic`) is not stored anywhere, so it is rebuilt here.
    fold_unknown_symbols(design, &mut model);
    // A footprint copied onto the board has no part in the intent either; `board_parts` is where it lives.
    fold_board_parts(design, &mut model);
    // The footprint each part is on, where the board changed it (Change Footprint, Update from Library, the symbol's Footprint field followed): the name here, the
    // board's own copy of it in `fold_footprint_edits` below.
    eda_model::fp_assign::apply_footprint_assignments(design, &mut model);
    // A placed symbol's own Footprint field (its library's default, or the one the Footprint Chooser assigned) names a library footprint the same
    // way an intent part does: resolve what the folded parts name, so it can be placed on the board.
    crate::resolve_footprint_libraries_of(dir, &mut model);
    // The pads a footprint's Pad Properties edits changed: its own footprint, for every reader of `footprint_of` (after the libraries are resolved, so
    // a part placed from an installed library has its footprint to lay the edits on).
    fold_footprint_edits(design, &mut model);
    // The nets under the names KiCad gives the board's schematic (`/MCU/RESET`, `Net-(D1-Pad1)`), last: everything above keys by the intent's names.
    // And what each footprint takes from its symbol there (`SymbolLink`: the path, the sheet, the fields, the pins' names), which the board is written with.
    let drawn = crate::net_names::drawn(design, &model);
    let mut renames = crate::net_names::kicad_names(design, &model, &drawn);
    // The nets an imported netlist named keep the netlist's names, and no other net takes one of them (`eda_model::netlist_import`).
    if let Some(rec) = design.drawings.as_ref().and_then(|d| d.imported_netlist.as_ref()) {
        renames.retain(|from, to| !rec.names(from) && !(rec.names(to) && model.nets.iter().any(|n| &n.name == to)));
    }
    crate::net_names::apply(&mut model, &renames);
    crate::net_names::remember_intent_names(&mut model, &intent_nets);
    // The Net Inspector's renames and deletes of the board's nets, on top of the names the schematic gives them (`board_net_edits`).
    crate::board_net_edits::apply(design, &mut model);
    model.symbol_links = drawn.links;
    // The component classes the schematic gives each footprint (the `Component Class` fields, the directive labels of the rule areas around a symbol or its sheet):
    // what Update PCB from Schematic makes the footprint's static class (`crate::sch_component_classes`).
    crate::sch_component_classes::fold(design, &mut model, &project);
    // What an imported netlist said of each footprint (its path, sheet, fields and pin names, its value) over what its symbol says (`eda_model::netlist_import`).
    if let Some(rec) = design.drawings.as_ref().and_then(|d| d.imported_netlist.as_ref()) {
        rec.apply(&mut model);
    }
    Ok(model)
}

/// `model.instance_footprints` for every footprint whose pad edits change the geometry the engine knows (shape, size, hole, type,
/// rotation, corner radius) or whose list of 3D models was set: the library footprint with the edits laid on ([`eda_model::fp_edit::edited_footprint`]).
/// [`load`] calls it after the parts are all there; a pad's offset is the engine pad's (`PadShapeExt::offset`: the placed copper, the derived courtyard and the
/// checks read it), and what the engine has no field for (a pad's mask and paste margins) stays in the design for the writer. A list of 3D
/// models that was set also puts the reference in `model.edited_models`, so that an empty list is read as no model and not as no list.
pub(crate) fn fold_footprint_edits(design: &eda_model::ir::Design, model: &mut ConstraintModel) {
    model.instance_footprints.clear();
    model.edited_models.clear();
    let Some(dr) = design.drawings.as_ref() else { return };
    // the footprint a part was exchanged for, where the board keeps its own copy of it (`FootprintAssignment::definition`)
    for a in &dr.footprint_assignments {
        if let (Some(def), true) = (&a.definition, model.part(&a.reference).is_some()) {
            model.instance_footprints.insert(a.reference.clone(), def.clone());
        }
    }
    for edit in dr.footprint_edits.iter().filter(|e| e.models3d.is_some() || !e.removed_pads.is_empty() || e.pads.iter().any(eda_model::fp_edit::PadEdit::changes_engine_pad)) {
        let Some(part) = model.part(&edit.id).cloned() else { continue };
        // the edits are laid on the copy the board keeps, else on what the model resolves
        let Some(library) = model.instance_footprints.get(&edit.id).cloned().or_else(|| model.library_footprint_of(&part)) else { continue };
        model.instance_footprints.insert(edit.id.clone(), eda_model::fp_edit::edited_footprint(&library, edit));
        if edit.models3d.is_some() {
            model.edited_models.insert(edit.id.clone());
        }
    }
}

/// A *published* entry of the project's symbol library overrides whatever the intent and the installed libraries resolve for its `lib_id`.
fn publish_overlay(design: &eda_model::ir::Design, model: &mut ConstraintModel) {
    if let Some(lib) = &design.symbol_library {
        for lib_sym in lib.symbols.iter().filter(|s| s.published) {
            // a derived symbol is placed as the flat symbol it stands for (`LIB_SYMBOL::Flatten`: what the schematic caches); one whose parent is gone is not
            let Ok(flat) = lib.flatten(&lib_sym.lib_id) else { continue };
            model.symbols.retain(|s| s.lib_id != lib_sym.lib_id);
            model.symbols.push(flat.to_engine_symbol());
            // the schematic's cache embeds it whole (`ConstraintModel::library_symbols`)
            model.library_symbols.insert(lib_sym.lib_id.clone(), flat);
        }
    }
}

/// The library symbol a placed symbol's `lib_id` names; none for an empty or synthetic (`eda:...`) id, which is drawn as a generic box, unless it names a
/// published entry of the project library, whose nickname is `eda` too (`ConstraintModel::placed_symbol_of`).
fn resolve_lib_symbol(lib_id: &str, model: &ConstraintModel) -> Option<eda_model::LibSymbol> {
    model.placed_symbol_of(lib_id)
}

/// A synthesized `Part` in `model` for every symbol instance of the design's schematic -- on every sheet -- that the model has none for: `AddSymbol`
/// placing a part with no intent counterpart. [`load`] rebuilds the model from the intent file every time, so it folds these back in too -- without
/// them, everything that exports the schematic for kicad-cli (ERC, BOM, netlist, plots) refused a board once a symbol had been placed ("symbol id has
/// no matching part in the constraint model").
fn fold_unknown_symbols(design: &eda_model::ir::Design, model: &mut ConstraintModel) {
    let Some(root) = design.schematic.as_ref() else { return };
    let every_symbol = root.symbols.iter().chain(design.sheet_contents.iter().flat_map(|c| c.values()).flat_map(|s| s.symbols.iter()));
    for sym in every_symbol {
        if model.part(&sym.id).is_some() {
            continue;
        }
        let pins = resolve_lib_symbol(&sym.lib_id, model)
            .map(|lib| {
                lib.pins
                    .iter()
                    .map(|p| eda_model::Pin { number: p.number.clone(), name: (!p.name.is_empty()).then(|| p.name.clone()), kind: eda_kicad::pin_kind_from_electrical_type(&p.electrical_type, &p.name) })
                    .collect()
            })
            .unwrap_or_default();
        model.parts.push(eda_model::Part {
            reference: sym.id.clone(),
            mpn: None,
            lcsc: None,
            value: (!sym.value.is_empty()).then(|| sym.value.clone()),
            package: None,
            footprint: (!sym.footprint.is_empty()).then(|| sym.footprint.clone()),
            symbol: (!sym.lib_id.is_empty()).then(|| sym.lib_id.clone()),
            datasheet: (!sym.datasheet.is_empty()).then(|| sym.datasheet.clone()),
            pins,
            body_nm: None,
            edge: None,
        });
    }
    // A screen shown twice has a part for each reference a placement gives its symbols (`SCH_SYMBOL_INSTANCE`): the same part under the
    // other name, so its pins are on the nets of that placement and its footprint is on the board.
    for e in eda_model::sheet_list::walk(design).into_iter().skip(1) {
        let Some(sec) = eda_model::sheet_list::screen_of(design, &e.path) else { continue };
        for sym in &sec.symbols {
            let reference = eda_model::sheet_list::reference_under(sec, sym, &e.path);
            if reference == sym.id || model.part(&reference).is_some() {
                continue;
            }
            if let Some(mut part) = model.part(&sym.id).cloned() {
                part.reference = reference;
                model.parts.push(part);
            }
        }
    }
}

/// The nets a label's `Netclass` field puts in a class (`CONNECTION_GRAPH` `checkNetclassDrivers`: every net class a label on a net names, `NET_SETTINGS::
/// AppendNetclassLabelAssignment`, which `GetEffectiveNetClass` reads with the pattern assignments): the net's name added to the class's nets as the
/// pattern that matches that net alone, as the importer reads a project's `netclass_assignments`. A class the board does not define has no parameters to
/// give (KiCad's implicit class) and is left out here -- kicad-cli's ERC reports it (`undefined_netclass`).
///
/// The net is the one the wire under the label is on, on each placement of the label's sheet (a screen shown twice has a net per placement:
/// `checkNetclassDrivers` runs per subgraph, so both are in the class), found by the pins of that wire under the references the placement gives them; a
/// label off any pin's wire names its own. A bus label's classes go to the members of the label driving its bus (`checkNetclassDrivers`' `processBusMember`,
/// [`bus_driver_label`]): the nets of each member's name on that sheet, else the member's own net name.
///
/// A directive label (`SCH_DIRECTIVE_LABEL`, the netclass flag) gives its Netclass to the net at its connection point (the wire or bus through it, else a
/// label or a pin there), and a rule area gives the classes of the flags on its border to the wires and buses it touches and the labels and pins inside it
/// (`SCH_RULE_AREA::RefreshContainedItemsAndDirectives`, `GetResolvedNetclasses`, read by `GetNetclassesForDriver`; UI-LEFT-2 BB3).
///
/// Each `Netclass` is its shown text on the placement (`field->GetShownText( &aPath, FOR_NETNAME )`, KiCad 25ec2335 `conn_facts.cpp`'s `netclassReferences`
/// and the labels' `text.netclasses`, `SCH_RULE_AREA::GetResolvedNetclasses`), and one that resolves to nothing names no class: [`label_field_shown`]
/// (UI-LEFT-3 B3-7).
fn fold_label_netclasses(design: &eda_model::ir::Design, model: &mut ConstraintModel, project: &eda_model::text_vars::Project) {
    let nets: Vec<eda_model::Net> = design.nets.clone().unwrap_or_else(|| model.nets.clone());
    let net_of_pin: std::collections::BTreeMap<&str, &str> = nets.iter().flat_map(|n| n.pins.iter().map(move |p| (p.as_str(), n.name.as_str()))).collect();
    let mut assigned: Vec<(String, String)> = Vec::new();
    let ro: &ConstraintModel = model;
    let entries = eda_model::sheet_list::walk(design);
    let page_count = entries.len();
    for e in entries {
        let Some(sec) = eda_model::sheet_list::screen_of(design, &e.path) else { continue };
        // the placement as `SCH_SHEET::ResolveTextVar` reads it (its fields, title block, page number, path), as the tracer's power values read it
        let levels = crate::text_vars_json::sheet_levels(design, &e.path);
        let sheet = eda_model::text_vars::SchSheet {
            project: project.clone(),
            sheet_path: std::iter::once("/".to_string()).chain(levels.iter().skip(1).filter_map(|l| l.fields.first()).map(|(_, n)| format!("{n}/"))).collect(),
            levels,
            page: e.effective_page(),
            page_count,
            sheet_name: if e.path.is_empty() { "Root".to_string() } else { e.name.clone() },
            ..Default::default()
        };
        let netclasses_of = |id: &str, directive: bool, shape: Option<eda_model::ir::LabelShape>| -> Vec<String> { label_netclasses_shown(&sheet, sec.extras.label_fields.get(id).map(Vec::as_slice).unwrap_or(&[]), directive, shape) };
        let renamed: std::collections::BTreeMap<&str, String> = sec
            .symbols
            .iter()
            .filter_map(|s| {
                let r = eda_model::sheet_list::reference_under(sec, s, &e.path);
                (r != s.id).then_some((s.id.as_str(), r))
            })
            .collect();
        // the net a label at `at` named `name` is on, on this placement
        let net_at = |at: eda_model::ir::Point, name: &str| -> String {
            let on = |w: &&eda_model::ir::Wire| !w.bus && (w.pts.contains(&at) || w.pts.windows(2).any(|s| (s[0].x == s[1].x && s[0].x == at.x && (s[0].y.min(s[1].y)..=s[0].y.max(s[1].y)).contains(&at.y)) || (s[0].y == s[1].y && s[0].y == at.y && (s[0].x.min(s[1].x)..=s[0].x.max(s[1].x)).contains(&at.x))));
            let Some(w) = sec.wires.iter().find(on) else { return name.to_string() };
            let by_pin = w.pins.iter().find_map(|p| {
                let pin = match p.split_once('.') {
                    Some((r, n)) => renamed.get(r).map_or_else(|| p.clone(), |new| format!("{new}.{n}")),
                    None => p.clone(),
                };
                net_of_pin.get(pin.as_str()).map(|n| n.to_string())
            });
            by_pin.or_else(|| (!w.net.is_empty()).then(|| w.net.clone())).unwrap_or_else(|| name.to_string())
        };
        for l in &sec.labels {
            // (a global or hierarchical label's `${CONNECTION_TYPE}` is its shape's electrical type)
            let shape = match &l.kind {
                eda_model::ir::LabelKind::Global { shape } | eda_model::ir::LabelKind::Hierarchical { shape } => Some(*shape),
                eda_model::ir::LabelKind::Local => None,
            };
            let classes = netclasses_of(&l.id, false, shape);
            if classes.is_empty() {
                continue;
            }
            let mut targets: Vec<String> = Vec::new();
            match eda_kicad::expand_bus_members(&l.net, &design.bus_aliases) {
                // a bus: the members of the label that drives the bus (`processBusMember` over `m_driver_connection->Members()`, UI-LEFT-3 S3-27), each
                // the net of its name on this sheet (the member takes its neighbour's connection: `propagateToNeighbors`), else its own name with the
                // driver's path (`SCH_CONNECTION::Name()`; none for a global label)
                Some(_) => {
                    let driver = bus_driver_label(sec, l);
                    for m in eda_kicad::expand_bus_members(&driver.net, &design.bus_aliases).unwrap_or_default() {
                        let here: Vec<String> = sec.labels.iter().filter(|o| o.net == m).map(|o| net_at(o.at, &m)).collect();
                        if !here.is_empty() {
                            targets.extend(here);
                        } else if matches!(driver.kind, eda_model::ir::LabelKind::Global { .. }) {
                            targets.push(m);
                        } else {
                            targets.push(format!("{}{m}", sheet.sheet_path));
                        }
                    }
                }
                None => targets.push(net_at(l.at, &l.net)),
            }
            for net in targets {
                for class in &classes {
                    assigned.push((net.clone(), class.to_string()));
                }
            }
        }
        // The directive labels (`SCH_DIRECTIVE_LABEL`, the netclass flag) and the rule areas they are attached to (BB3).
        let directives: Vec<(eda_model::ir::Point, Vec<String>)> = sec
            .extras
            .graphics
            .iter()
            .filter_map(|g| match &g.shape {
                eda_model::sch_extras::SchGraphicKind::Directive { at, netclass, .. } => {
                    let mut classes: Vec<String> = netclasses_of(&g.id, true, None);
                    let fields = sec.extras.label_fields.get(&g.id).map(Vec::as_slice).unwrap_or(&[]);
                    let own = label_field_shown(&sheet, fields, netclass, true);
                    let own = own.trim();
                    if !own.is_empty() && !classes.iter().any(|c| c == own) {
                        classes.push(own.to_string());
                    }
                    (!classes.is_empty()).then_some((*at, classes))
                }
                _ => None,
            })
            .collect();
        if directives.is_empty() {
            continue;
        }
        // every pin of the sheet at its connection point, under the reference this placement gives it
        let pins: Vec<(eda_model::ir::Point, String)> = sec
            .symbols
            .iter()
            .filter_map(|sym| {
                let part = ro.part(&sym.id)?;
                let resolved = ro.real_symbol_of_instance(sec, sym, part);
                let reference = eda_model::sheet_list::reference_under(sec, sym, &e.path);
                Some(eda_engine::placed::pin_points_in(sec, sym, part, resolved.as_ref()).into_iter().map(move |(n, at)| (at, format!("{reference}.{n}"))))
            })
            .flatten()
            .collect();
        // the nets of a wire: a bus's members (`processBusMember`), else the net the wire is on
        let wire_nets = |w: &eda_model::ir::Wire| -> Vec<String> {
            if w.bus {
                let text = if w.net.starts_with('/') { w.net.rsplit('/').next().unwrap_or(&w.net) } else { w.net.as_str() };
                return eda_kicad::expand_bus_members(text, &design.bus_aliases)
                    .unwrap_or_default()
                    .into_iter()
                    .flat_map(|m| {
                        let here: Vec<String> = sec.labels.iter().filter(|o| o.net == m).map(|o| net_at(o.at, &m)).collect();
                        if here.is_empty() { vec![m] } else { here }
                    })
                    .collect();
            }
            let by_pin = w.pins.iter().find_map(|p| {
                let pin = match p.split_once('.') {
                    Some((r, n)) => renamed.get(r).map_or_else(|| p.clone(), |new| format!("{new}.{n}")),
                    None => p.clone(),
                };
                net_of_pin.get(pin.as_str()).map(|n| n.to_string())
            });
            by_pin.or_else(|| (!w.net.is_empty()).then(|| w.net.clone())).into_iter().collect()
        };
        let label_nets = |l: &eda_model::ir::NetLabel| -> Vec<String> {
            match eda_kicad::expand_bus_members(&l.net, &design.bus_aliases) {
                Some(members) => members.into_iter().map(|m| net_at(l.at, &m)).collect(),
                None => vec![net_at(l.at, &l.net)],
            }
        };
        let pin_net = |pin: &str| net_of_pin.get(pin).map(|n| n.to_string());
        // A directive's own net: the item at its connection point (`GetConnectionPoints`), a wire or bus through it, else a label or a pin there.
        for (at, classes) in &directives {
            let nets: Vec<String> = if let Some(w) = sec.wires.iter().find(|w| !w.bus && polyline_touches(&w.pts, *at)).or_else(|| sec.wires.iter().find(|w| w.bus && polyline_touches(&w.pts, *at))) {
                wire_nets(w)
            } else if let Some(l) = sec.labels.iter().find(|l| l.at == *at) {
                label_nets(l)
            } else {
                pins.iter().filter(|(p, _)| p == at).filter_map(|(_, pin)| pin_net(pin)).collect()
            };
            for net in nets {
                for class in classes {
                    assigned.push((net.clone(), class.clone()));
                }
            }
        }
        // A rule area gives the classes of the directives on its border (`SCH_RULE_AREA::RefreshContainedItemsAndDirectives`: the connection point within
        // 5 IU of an edge, `CollideEdge`) to the wires and buses it touches, the labels and pins inside it (`GetNetclassesForDriver` reads the item's rule
        // areas, `GetResolvedNetclasses`).
        for g in &sec.extras.graphics {
            let eda_model::sch_extras::SchGraphicKind::RuleArea { pts, .. } = &g.shape else { continue };
            if pts.len() < 3 {
                continue;
            }
            let classes: Vec<&String> = directives.iter().filter(|(at, _)| polygon_edge_distance(pts, *at) <= RULE_AREA_EDGE_NM).flat_map(|(_, c)| c.iter()).collect();
            if classes.is_empty() {
                continue;
            }
            let mut nets: Vec<String> = Vec::new();
            for w in sec.wires.iter().filter(|w| w.pts.windows(2).any(|s| segment_collides_polygon(pts, s[0], s[1])) || (w.pts.len() == 1 && point_in_polygon(pts, w.pts[0]))) {
                nets.extend(wire_nets(w));
            }
            for l in sec.labels.iter().filter(|l| point_in_polygon(pts, l.at)) {
                nets.extend(label_nets(l));
            }
            nets.extend(pins.iter().filter(|(p, _)| point_in_polygon(pts, *p)).filter_map(|(_, pin)| pin_net(pin)));
            for net in nets {
                for class in &classes {
                    assigned.push((net.clone(), (*class).clone()));
                }
            }
        }
    }
    for (net, class) in assigned {
        let pattern = eda_kicad::exact_pattern(&net);
        // `validateNetclassName` compares without regard to case
        if let Some(nc) = model.board.net_classes.iter_mut().find(|c| c.name.eq_ignore_ascii_case(&class)) {
            if !nc.nets.contains(&pattern) {
                nc.nets.push(pattern);
            }
        }
    }
}

/// The label that drives the bus label `l` is on (`CONNECTION_SUBGRAPH::ResolveDrivers`, `CLAIM_LESS`): of the labels on the bus wires joined to `l`'s point on
/// its sheet (`l` itself among them), a global one before a local one before a hierarchical one, then the smallest name (`fullName`: one sheet, one path).
/// `checkNetclassDrivers` gives the classes of every item of the bus to the members of that driver's connection, so a class on any label of the bus goes to
/// the driver's members (UI-LEFT-3 S3-27). A label on no bus wire drives its own.
fn bus_driver_label<'a>(sec: &'a eda_model::ir::SchematicSection, l: &'a eda_model::ir::NetLabel) -> &'a eda_model::ir::NetLabel {
    use eda_model::ir::LabelKind;
    let buses: Vec<&eda_model::ir::Wire> = sec.wires.iter().filter(|w| w.bus).collect();
    // the bus wires joined to the label's point: one touching it, then every one sharing a point with one already in (an end, or an end on the other's run)
    let mut on: Vec<bool> = buses.iter().map(|w| polyline_touches(&w.pts, l.at)).collect();
    loop {
        let mut grew = false;
        for i in 0..buses.len() {
            if on[i] {
                continue;
            }
            if (0..buses.len()).any(|j| on[j] && (buses[i].pts.iter().any(|&p| polyline_touches(&buses[j].pts, p)) || buses[j].pts.iter().any(|&p| polyline_touches(&buses[i].pts, p)))) {
                on[i] = true;
                grew = true;
            }
        }
        if !grew {
            break;
        }
    }
    let rank = |k: &LabelKind| match k {
        LabelKind::Global { .. } => 0,
        LabelKind::Local => 1,
        LabelKind::Hierarchical { .. } => 2,
    };
    sec.labels
        .iter()
        .filter(|o| o.id == l.id || buses.iter().zip(&on).any(|(w, &b)| b && polyline_touches(&w.pts, o.at)))
        .min_by(|a, b| rank(&a.kind).cmp(&rank(&b.kind)).then_with(|| a.net.cmp(&b.net)))
        .unwrap_or(l)
}

/// The net classes a label's (or a directive's) `Netclass` fields name on a placement: each field's shown text ([`label_field_shown`]), trimmed, the empty
/// ones left out (`if( !name.empty() )`).
fn label_netclasses_shown(sheet: &eda_model::text_vars::SchSheet, fields: &[eda_model::sch_extras::LabelField], directive: bool, shape: Option<eda_model::ir::LabelShape>) -> Vec<String> {
    fields
        .iter()
        .filter(|f| f.name == eda_model::sch_extras::NETCLASS_FIELD)
        .map(|f| label_field_shown_of(sheet, fields, &f.text, directive, shape).trim().to_string())
        .filter(|c| !c.is_empty())
        .collect()
}

/// `SCH_FIELD::GetShownText( &aPath, FOR_NETNAME )` of a label's field while the connectivity reads it (KiCad 25ec2335 `SCH_CONNECTIVITY::INPUT_TEXT_SCOPE`):
/// the text's variables resolved by `SCH_LABEL_BASE::ResolveTextVar` -- `NET_NAME`, `SHORT_NET_NAME`, `NET_CLASS` and `OP..` are empty (a directive's
/// `EXCLUDE_FROM_*` and `DNP` too), `REF:FIELD` the schematic's cross-reference, then the label's own fields by name, then the sheet the placement is
/// (`SCH_SHEET::ResolveTextVar` up to the schematic and the project). A global or hierarchical label's `CONNECTION_TYPE` is its shape's electrical type
/// ([`label_field_shown_of`]).
pub(crate) fn label_field_shown(sheet: &eda_model::text_vars::SchSheet, fields: &[eda_model::sch_extras::LabelField], raw: &str, directive: bool) -> String {
    label_field_shown_of(sheet, fields, raw, directive, None)
}

/// `getElectricalTypeLabel( label->GetShape() )` (KiCad 25ec2335 `eeschema/sch_label.cpp`): a global or hierarchical label's `${CONNECTION_TYPE}`.
pub(crate) fn connection_type_text(shape: eda_model::ir::LabelShape) -> &'static str {
    use eda_model::ir::LabelShape::*;
    match shape {
        Input => "Input",
        Output => "Output",
        Bidirectional => "Bidirectional",
        TriState => "Tri-State",
        Passive => "Passive",
    }
}

/// [`label_field_shown`] of a label of the kind `shape` says: a global or hierarchical label's (`Some`, its shape) answers `CONNECTION_TYPE` with its
/// electrical type (`SCH_LABEL_BASE::ResolveTextVar`: `Type() == SCH_GLOBAL_LABEL_T || SCH_HIER_LABEL_T || SCH_SHEET_PIN_T`, after the cross-references and
/// before the label's fields; not emptied under `INPUT_TEXT_SCOPE`, UI-LEFT-3 setup leftover); a local label and a directive (`None`) leave it to the sheet.
pub(crate) fn label_field_shown_of(sheet: &eda_model::text_vars::SchSheet, fields: &[eda_model::sch_extras::LabelField], raw: &str, directive: bool, shape: Option<eda_model::ir::LabelShape>) -> String {
    fn resolve(sheet: &eda_model::text_vars::SchSheet, fields: &[eda_model::sch_extras::LabelField], token: &str, directive: bool, shape: Option<eda_model::ir::LabelShape>, depth: usize) -> Option<String> {
        // `^OP(.([0-9])?([a-zA-Z]*))?$`
        let op = token.strip_prefix("OP").is_some_and(|rest| {
            let mut c = rest.chars();
            match c.next() {
                None => true,
                Some(_) => {
                    let tail: String = c.collect();
                    let tail = tail.strip_prefix(|d: char| d.is_ascii_digit()).unwrap_or(&tail);
                    tail.chars().all(|l| l.is_ascii_alphabetic())
                }
            }
        });
        if op || matches!(token, "NET_NAME" | "SHORT_NET_NAME" | "NET_CLASS") || (directive && matches!(token, "EXCLUDE_FROM_BOM" | "EXCLUDE_FROM_BOARD" | "EXCLUDE_FROM_SIM" | "DNP")) {
            return Some(String::new());
        }
        let at = sheet.levels.len().saturating_sub(1);
        if token.contains(':') {
            return sheet.resolve_level(at, token, depth + 1);
        }
        if let (Some(shape), "CONNECTION_TYPE") = (shape, token) {
            return Some(connection_type_text(shape).to_string());
        }
        if let Some(f) = fields.iter().find(|f| f.name == token) {
            if depth >= eda_model::text_vars::MAX_DEPTH {
                return Some(f.text.clone());
            }
            let inner = |t: &str| resolve(sheet, fields, t, directive, shape, depth + 1);
            return Some(eda_model::text_vars::shown_text(&f.text, &inner, depth + 1));
        }
        sheet.resolve_level(at, token, depth + 1)
    }
    let resolver = |t: &str| resolve(sheet, fields, t, directive, shape, 0);
    eda_model::text_vars::shown_text(raw, &resolver, 0)
}

/// `SCH_RULE_AREA::RefreshContainedItemsAndDirectives`' reach of an edge for a directive's connection point: `CollideEdge( pt, nullptr, 5 )`, 5 schematic IU (100 nm each).
pub(crate) const RULE_AREA_EDGE_NM: f64 = 500.0;

/// True when `p` lies on the polyline `pts` (one of its points, or on a segment between two).
fn polyline_touches(pts: &[eda_model::ir::Point], p: eda_model::ir::Point) -> bool {
    pts.contains(&p) || pts.windows(2).any(|s| point_segment_distance(s[0], s[1], p) == 0.0)
}

fn point_segment_distance(a: eda_model::ir::Point, b: eda_model::ir::Point, p: eda_model::ir::Point) -> f64 {
    let (ax, ay, bx, by, px, py) = (a.x.get() as f64, a.y.get() as f64, b.x.get() as f64, b.y.get() as f64, p.x.get() as f64, p.y.get() as f64);
    let (dx, dy) = (bx - ax, by - ay);
    let len2 = dx * dx + dy * dy;
    let t = if len2 == 0.0 { 0.0 } else { (((px - ax) * dx + (py - ay) * dy) / len2).clamp(0.0, 1.0) };
    ((ax + t * dx - px).powi(2) + (ay + t * dy - py).powi(2)).sqrt()
}

/// The distance of `p` to the nearest edge of the closed outline `poly` (`SHAPE_LINE_CHAIN::CollideEdge`).
pub(crate) fn polygon_edge_distance(poly: &[eda_model::ir::Point], p: eda_model::ir::Point) -> f64 {
    (0..poly.len()).map(|i| point_segment_distance(poly[i], poly[(i + 1) % poly.len()], p)).fold(f64::INFINITY, f64::min)
}

/// `SHAPE_POLY_SET::Collide( VECTOR2I )`: inside the outline or on its edge.
pub(crate) fn point_in_polygon(poly: &[eda_model::ir::Point], p: eda_model::ir::Point) -> bool {
    if polygon_edge_distance(poly, p) == 0.0 {
        return true;
    }
    let (px, py) = (p.x.get() as i128, p.y.get() as i128);
    let mut inside = false;
    let mut j = poly.len() - 1;
    for i in 0..poly.len() {
        let (xi, yi, xj, yj) = (poly[i].x.get() as i128, poly[i].y.get() as i128, poly[j].x.get() as i128, poly[j].y.get() as i128);
        if (yi > py) != (yj > py) {
            // the crossing's x compared without dividing: px < xi + (py - yi) * (xj - xi) / (yj - yi)
            let lhs = (px - xi) * (yj - yi);
            let rhs = (py - yi) * (xj - xi);
            if (yj - yi > 0 && lhs < rhs) || (yj - yi < 0 && lhs > rhs) {
                inside = !inside;
            }
        }
        j = i;
    }
    inside
}

/// `SHAPE_POLY_SET::Collide( SHAPE_SEGMENT )` at the line's centre: an end inside, or the segment crossing an edge.
pub(crate) fn segment_collides_polygon(poly: &[eda_model::ir::Point], a: eda_model::ir::Point, b: eda_model::ir::Point) -> bool {
    if point_in_polygon(poly, a) || point_in_polygon(poly, b) {
        return true;
    }
    let orient = |p: eda_model::ir::Point, q: eda_model::ir::Point, r: eda_model::ir::Point| -> i128 {
        ((q.x.get() as i128 - p.x.get() as i128) * (r.y.get() as i128 - p.y.get() as i128) - (q.y.get() as i128 - p.y.get() as i128) * (r.x.get() as i128 - p.x.get() as i128)).signum()
    };
    (0..poly.len()).any(|i| {
        let (c, d) = (poly[i], poly[(i + 1) % poly.len()]);
        orient(a, b, c) * orient(a, b, d) < 0 && orient(c, d, a) * orient(c, d, b) < 0
    })
}

/// A `Part` in `model` for every footprint that lives only on the board (`DrawingsSection::board_parts`): the copies Duplicate and
/// Paste make. [`load`] calls it after the intent is read, so a copy is a part like any other for everything downstream -- the
/// gates, the router, the exports. Its pads join the nets it was copied on (a net the board has not got yet is made, as
/// KiCad's Paste makes one), and a footprint nothing else resolves under that name takes the copy's own pads and courtyard.
/// A reference the model already has is left alone: the intent's part wins.
fn fold_board_parts(design: &eda_model::ir::Design, model: &mut ConstraintModel) {
    let Some(dr) = design.drawings.as_ref() else { return };
    for bp in &dr.board_parts {
        if model.part(&bp.reference).is_some() {
            continue;
        }
        if let Some(def) = &bp.definition {
            if model.footprints.iter().all(|f| f.name != bp.footprint) {
                let mut fp = def.to_engine_footprint();
                fp.name = bp.footprint.clone();
                model.footprints.push(fp);
            }
        }
        let mut part = eda_model::Part {
            reference: bp.reference.clone(),
            mpn: None,
            lcsc: None,
            value: bp.value.clone(),
            package: None,
            footprint: Some(bp.footprint.clone()),
            symbol: None,
            datasheet: None,
            pins: vec![],
            body_nm: None,
            edge: None,
        };
        // The part's pins are its electrical pads: one per number, a non-plated hole is none.
        if let Some(fp) = model.footprint_of(&part) {
            let mut seen = std::collections::BTreeSet::new();
            for pad in fp.pads.iter().filter(|p| p.kind != eda_model::PadKind::NonPlatedHole) {
                if seen.insert(pad.number.clone()) {
                    part.pins.push(eda_model::Pin { number: pad.number.clone(), name: None, kind: eda_model::PinKind::Passive });
                }
            }
        }
        model.parts.push(part);
        for (pad, net) in &bp.pad_nets {
            let pin = format!("{}.{pad}", bp.reference);
            match model.nets.iter_mut().find(|n| &n.name == net) {
                Some(n) => {
                    if !n.pins.contains(&pin) {
                        n.pins.push(pin);
                    }
                }
                None => model.nets.push(eda_model::Net { name: net.clone(), pins: vec![pin] }),
            }
        }
    }
    // The nets a placed design block brought that no pad is on (`DrawingsSection::board_nets`): nets of their own, with no pins.
    for net in &dr.board_nets {
        if !model.nets.iter().any(|n| &n.name == net) {
            model.nets.push(eda_model::Net { name: net.clone(), pins: vec![] });
        }
    }
}

/// The alternate function each placed symbol picked for a pin (`SchExtras::pin_alternates`), by "REF.NUM" of the reference each sheet path gives the
/// symbol: `m_alt` is the `SCH_PIN`'s, so a shared screen's later path (`R11` where the screen says `R1`) has it too (r6 A6-L2).
fn pin_alternates_by_pin(design: &eda_model::ir::Design) -> std::collections::BTreeMap<String, String> {
    let mut out = std::collections::BTreeMap::new();
    for e in eda_model::sheet_list::walk(design) {
        let Some(sec) = eda_model::sheet_list::screen_of(design, &e.path) else { continue };
        for sym in &sec.symbols {
            let reference = eda_model::sheet_list::reference_under(sec, sym, &e.path);
            for (number, alt) in sec.extras.pin_alternates.get(&eda_model::ir::field_key(&sym.id, sym.unit)).into_iter().flatten() {
                out.insert(format!("{reference}.{number}"), alt.clone());
            }
        }
    }
    out
}

/// "REF.PIN" -> the pin's name, for the names KiCad gives a net nothing drives (`Net-(U1-PA0)`): the part's own pin names.
fn shown_pin_names(design: &eda_model::ir::Design, model: &ConstraintModel) -> std::collections::BTreeMap<String, String> {
    // the library symbol each part is placed from (its first placed symbol's), whose pins' names the sheet shows when it is cached whole
    let mut lib_ids: std::collections::BTreeMap<&str, &str> = std::collections::BTreeMap::new();
    for sch in design.schematic.iter().chain(design.sheet_contents.iter().flat_map(|c| c.values())) {
        for s in &sch.symbols {
            lib_ids.entry(s.id.as_str()).or_insert(s.lib_id.as_str());
        }
    }
    let mut names = std::collections::BTreeMap::new();
    for part in &model.parts {
        let drawn = lib_ids.get(part.reference.as_str()).filter(|l| !l.is_empty()).map(|l| model.drawn_pin_names(l, part));
        for (i, pin) in part.pins.iter().enumerate() {
            let name = match &drawn {
                Some(d) => d[i].clone(),
                None => pin.name.clone().filter(|n| !n.is_empty()),
            };
            if let Some(name) = name {
                names.insert(format!("{}.{}", part.reference, pin.number), name);
            }
        }
    }
    names
}

/// [`trace_design`] with what KiCad names the nets by: the parts' pin names, the design's bus aliases, and which power symbols are global power pins.
pub(crate) fn trace_kicad_names(design: &mut eda_model::ir::Design, model: &ConstraintModel) -> Vec<eda_engine::nets::TracedNet> {
    let mut pin_names = shown_pin_names(design, model);
    // a bus's members: its vector, its group, the design's aliases (`SCH_CONNECTION::ConfigureFromLabel`)
    let aliases = design.bus_aliases.clone();
    let members = move |name: &str| eda_kicad::expand_bus_members(name, &aliases);
    // a power symbol names its net when its pin is a power input (`SCH_PIN::IsGlobalPower`), which a PWR_FLAG's is not
    let global_power = |lib_id: &str| -> Option<bool> { resolve_lib_symbol(lib_id, model).map(|lib| lib.pins.iter().any(|p| p.electrical_type == "power_in")) };
    // ... and is a local one when its library symbol is (`SCH_PIN::IsLocalPower`: `GetParentSymbol()->IsLocalPower()`), wherever it was placed from (r4 A4-H1)
    let local_power = |lib_id: &str| -> Option<bool> { resolve_lib_symbol(lib_id, model).map(|lib| lib.power && lib.connectivity.power_local) };
    // the reference with the unit of each pin of a symbol of several units (`Net-(U1A-OUT)`), and the no-connect pins (`unconnected-(..)`), as the
    // schematic writer writes them (`resolve_pin_electrical_type`)
    let mut pin_units: std::collections::BTreeMap<String, String> = std::collections::BTreeMap::new();
    let mut common_pins: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    // the pins of a symbol excluded from the board make no claim to a net's name (r2 A-N9)
    let mut quiet_pins: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    // the project's unit notation (`SCHEMATIC_SETTINGS::SubReference`: `U1.1` where it says so, r7 H5)
    let subpart = eda_model::annotate::SubpartIds::of_design(design);
    for e in eda_model::sheet_list::walk(design) {
        let Some(sec) = eda_model::sheet_list::screen_of(design, &e.path) else { continue };
        // ... nor do those of a symbol whose reference starts with `#` (`conn_facts.cpp`: `text.canDrive &= symbol->DoNetList() && !symbol->GetExcludedFromBoard(
        // &aPath, variant ) && !reference.reference.StartsWith( wxS( "#" ) );`, r3 A3-M1)
        for sym in sec.symbols.iter().filter(|s| s.exclude_from_board || eda_model::sheet_list::reference_under(sec, s, &e.path).starts_with('#')) {
            let reference = eda_model::sheet_list::reference_under(sec, sym, &e.path);
            if let Some(part) = model.part(&sym.id) {
                quiet_pins.extend(part.pins.iter().map(|p| format!("{reference}.{}", p.number)));
            }
        }
        for (idx, sym) in sec.symbols.iter().enumerate() {
            let Some(part) = model.part(&sym.id) else { continue };
            let Some(lib) = model.real_symbol_of_instance(sec, sym, part).filter(|l| l.unit_count > 1) else { continue };
            let reference = eda_model::sheet_list::reference_under(sec, sym, &e.path);
            let unit = eda_model::sheet_list::unit_under(sec, sym, &e.path);
            for p in lib.pins.iter().filter(|p| p.unit == unit || p.unit == 0) {
                // each copy of a pin common to every unit is named with its own unit (`GetRef( &aPath, true )`, r3 A3-H1)
                let key = pin_key(sec, idx, sym, unit, &p.number, number_in_units(&lib, &p.number, p.unit));
                let key = key.replacen(&format!("{}.", sym.id), &format!("{reference}."), 1);
                // the name of this unit's pin of the number: another unit's pin of the number may have another (r5 A5-H1)
                if !p.name.is_empty() {
                    pin_names.insert(key.clone(), p.name.clone());
                }
                // (`SCH_SYMBOL::SubReference`: the unit's display name when it has one, r6 B6-H1, in the project's notation)
                pin_units.entry(key).or_insert_with(|| format!("{reference}{}", lib.sub_reference_in(unit, &subpart, true)));
                if p.unit == 0 {
                    common_pins.insert(format!("{reference}.{}", p.number));
                }
            }
        }
    }
    // the alternate functions the symbols picked for their pins, by "REF.NUM" (`SchExtras::pin_alternates`): a pin is of its alternate's type
    // (`SCH_PIN::GetType`), and `GetDefaultNetName` names a pin `unconnected-(..)` by that type (`fact.noConnect`) (r5 D5-H3)
    let alternates = pin_alternates_by_pin(design);
    let nc_pins: std::collections::BTreeSet<String> = model
        .parts
        .iter()
        .flat_map(|part| {
            let lib = part.symbol.as_deref().and_then(|id| resolve_lib_symbol(id, model));
            let alternates = &alternates;
            part.pins
                .iter()
                .filter(move |pin| match lib.as_ref().and_then(|l| l.pin_by_number(&pin.number).map(|lp| (l, lp))) {
                    Some((l, lp)) => l.placed_pin_type(lp, alternates.get(&format!("{}.{}", part.reference, pin.number)).map(String::as_str)) == "no_connect",
                    None => pin.kind == eda_model::PinKind::Nc,
                })
                .map(|pin| format!("{}.{}", part.reference, pin.number))
                .collect::<Vec<_>>()
        })
        .collect();
    // the placed pins' shown names where they differ from the library's: the alternate they picked, which `SCH_PIN::SetAlt` keeps only when the library
    // pin has it and it is not the pin's own name; the duplicate-name test compares these (`numbersByName[pin->GetShownName()]`, r6 A6-M2)
    let alternate_names: std::collections::BTreeMap<String, String> = model
        .parts
        .iter()
        .flat_map(|part| {
            let lib = part.symbol.as_deref().and_then(|id| resolve_lib_symbol(id, model));
            let alternates = &alternates;
            part.pins
                .iter()
                .filter_map(move |pin| {
                    let key = format!("{}.{}", part.reference, pin.number);
                    let alt = alternates.get(&key)?;
                    let lp = lib.as_ref()?.pin_by_number(&pin.number)?;
                    let valid = !alt.is_empty() && *alt != lp.name && lib.as_ref()?.connectivity.pin_alternates.get(&pin.number).is_some_and(|alts| alts.iter().any(|a| a.name == *alt));
                    valid.then(|| (key, alt.clone()))
                })
                .collect::<Vec<_>>()
        })
        .collect();
    let naming = eda_engine::nets::Naming { pin_names: Some(&pin_names), pin_units: Some(&pin_units), pin_alternate_names: Some(&alternate_names), common_pins: Some(&common_pins), quiet_pins: Some(&quiet_pins), nc_pins: Some(&nc_pins), bus_members: Some(&members), global_power: Some(&global_power), local_power: Some(&local_power), ..Default::default() };
    trace_design(design, model, &naming)
}

/// Trace the nets of the whole schematic tree of `design` (`eda_engine::nets`): a sheet pin and the hierarchical label of the same name,
/// global labels and power symbols are one net across sheets. Writes what the drawing says back into the design's wires (their net and
/// pins), power symbols and no-connect flags, and returns the nets read.
///
/// Every placement is traced, not every file (`CONNECTION_GRAPH::Recalculate` over the `SCH_SHEET_LIST`): a screen two sheet symbols show is
/// traced twice, its pins named by the references each placement gives its symbols (`SchematicSection::instance_overrides`), so each placement
/// has nets of its own. What is written back into the screen is what its first placement reads.
pub(crate) fn trace_design(design: &mut eda_model::ir::Design, model: &ConstraintModel, naming: &eda_engine::nets::Naming) -> Vec<eda_engine::nets::TracedNet> {
    // the sheets of the hierarchy: a screen no sheet shows any more (its sheet was deleted) is not part of the schematic, its pins are on no net
    let entries = eda_model::sheet_list::walk(design);
    // what a power symbol's, a label's or a sheet pin's `${..}` read: the sheets, their pages and title blocks (only when some text has a variable)
    let has_vars = design.schematic.iter().chain(design.sheet_contents.iter().flat_map(|c| c.values())).any(|s| {
        s.power_symbols.iter().any(|p| eda_model::text_vars::has_text_vars(&p.net))
            || s.labels.iter().any(|l| eda_model::text_vars::has_text_vars(&l.net))
            || s.sheets.iter().flat_map(|sh| sh.pins.iter()).any(|p| eda_model::text_vars::has_text_vars(&p.name))
    });
    let hierarchy = has_vars.then(|| PowerValueView::of(design));
    let design_view = hierarchy.as_ref();
    let Some(mut root) = design.schematic.take() else { return Vec::new() };
    // Where each pin is, sheet by sheet. A schematic read from a KiCad file keeps its symbols at their library origin; one this
    // project drew places them by the corner of their box (`eda_engine::placed`), which is where the writer bakes the pins.
    // A symbol a sheet path draws as another unit (`SCH_SYMBOL::GetPins( aSheet )` takes `GetUnitSelection( aSheet )`, r2 B-M4) has that unit's pins there.
    // the no-connect pins and the jumpered pins of what `pins_of` placed, by the same keys
    let pin_facts = std::cell::RefCell::new(std::collections::BTreeMap::<Vec<String>, (std::collections::BTreeSet<String>, Vec<Vec<String>>)>::new());
    // each pin key's (symbol id, number, nth) the derived file mints the pin's uuid from (`eda_kicad::sch_symbol_pin_seeds`), by placement, for the tracer's
    // island anchors (`Naming::anchor_uuid`, PARITY-sch §87)
    let pin_seeds = std::cell::RefCell::new(std::collections::BTreeMap::<Vec<String>, std::collections::BTreeMap<String, (String, String, usize)>>::new());
    let pins_of = |sch: &eda_model::ir::SchematicSection, path: &[String]| -> std::collections::BTreeMap<String, Point> {
        let mut pin_world: std::collections::BTreeMap<String, Point> = std::collections::BTreeMap::new();
        let mut seeds: std::collections::BTreeMap<String, (String, String, usize)> = std::collections::BTreeMap::new();
        // the k-th pin of a number the symbol draws is the k-th the writer writes of it
        let writer_nth = |written: &[(String, usize)], number: &str, k: usize| -> usize { written.iter().filter(|(n, _)| n == number).nth(k).map_or(k, |(_, nth)| *nth) };
        let mut nc: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        let mut jumpered: Vec<Vec<String>> = Vec::new();
        for (idx, sym) in sch.symbols.iter().enumerate() {
            let unit = eda_model::sheet_list::unit_under(sch, sym, path);
            let written = eda_kicad::sch_symbol_pin_seeds(sym, model);
            if !sch.imported_from_kicad {
                if let Some(part) = model.part(&sym.id) {
                    let resolved = model.real_symbol_of_instance(sch, sym, part);
                    let pins = if unit == sym.unit { eda_engine::placed::pin_points_in(sch, sym, part, resolved.as_ref()) } else { eda_engine::placed::pin_points(&drawn_as_unit(sym, unit, resolved.as_ref()), part, resolved.as_ref()) };
                    let mut placed: Vec<(String, String, bool)> = Vec::new();
                    let mut seen: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
                    for (number, at) in pins {
                        let k = seen.entry(number.clone()).or_insert(0);
                        let lib_pin = resolved.as_ref().and_then(|r| r.nth_pin_by_number(&number, *k));
                        let common = lib_pin.zip(resolved.as_ref()).is_some_and(|(p, r)| number_in_units(r, &number, p.unit));
                        let key = pin_key(sch, idx, sym, unit, &number, common);
                        // a second pin of the number is a node of its own (r4 A4-H3)
                        let key = if *k == 0 { key } else { eda_engine::nets::pin_twin_key(&key, *k) };
                        seeds.insert(key.clone(), (sym.id.clone(), number.clone(), writer_nth(&written, &number, *k)));
                        *k += 1;
                        // of the alternate's type when the symbol picked one (`SCH_PIN::GetType`, r5 D5-H3)
                        let alt = sch.extras.pin_alternate(&eda_model::ir::field_key(&sym.id, sym.unit), &number);
                        placed.push((key.clone(), number.clone(), lib_pin.zip(resolved.as_ref()).is_some_and(|(p, r)| r.placed_pin_type(p, alt) == "no_connect")));
                        pin_world.insert(key, at);
                    }
                    if let Some(lib) = resolved.as_ref() {
                        let (n, j) = pin_contacts(&placed, &lib.connectivity);
                        nc.extend(n);
                        jumpered.extend(j);
                    }
                }
                continue;
            }
            let lib = resolve_lib_symbol(&sym.lib_id, model).unwrap_or_else(|| crate::studio::synthesize_generic_symbol(&format!("eda:{}", sym.id), model));
            let angle_deg = sym.rot as f64 / 1000.0;
            // Multi-unit: this placed instance only seeds `pin_world` for the pins that are actually drawn on its own unit
            // (plus any `unit == 0` pin, common to every unit) -- a pin of a *different* unit of the same reference is
            // positioned when *that* unit's own `SymbolInstance` is visited, not here.
            let lib = if lib.has_alternate_body() { lib.in_style(sch.body_style_of(sym)).into_owned() } else { lib };
            let mut placed: Vec<(String, Point)> = Vec::new();
            let mut no_connect: Vec<bool> = Vec::new();
            for p in lib.pins.iter().filter(|p| p.unit == 0 || p.unit == unit) {
                let world = eda_kicad::transform_local_point(p.at, angle_deg, sym.mirrored, sym.mirror_y);
                placed.push((p.number.clone(), Point { x: sym.at.x + eda_kicad::mm_to_nm(world.x), y: sym.at.y + eda_kicad::mm_to_nm(world.y) }));
                // of the alternate's type when the symbol picked one (`SCH_PIN::GetType`, r5 D5-H3)
                no_connect.push(lib.placed_pin_type(p, sch.extras.pin_alternate(&eda_model::ir::field_key(&sym.id, sym.unit), &p.number)) == "no_connect");
            }
            // the places Swap Pins traded (of the symbol's own unit)
            if let Some(swaps) = sch.extras.pin_swaps_of(&eda_model::ir::field_key(&sym.id, sym.unit)).filter(|_| unit == sym.unit) {
                placed = eda_model::sch_extras::permute_pins(placed, swaps);
            }
            // Every pin object is a contact of its own (KiCad 25ec2335 `conn_facts.cpp`: an item per `{ number, contact }`): a second pin `1` elsewhere on the
            // symbol is a node of its own, keyed apart ([`eda_engine::nets::pin_twin_key`]), not the first one moved (r4 A4-H3).
            let mut seen: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
            let mut keyed: Vec<(String, String, bool)> = Vec::new();
            for ((number, at), nc_pin) in placed.into_iter().zip(no_connect) {
                let common = lib.pins.iter().any(|p| p.number == number && (p.unit == 0 || p.unit == unit) && number_in_units(&lib, &number, p.unit));
                let key = pin_key(sch, idx, sym, unit, &number, common);
                let k = seen.entry(number.clone()).or_insert(0);
                let key = if *k == 0 { key } else { eda_engine::nets::pin_twin_key(&key, *k) };
                seeds.insert(key.clone(), (sym.id.clone(), number.clone(), writer_nth(&written, &number, *k)));
                *k += 1;
                keyed.push((key.clone(), number, nc_pin));
                pin_world.insert(key, at);
            }
            let (n, j) = pin_contacts(&keyed, &lib.connectivity);
            nc.extend(n);
            jumpered.extend(j);
        }
        pin_facts.borrow_mut().insert(path.to_vec(), (nc, jumpered));
        pin_seeds.borrow_mut().insert(path.to_vec(), seeds);
        pin_world
    };
    // `SCH_PIN::IsGlobalPower`'s legacy rule: an invisible power input of a symbol that is not a power symbol names its net by its pin name
    let power_pins_of = |sch: &eda_model::ir::SchematicSection, path: &[String]| -> std::collections::BTreeMap<String, String> {
        let mut out = std::collections::BTreeMap::new();
        for (idx, sym) in sch.symbols.iter().enumerate() {
            let Some(lib) = resolve_lib_symbol(&sym.lib_id, model) else { continue };
            if lib.power {
                continue;
            }
            let unit = eda_model::sheet_list::unit_under(sch, sym, path);
            let lib = if lib.has_alternate_body() { lib.in_style(sch.body_style_of(sym)).into_owned() } else { lib };
            // a power input by the alternate the symbol picked, if any (`IsGlobalPower`: `GetType() != PT_POWER_IN`, r5 D5-H3)
            let key = eda_model::ir::field_key(&sym.id, sym.unit);
            for p in lib.pins.iter().filter(|p| (p.unit == 0 || p.unit == unit) && p.hidden && lib.placed_pin_type(p, sch.extras.pin_alternate(&key, &p.number)) == "power_in") {
                // escaped as a net name by the tracer (`GetDefaultNetName`: `EscapeString( pin name, CTX_NETNAME )`, `Driver::new`)
                out.insert(pin_key(sch, idx, sym, unit, &p.number, number_in_units(&lib, &p.number, p.unit)), p.name.clone());
            }
        }
        out
    };
    let mut contents = design.sheet_contents.take();
    let root_pins = pins_of(&root, &[]);
    // the pin facts of a placement, under the references it gives its symbols (as its pins are)
    let mut nc_contacts: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut jumpered: Vec<Vec<String>> = Vec::new();
    let mut take_facts = |path: &[String], sec: Option<&eda_model::ir::SchematicSection>| {
        if let Some((nc, groups)) = pin_facts.borrow_mut().remove(path) {
            let rename = |keys: std::collections::BTreeSet<String>| -> Vec<String> {
                match sec {
                    Some(sec) => pins_under_placement(keys.into_iter().map(|k| (k, ())).collect(), sec, path).into_keys().collect(),
                    None => keys.into_iter().collect(),
                }
            };
            nc_contacts.extend(rename(nc));
            jumpered.extend(groups.into_iter().map(|g| rename(g.into_iter().collect())));
        }
    };
    take_facts(&[], None);
    let mut power_pins = power_pins_of(&root, &[]);
    // (path, file, pins, the first placement of its file); a later placement of a file traces a copy of the screen
    let mut plan: Vec<(Vec<String>, String, std::collections::BTreeMap<String, Point>, bool)> = Vec::new();
    let mut copies: Vec<eda_model::ir::SchematicSection> = Vec::new();
    {
        let mut seen: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
        for e in entries.iter().skip(1) {
            let Some(sec) = contents.as_ref().and_then(|c| c.get(&e.file)) else { continue };
            let pins = pins_under_placement(pins_of(sec, &e.path), sec, &e.path);
            take_facts(&e.path, Some(sec));
            let seeds = pin_seeds.borrow_mut().remove(&e.path).unwrap_or_default();
            pin_seeds.borrow_mut().insert(e.path.clone(), pins_under_placement(seeds, sec, &e.path));
            power_pins.extend(pins_under_placement(power_pins_of(sec, &e.path), sec, &e.path));
            let first = seen.insert(e.file.as_str());
            if !first {
                copies.push(sec.clone());
            }
            plan.push((e.path.clone(), e.file.clone(), pins, first));
        }
    }
    // the later placements, in the order their copies are traced: their wires' nets are filed per path on the screen (S3-36)
    let later_paths: Vec<(Vec<String>, String)> = plan.iter().filter(|(_, _, _, first)| !*first).map(|(path, file, _, _)| (path.clone(), file.clone())).collect();
    let traced = {
        let mut screens = vec![eda_engine::nets::ScreenIn { path: Vec::new(), sch: &mut root, file: String::new(), pins: root_pins }];
        let mut firsts: std::collections::BTreeMap<&String, &mut eda_model::ir::SchematicSection> = contents.iter_mut().flatten().collect();
        let mut later = copies.iter_mut();
        for (path, file, pins, first) in plan {
            let sch = if first { firsts.remove(&file) } else { later.next() };
            if let Some(sch) = sch {
                screens.push(eda_engine::nets::ScreenIn { path, sch, file, pins });
            }
        }
        let resolve = |path: &[String], raw: &str| power_value_under(design_view, path, raw);
        let seeds = pin_seeds.borrow();
        let anchor_uuid = |file: &str, path: &[String], item: &eda_engine::nets::AnchorItem| -> Option<String> {
            let pin_seed = match item {
                eda_engine::nets::AnchorItem::Pin { key } => Some(seeds.get(path)?.get(*key)?),
                _ => None,
            };
            eda_kicad::sch_anchor_uuid(file, item, pin_seed.map(|(id, number, nth)| (id.as_str(), number.as_str(), *nth)))
        };
        // a label's and a sheet pin's text as a power symbol's Value: `GetShownText( &path, FOR_NETNAME )` of the placement (r2 A-N10)
        let naming = eda_engine::nets::Naming {
            power_pins: naming.power_pins.or(Some(&power_pins)),
            power_value: naming.power_value.or(Some(&resolve)),
            label_text: naming.label_text.or(Some(&resolve)),
            nc_contacts: naming.nc_contacts.or(Some(&nc_contacts)),
            jumpered: naming.jumpered.or(Some(&jumpered)),
            anchor_uuid: naming.anchor_uuid.or(Some(&anchor_uuid)),
            ..*naming
        };
        eda_engine::nets::trace_nets_with(&mut screens, &naming)
    };
    // A screen shown twice: each later placement's wires are on that path's nets (`CONNECTION_GRAPH` per `SCH_SHEET_PATH`), filed on the screen where their
    // name is not the first path's (`SchExtras::path_wire_nets`, UI-LEFT-3 S3-36); `Wire::net` stays the first path's.
    for sec in contents.iter_mut().flat_map(|c| c.values_mut()) {
        sec.extras.path_wire_nets.clear();
    }
    for ((path, file), copy) in later_paths.iter().zip(copies.iter()) {
        let Some(sec) = contents.as_mut().and_then(|c| c.get_mut(file)) else { continue };
        let key = path.join("/");
        for (w, c) in sec.wires.iter().zip(copy.wires.iter()) {
            if (!c.net.is_empty() && c.net != w.net) || c.pins != w.pins {
                let net = if c.net.is_empty() { w.net.clone() } else { c.net.clone() };
                sec.extras.path_wire_nets.entry(eda_model::sch_extras::wire_key(w)).or_default().insert(key.clone(), eda_model::sch_extras::PathWireNet { net, pins: c.pins.clone() });
            }
        }
    }
    design.schematic = Some(root);
    design.sheet_contents = contents;
    traced
}

/// The hierarchy as a power symbol's Value reads its text variables: each placement's path with its page, the sheets' fields and the screens' title blocks.
struct PowerValueView {
    /// placement path -> (page, the levels from the root down: (Sheetname, Sheetfile) and the title block of the screen it shows)
    placements: std::collections::BTreeMap<Vec<String>, (String, Vec<eda_model::text_vars::SchSheetLevel>, String)>,
    page_count: usize,
}

impl PowerValueView {
    fn of(design: &eda_model::ir::Design) -> PowerValueView {
        let entries = eda_model::sheet_list::walk(design);
        let mut placements = std::collections::BTreeMap::new();
        for e in &entries {
            // the sheets' fields and user fields as `SCH_SHEET::ResolveTextVar` reads them (r2 B-L1), the studio's shown text's own levels
            let levels = crate::text_vars_json::sheet_levels(design, &e.path);
            let name = if e.path.is_empty() { String::new() } else { e.name.clone() };
            placements.insert(e.path.clone(), (e.effective_page(), levels, name));
        }
        PowerValueView { placements, page_count: entries.len() }
    }
}

/// `SCH_SYMBOL::GetValue( &sheet, FOR_NETNAME )` of a power symbol: its Value's text variables resolved for the placement `path` (`SCH_FIELD::GetShownText`, the
/// sheet's `ResolveTextVar` up the path, `${#}` its page). **Differs**: the project's own variables are not known here (the tracer has no board folder), so a
/// `${VAR}` of the project is left as it is written.
fn power_value_under(view: Option<&PowerValueView>, path: &[String], raw: &str) -> String {
    let Some((page, levels, name)) = view.and_then(|v| v.placements.get(path)) else { return raw.to_string() };
    let sheet = eda_model::text_vars::SchSheet {
        levels: levels.clone(),
        page: page.clone(),
        page_count: view.map_or(1, |v| v.page_count),
        sheet_name: if path.is_empty() { "Root".to_string() } else { name.clone() },
        // `PathHumanReadable`: `/` and each sheet's name with a `/`
        sheet_path: std::iter::once("/".to_string()).chain(levels.iter().skip(1).filter_map(|l| l.fields.first()).map(|(_, n)| format!("{n}/"))).collect(),
        ..Default::default()
    };
    // escaped as a net name by the tracer (`GetDefaultNetName`: `EscapeString( GetValue( &aPath, FOR_NETNAME ), CTX_NETNAME )`, `Driver::new`)
    sheet.field_shown(levels.len().saturating_sub(1), None, raw, 0)
}

/// `pins` ("REF.PIN" -> point) of `sec` under the references the sheet at `path` gives its symbols (`SCH_SYMBOL::GetRef( &sheetPath )`).
/// The key of `sym`'s pin `number` among the tracer's pins (`ScreenIn::pins`): `REF.PIN`, or for a pin common to every unit (`common`) that an earlier symbol of
/// the screen with this reference draws too, a copy of its own (`nets::pin_copy_key`) -- each placed unit has its own `SCH_PIN` of a common pin, on its own island
/// (KiCad 25ec2335 `conn_facts.cpp`: a `PIN_FACT` per pin object), r3 A3-H1. Before, the last unit's copy overwrote the others'.
fn pin_key(sch: &eda_model::ir::SchematicSection, idx: usize, sym: &eda_model::ir::SymbolInstance, unit: u32, number: &str, common: bool) -> String {
    let base = format!("{}.{number}", sym.id);
    if common && sch.symbols[..idx].iter().any(|s| s.id == sym.id) {
        eda_engine::nets::pin_copy_key(&base, unit)
    } else {
        base
    }
}

/// Whether a pin `number` of unit `unit` (0: common to every unit) is drawn by more than one unit of a symbol of several units: a pin common to every
/// unit (r3 A3-H1), or a number another unit has a pin of too (r5 A5-H1). Each placed unit's pin is then a contact of its own (KiCad 25ec2335
/// `conn_facts.cpp`: an item per pin of each placed `SCH_SYMBOL`, `fact.owner = symbol.m_Uuid`), keyed apart by [`pin_key`] when another unit of the
/// reference is placed before it on the screen.
fn number_in_units(lib: &eda_model::symbol::LibSymbol, number: &str, unit: u32) -> bool {
    lib.unit_count > 1 && (unit == 0 || lib.pins.iter().any(|q| q.number == number && q.unit != 0 && q.unit != unit))
}


/// `sym` as the unit `unit` a sheet path draws it as (r2 B-M4): a symbol placed by the corner of its box (`eda_engine::placed`) keeps its library origin,
/// where the writer bakes it from the box of its own unit, so its corner moves by the difference of the two units' boxes (`sch_sheets::place_by_box_corner`).
fn drawn_as_unit(sym: &eda_model::ir::SymbolInstance, unit: u32, resolved: Option<&eda_model::symbol::LibSymbol>) -> eda_model::ir::SymbolInstance {
    let mut drawn = sym.clone();
    drawn.unit = unit;
    if let Some(lib) = resolved {
        let offset = |u: u32| {
            let (x0, _, _, y1) = eda_engine::geometry::real_symbol_bbox(lib, u);
            eda_model::sch_clipboard::place_offset_nm(sym.rot as f64 / 1000.0, sym.mirrored, sym.mirror_y, (-x0, -y1))
        };
        let ((ox, oy), (ux, uy)) = (offset(sym.unit), offset(unit));
        drawn.at = Point { x: sym.at.x + ox - ux, y: sym.at.y + oy - uy };
    }
    drawn
}

/// The pin facts of one placed symbol's pins (`(key, number, a no-connect pin)`, keys as [`trace_design`] gives them): the no-connect pins' keys
/// (`PT_NC`: a contact that joins nothing, `conn_islands.cpp`), and the groups of keys that are one node wherever they sit (KiCad 25ec2335 `conn_facts.cpp`):
/// every pin of one number when the symbol's duplicate pin numbers are jumpers (`joinApart`), and the pins of each jumper pin group, a stacked number
/// counting as each of its numbers (`numbers[ number ]` for `GetStackedPinNumbers`). A no-connect pin is in no group.
fn pin_contacts(pins: &[(String, String, bool)], facts: &eda_model::symbol::LibConnectivity) -> (Vec<String>, Vec<Vec<String>>) {
    let nc: Vec<String> = pins.iter().filter(|p| p.2).map(|p| p.0.clone()).collect();
    let mut groups: Vec<Vec<String>> = Vec::new();
    if facts.duplicate_pin_numbers_are_jumpers {
        let mut by_number: std::collections::BTreeMap<&str, Vec<String>> = std::collections::BTreeMap::new();
        for (key, number, _) in pins.iter().filter(|p| !p.2) {
            by_number.entry(number.as_str()).or_default().push(key.clone());
        }
        groups.extend(by_number.into_values().filter(|g| g.len() > 1));
    }
    for group in &facts.jumper_pin_groups {
        let keys: Vec<String> = pins
            .iter()
            .filter(|(_, number, nc)| !nc && (group.contains(number) || eda_model::fp_units::expand_stacked_pin_notation(number).0.iter().any(|n| group.contains(n))))
            .map(|p| p.0.clone())
            .collect();
        if keys.len() > 1 {
            groups.push(keys);
        }
    }
    (nc, groups)
}

fn pins_under_placement<V>(pins: std::collections::BTreeMap<String, V>, sec: &eda_model::ir::SchematicSection, path: &[String]) -> std::collections::BTreeMap<String, V> {
    let renamed: std::collections::BTreeMap<&str, String> = sec
        .symbols
        .iter()
        .filter_map(|sym| {
            let r = eda_model::sheet_list::reference_under(sec, sym, path);
            (r != sym.id).then_some((sym.id.as_str(), r))
        })
        .collect();
    if renamed.is_empty() {
        return pins;
    }
    pins.into_iter()
        .map(|(key, at)| match key.split_once('.').and_then(|(r, n)| renamed.get(r).map(|new| format!("{new}.{n}"))) {
            Some(k) => (k, at),
            None => (key, at),
        })
        .collect()
}

/// Recompute what the drawing says about connectivity after a schematic edit (`Wire::net`/`pins`, `PowerSymbol::pin`, `NoConnect::pin`) and
/// keep the net list -- `design.nets`, the one netlist the PCB, the exports and the checks read -- in step with what the edit did to it.
/// Run by `step_quiet` after every schematic-domain `Cmd`; a no-op if the design has no schematic at all.
///
/// `before` is the design as it was before the command, for a command that can change what is connected (`Cmd::edits_connectivity`);
/// `None` for one that cannot (a symbol that moves or turns: layout, which never rewrites the net list). The nets are read from the drawing
/// twice, before and after, and only the difference is applied to the net list that stands (`eda_engine::nets::follow`): a net the edit did
/// not touch keeps its name and its pins, even when the drawing shows it in pieces -- a stored schematic whose labels do not quite touch
/// their pins reads as dozens of loose pins, and one drag must not turn the netlist into that. A net the edit made is named by its driver (a
/// global label, a power symbol, a local or hierarchical label, a sheet pin), else by the net its pins come from, else the way KiCad names
/// it (`Net-(R1-Pad1)`), never `NET_<n>`.
///
/// Also folds a synthesized `Part` into `model` for any symbol instance it does not already know about -- `AddSymbol` placing a part with
/// no intent counterpart, which must still "show up unplaced on the PCB": pins come from a real resolved library symbol when `lib_id`
/// names one, the same generic-box fallback `schematic_json` already renders with otherwise, same resolution order either way so the pins
/// a wire can land on always match what the frontend drew.
///
/// Writes `design.nets = Some(nets)` only when the edit changed the nets -- see that field's own doc comment on why this never touches a
/// board nothing has hand-edited yet (every board in this project's own test/parity corpus included: none of them has ever executed a
/// schematic `Cmd`, so `design.nets` stays `None` for every one of them, and `load`'s `model.nets` override above never fires).
pub(crate) fn reconcile_schematic(design: &mut eda_model::ir::Design, model: &mut ConstraintModel, before: Option<&eda_model::ir::Design>) {
    if design.schematic.is_none() {
        return;
    }
    // A command may have published library symbols (a paste brings the symbols of its fragment): the parts it adds draw their pins from them.
    publish_overlay(design, model);
    // A part for every symbol the model has not heard of yet, on every sheet.
    fold_unknown_symbols(design, model);

    // The nets in force after the command applied: the design's own list (Reorganize sets one), else the intent's.
    let in_force: Vec<eda_model::Net> = design.nets.clone().unwrap_or_else(|| model.nets.clone());
    let after = trace_kicad_names(design, model);
    if let Some(before) = before {
        let mut earlier = before.clone();
        let was = trace_kicad_names(&mut earlier, model);
        if let Some(nets) = eda_engine::nets::follow(&in_force, &was, &after) {
            design.nets = Some(nets);
        }
    }

    // Every wire carries the name of the net its pins are on, as the list says.
    let net_of: std::collections::BTreeMap<&str, &str> = design.nets.as_deref().unwrap_or(&in_force).iter().flat_map(|n| n.pins.iter().map(move |p| (p.as_str(), n.name.as_str()))).collect();
    let rename = |sch: &mut eda_model::ir::SchematicSection| {
        for w in sch.wires.iter_mut() {
            if let Some(name) = w.pins.iter().find_map(|p| net_of.get(p.as_str())) {
                w.net = (*name).to_string();
            }
        }
        // ... and the nets a later sheet path's wires are on (`SchExtras::path_wire_nets`, UI-LEFT-3 S3-36), by the pins they touch there
        for p in sch.extras.path_wire_nets.values_mut().flat_map(|m| m.values_mut()) {
            if let Some(name) = p.pins.iter().find_map(|pin| net_of.get(pin.as_str())) {
                p.net = (*name).to_string();
            }
        }
    };
    if let Some(root) = design.schematic.as_mut() {
        rename(root);
    }
    for sec in design.sheet_contents.iter_mut().flat_map(|c| c.values_mut()) {
        rename(sec);
    }
}

/// The schematic a board with none stored shows and edits: derived from its intent as module sheets (one sheet per functional
/// module, a sheet symbol for each on the root; a design that is a single module stays one sheet). The modules a placement
/// recorded are used when there are any. Always the same for the same board, so what is shown is what a first edit stores.
pub(crate) fn derived_schematic(design: &eda_model::ir::Design, model: &ConstraintModel) -> Result<eda_model::ir::Design, Vec<CheckResult>> {
    let mut derived = eda_engine::derive_schematic_modules_with(model, &eda_engine::EngineOptions::default(), design.placement.as_ref().map(|p| p.modules.as_slice()).unwrap_or(&[]))?;
    // A footprint marked Do Not Populate or excluded from the BOM says so on its symbol too (`Design::sync_symbol_bom_flags`).
    if let Some(dr) = design.drawings.as_ref() {
        derived.sync_symbol_bom_flags(&dr.footprint_edits);
    }
    Ok(derived)
}

pub(crate) fn save(dir: &Path, design: &eda_model::ir::Design) -> Result<(), Vec<CheckResult>> {
    let s = serde_json::to_string_pretty(design)
        .map_err(|e| fail("board_encode", "design.json", format!("the design could not be encoded: {e}")))?;
    write_atomic(&design_path(dir), s.as_bytes())
        .map_err(|e| fail("board_write", "design.json", format!("the design could not be written: {e}")))?;
    write_head(dir, s.as_bytes());
    Ok(())
}

/// Write via a temp file and a rename, so a reader in another process (the
/// studio's poll, an agent's CLI) sees the old file or the new one, never a
/// half-written one.
fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

/// Held for one whole read-modify-write of `design.json` (a command, an
/// undo/redo, the outside-edit check), so the studio server and a CLI
/// process editing the same board at the same moment take turns instead of
/// one silently writing back a design loaded before the other's edit. A
/// `.history/lock` file made with `create_new`; one left behind by a
/// crashed process is taken over after `STALE`.
pub(crate) struct DesignLock(PathBuf);

impl Drop for DesignLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub(crate) fn lock(dir: &Path) -> DesignLock {
    const STALE: std::time::Duration = std::time::Duration::from_secs(10);
    let _ = std::fs::create_dir_all(history_root(dir));
    let path = history_root(dir).join("lock");
    let start = std::time::Instant::now();
    loop {
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut f) => {
                use std::io::Write;
                let _ = write!(f, "{}", std::process::id());
                return DesignLock(path);
            }
            Err(_) => {
                let old = std::fs::metadata(&path).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
                if old.is_some_and(|age| age > STALE) || start.elapsed() > STALE {
                    let _ = std::fs::remove_file(&path);
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
    }
}

/// `.history/head.json`: the design as the last recorded step left it.
/// A `design.json` that no longer matches it was edited outside any
/// command (by hand, or an agent writing the file directly).
fn head_path(dir: &Path) -> PathBuf {
    history_root(dir).join("head.json")
}

fn write_head(dir: &Path, bytes: &[u8]) {
    let _ = std::fs::create_dir_all(history_root(dir));
    let _ = write_atomic(&head_path(dir), bytes);
}

/// Record an outside edit of `design.json` as its own history step, tagged
/// `file`: the pre-edit design (`head.json`) goes on the undo stack, so an
/// undo reverts the hand edit first instead of silently overwriting it, and
/// a redo brings it back. Called before every command/undo/redo and from
/// the studio's version poll. Returns whether an outside edit was found.
pub(crate) fn sync_external_edits(dir: &Path) -> bool {
    let _lock = lock(dir);
    sync_external_edits_locked(dir)
}

fn sync_external_edits_locked(dir: &Path) -> bool {
    let Ok(now) = std::fs::read(design_path(dir)) else { return false };
    let Ok(head) = std::fs::read(head_path(dir)) else {
        write_head(dir, &now); // first sight of this board: nothing to compare against yet
        return false;
    };
    if head == now {
        return false;
    }
    let Ok(previous) = serde_json::from_slice::<eda_model::ir::Design>(&head) else {
        write_head(dir, &now);
        return false;
    };
    if serde_json::from_slice::<eda_model::ir::Design>(&now).is_err() {
        return false; // a half-written or broken file: wait for the next look
    }
    let _ = push_snapshot_tagged(&undo_dir(dir), &previous, FILE_TAG, "file");
    clear_dir(&redo_dir(dir));
    write_head(dir, &now);
    log_activity(dir, "file", "edit design.json", true, "design.json changed outside a command");
    true
}

/// How close this board is to finished: everything placed, nothing
/// failing.
///
/// Two things, because either alone misleads. A board 60% placed with
/// every rule satisfied is closer to done than one fully placed with a
/// part stranded across the board, and a wrongness measure alone would
/// score an empty board perfectly.
pub fn progress(board: &Board, model: &ConstraintModel) -> (f64, usize, usize) {
    let placed = board.placed().len();
    let total = model.parts.len().max(1);
    let done = placed as f64 / total as f64;
    (done, placed, board.failures())
}

/// Print the board's status as the view JSON.
fn print_status(board: &Board, model: &ConstraintModel) -> Result<(), Vec<CheckResult>> {
    let v = eda_ops::view::view(board, model)?;
    println!("{}", serde_json::to_string_pretty(&v).map_err(|e| fail("view_encode", "status", e.to_string()))?);
    Ok(())
}

/// `eda board fill [--zone ID] [--layer L] [--json] [--last]`: Fill All Zones. kicad-cli's filler runs (`crate::fill_api::refill`: the only zone filler there is) and the
/// fill it makes is kept beside the board; with `--last` it is not run and the fill the board last had is what is reported. Either way a human-readable per-zone summary
/// (net, layer, area, island count) by default, or the fragment polygons (mm) with `--json`, the same ring `crates/cli/src/studio.rs`'s `/api/fill` returns for the UI
/// to draw. A zone with no fill (never filled, or edited since the last one) reports as unfilled.
fn print_fill(dir: &Path, want_zone: Option<&str>, want_layer: Option<&str>, as_json: bool, last: bool) -> Result<(), Vec<CheckResult>> {
    if !last {
        let done = crate::fill_api::refill(dir, None);
        if done["ok"] != true {
            return Err(fail("board_fill", "kicad-cli", done["message"].as_str().unwrap_or("kicad-cli could not fill the zones")));
        }
        eprintln!("kicad-cli {} filled the zones in {:.1} s", done["engine"].as_str().unwrap_or(""), done["seconds"].as_f64().unwrap_or(0.0));
    }
    let (_meta, design, _model) = load(dir)?;
    let cache = crate::fill_api::cached(dir);
    let copper = cache.as_ref().map(|k| k.copper(&design)).unwrap_or_default();
    let zones: &[eda_model::ir::Zone] = design.routing.as_ref().map(|r| r.zones.as_slice()).unwrap_or(&[]);
    let mm = eda_model::units::to_mm;

    let mut matched = 0usize;
    let mut json_zones = Vec::new();
    for z in zones {
        // A zone on several layers has a fill on each (`Zone::layers`): one line, one JSON entry, per layer.
        for layer in z.layer_set() {
            if want_zone.is_some_and(|id| id != z.id) || want_layer.is_some_and(|l| l != layer) {
                continue;
            }
            matched += 1;
            let filled = cache.as_ref().is_some_and(|k| k.current(z).is_some());
            let fill = copper.get(&z.id, layer);
            let fragments: Vec<&eda_shape_poly_set::Polygon> = fill.map(|f| f.polys.iter().collect()).unwrap_or_default();
            let area_mm2 = fill.map(|f| f.area() / 1e12).unwrap_or(0.0);

            if as_json {
                let frags_json: Vec<Vec<[f64; 2]>> = fragments.iter().map(|poly| poly[0].iter().map(|p| [mm(Nm::new(p.x)), mm(Nm::new(p.y))]).collect()).collect();
                json_zones.push(serde_json::json!({
                    "id": z.id, "net": z.net, "layer": layer, "filled": filled,
                    "area_mm2": area_mm2, "islands": fragments.len(),
                    "fragments": frags_json,
                }));
            } else if filled {
                println!("zone {} net={} layer={} area={:.4}mm^2 islands={}", if z.id.is_empty() { "<no-id>" } else { &z.id }, z.net, layer, area_mm2, fragments.len());
            } else {
                println!("zone {} net={} layer={} unfilled", if z.id.is_empty() { "<no-id>" } else { &z.id }, z.net, layer);
            }
        }
    }

    if matched == 0 {
        return Err(fail("board_fill", want_zone.or(want_layer).unwrap_or("*"), "no zone matched --zone/--layer"));
    }
    if as_json {
        println!("{}", serde_json::to_string_pretty(&json_zones).map_err(|e| fail("fill_encode", "fill", e.to_string()))?);
    }
    Ok(())
}

/// Apply one command and report what it cost, logged as `by` did it.
/// A placement change leaves any routing stale, so it goes. A
/// successful edit also pushes the *pre*-edit design onto the undo
/// stack and clears redo -- the usual "a new edit erases old redos"
/// rule; a refused command changes nothing, so it pushes nothing.
pub(crate) fn step(dir: &Path, cmd: Cmd, strict: bool, by: &str) -> Result<String, Vec<CheckResult>> {
    step_with(dir, cmd, if strict { Strictness::Gates } else { Strictness::Off }, by)
}

/// How hard a command is judged before it is applied.
///
/// KiCad's own gates (courtyard overlap, copper-to-edge clearance) are
/// kicad-cli's, and a kicad-cli run takes seconds, so they cost far too much
/// for the studio, which sends every drag and every routed segment through
/// [`step`] with its Strict switch on, or for the router and the placer's
/// repair loop.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Strictness {
    /// Apply it, whatever the gates say.
    Off,
    /// Refuse a command that adds in-process gate failures -- what the studio's
    /// Strict switch and every API path ask for. Microseconds to milliseconds.
    Gates,
    /// Also refuse one that adds a failure of KiCad's own gates: kicad-cli on
    /// the board before and after. What the CLI's `--strict` asks for.
    Judged,
}

/// [`step`] with the full choice of [`Strictness`].
pub(crate) fn step_with(dir: &Path, cmd: Cmd, strictness: Strictness, by: &str) -> Result<String, Vec<CheckResult>> {
    step_carrying(dir, cmd, strictness, by, None)
}

/// [`step_with`] for a command that starts or ends a carried placement (`carry::Carry`): the history keeps the step open from the Duplicate or the Paste to the
/// drop. Any command that is not the drop first settles a step held open as a step of its own.
pub(crate) fn step_carrying(dir: &Path, cmd: Cmd, strictness: Strictness, by: &str, carry: Option<carry::Carry>) -> Result<String, Vec<CheckResult>> {
    let _lock = lock(dir);
    if carry != Some(carry::Carry::Commit) && carry != Some(carry::Carry::Hold) {
        carry::settle_locked(dir);
    }
    sync_external_edits_locked(dir);
    let line = cmd_line(&cmd);
    let before = std::fs::read_to_string(design_path(dir)).ok().and_then(|s| serde_json::from_str::<eda_model::ir::Design>(&s).ok());
    // The autoplacer's placement is judged by the placement gates whatever the Strict switch says (`Cmd::always_judged`, UI-LEFT P19).
    let strictness = if cmd.always_judged() && strictness == Strictness::Off { Strictness::Gates } else { strictness };
    // A carried placement is one edit (KiCad's one commit, pushed at the drop): the command that makes the items (`begin`) is not judged on its own -- they are on
    // the cursor, not where they will be put -- and the drop that ends it (`commit`) is judged against the design the step began from. (UI-LEFT P19: Place
    // Footprint makes its footprint where the pointer is, over another part as often as not, and Strict refused it before it could be carried anywhere.)
    // (the carry remembers whether it began under Strict: a drop that changes nothing is judged by it, `carry::commit`)
    let judged_strictly = strictness != Strictness::Off;
    let strictness = if carry == Some(carry::Carry::Begin) && !cmd.always_judged() { Strictness::Off } else { strictness };
    let baseline = if carry == Some(carry::Carry::Commit) && strictness != Strictness::Off { carry::pending_design(dir) } else { None };
    // `PANEL_SETUP_LAYERS::TransferDataFromWindow`: items deleted from removed layers, then `m_frame->ClearUndoRedoList()`
    let clears_history = before.as_ref().is_some_and(|d| eda_ops::board_setup::deletes_items_on_removed_layers(d, &cmd));
    let r = step_quiet(dir, &cmd, strictness, baseline);
    match &r {
        Ok((summary, tag)) => {
            if let Some(before) = before.filter(|_| !outside_history(&cmd)) {
                carry::record(dir, carry, &before, tag, by, judged_strictly);
            }
            if clears_history {
                clear_board_history(dir);
            }
            log_activity(dir, by, &line, true, summary)
        }
        Err(e) => {
            log_activity(dir, by, &line, false, &reasons(e));
            // A drop the gates refuse ends a strict carry with nothing left behind (`carry.rs`): what the carry began with is taken back.
            if matches!(carry, Some(carry::Carry::Commit | carry::Carry::Hold)) && strictness != Strictness::Off && e.iter().any(|c| c.check == "board_worse") {
                carry::refuse_pending_locked(dir, e);
            }
        }
    }
    r.map(|(summary, _)| summary)
}

/// The gates on the board as it is against `baseline` (the design a carried placement began from: the drop of a strict carry that changes nothing,
/// `carry::commit`): refused as [`step_quiet`] refuses a command when the board has more in-process gate failures than `baseline` had.
pub(crate) fn judge_against(dir: &Path, baseline: eda_model::ir::Design) -> Result<(), Vec<CheckResult>> {
    let (meta, design, model) = load(dir)?;
    let board = Board::new(design, &model, meta.snap_nm, meta.spacing_nm);
    let base_model = build_model(dir, &meta, &baseline)?;
    let was = Board::new(baseline, &base_model, meta.snap_nm, meta.spacing_nm);
    let (now, then) = (all_checks(&board, &model), all_checks(&was, &base_model));
    let (before, after) = (failures_in(&then), failures_in(&now));
    if after <= before {
        return Ok(());
    }
    let new: Vec<String> = now
        .iter()
        .filter(|c| matches!(c.status, CheckStatus::Fail))
        .filter(|c| !then.iter().any(|w| w.check == c.check && w.location == c.location && matches!(w.status, CheckStatus::Fail)))
        .map(|c| format!("{} @ {}", c.check, c.location.clone().unwrap_or_default()))
        .collect();
    Err(fail("board_worse", "carry", format!("that move takes the board from {before} failure(s) to {after} ({}); refused because --strict", new.join("; "))))
}

/// A command KiCad applies with no commit, so no undo entry: the Plot and Generate Drill Files dialogs' choices (`DIALOG_PLOT::applyPlotSettings`:
/// `m_editFrame->SetPlotSettings( tempOptions ); m_editFrame->OnModify();`, `DIALOG_GENDRILL::updateConfig` alike). It is still a `/api/cmd` verb
/// and still lands in `design.json`, the source of truth; it only pushes no step, leaves the redo stack as it is, and what it stores is kept
/// through an undo or a redo of the edits around it ([`keep_outside_history`]), as KiCad's undo, which restores items, never touches the
/// board's plot settings. (Round 4's X4-3: it used to be a step, so Ctrl+Z after a plot took back the dialog's checklist.)
fn outside_history(cmd: &Cmd) -> bool {
    match cmd {
        // the studio sends a schematic command on the sheet in view, and a dialog's close may come as a batch of its own
        Cmd::OnSheet { cmd, .. } | Cmd::InGroup { cmd, .. } | Cmd::OverrideLocks { cmd } => outside_history(cmd),
        Cmd::Batch { cmds } => !cmds.is_empty() && cmds.iter().all(outside_history),
        // Page Settings' drawing sheet file is a project setting (`BASE_SCREEN::m_DrawingSheetFileName`, saved in the project's
        // `page_layout_descr_file` by `SavePageSettings`, outside the commit; CC8)
        _ => matches!(cmd, Cmd::SetPlotSettings { .. } | Cmd::SetIpc2581Bom { .. } | Cmd::SetZoneDefaults { .. } | Cmd::SetBomView { .. } | Cmd::SetDrawingSheet { .. }),
    }
}

/// The project's `schematic` keys [`Cmd::SetBomView`] writes (`DIALOG_SYMBOL_FIELDS_TABLE::savePresetsToSchematic`: the settings and `OnModify()`, no commit).
const BOM_VIEW_KEYS: [&str; 4] = ["bom_presets", "bom_settings", "bom_fmt_presets", "bom_fmt_settings"];

/// What [`outside_history`] commands store: the plot settings, Export IPC-2581's BOM columns, the board's default zone settings
/// (`PCB_EDIT_FRAME::Edit_Zone_Params`' `SetDefaultZoneSettings`, no commit) and the Symbol Fields Table's presets and view -- plus the
/// project's reference-designator tracker (`SchExtras::used_designators`, PARITY-sch §82), which no command of its own sets: the commands
/// that number (placing a symbol, Annotate, Paste) are undo steps, but what they teach the tracker is not. KiCad 25ec2335 keeps it in the
/// project (`SCHEMATIC_SETTINGS::m_refDesTracker`, a `shared_ptr<REFDES_TRACKER>` that `SCH_REFERENCE_LIST::SetRefDesTracker` hands to the
/// numbering, `sch_drawing_tools.cpp` / `annotate.cpp` / `sch_editor_control.cpp::Paste`), outside every `SCH_COMMIT`, and nothing but
/// `REFDES_TRACKER::Clear` / `Deserialize` takes a number back out, so Undo, Redo and a cancelled carry (`commit.Revert()`) all leave it as
/// it is: a number given and then undone stays given, and with "Allow reference reuse" off the next placement skips it.
/// The last member is the board's and the schematic's drawing sheet file ([`Cmd::SetDrawingSheet`], a project setting in KiCad), each with the embedded file a
/// `kicad-embed://` name points at (`OnWksFileSelection` embeds it outside the commit too).
type SheetChoice = (Option<String>, Option<eda_model::embedded_files::EmbeddedFile>);
type OutsideHistory = (Option<eda_model::plot_params::PlotParams>, Option<eda_model::plot_params::Ipc2581Bom>, (Option<eda_model::ir::Zone>, bool), [Option<serde_json::Value>; 4], std::collections::BTreeSet<String>, [SheetChoice; 2]);

/// A drawing sheet name with the embedded file of `list` it names, if it names one.
fn sheet_choice(name: Option<&String>, list: Option<&eda_model::embedded_files::EmbeddedFiles>) -> SheetChoice {
    let file = name.and_then(|n| n.strip_prefix(eda_ops::drawing_sheet::EMBED_PREFIX)).and_then(|n| list.and_then(|l| l.get(n)).cloned());
    (name.cloned(), file)
}

fn outside_history_of(design: &eda_model::ir::Design) -> OutsideHistory {
    // the zone defaults with their "Locked" (`DrawingsSection::zone_defaults_locked`, UI-LEFT-3 B3-4)
    let (plot, ipc, zone) = design.drawings.as_ref().map(|d| (d.plot_params.clone(), d.ipc2581_bom.clone(), (d.zone_defaults.clone(), d.zone_defaults_locked))).unwrap_or_default();
    let project = design.schematic.as_ref().and_then(|s| s.extras.project_schematic.as_ref());
    let used = design.schematic.as_ref().map(|s| s.extras.used_designators.clone()).unwrap_or_default();
    let sheets = [
        sheet_choice(design.drawings.as_ref().and_then(|d| d.drawing_sheet.as_ref()), design.drawings.as_ref().map(|d| &d.embedded)),
        sheet_choice(design.schematic.as_ref().and_then(|s| s.extras.drawing_sheet.as_ref()), design.schematic.as_ref().map(|s| &s.extras.embedded)),
    ];
    (plot, ipc, zone, BOM_VIEW_KEYS.map(|k| project.and_then(|p| p.get(k)).cloned()), used, sheets)
}

/// What [`outside_history`] commands store (in the design before an undo or a redo), carried into the design it restores. A whole-design
/// (`file`) step is an outside edit of `design.json` and restores them with the rest.
fn keep_outside_history(kept: OutsideHistory, mut restored: eda_model::ir::Design) -> eda_model::ir::Design {
    let now = outside_history_of(&restored);
    if kept == now {
        return restored;
    }
    let (plot, ipc, zone, bom, used, sheets) = kept;
    let [(board_name, board_file), (sch_name, sch_file)] = sheets;
    if (&board_name, &board_file) != (&now.5[0].0, &now.5[0].1) {
        let d = restored.drawings.get_or_insert_with(Default::default);
        d.drawing_sheet = board_name;
        if let Some(f) = board_file {
            d.embedded.put(f);
        }
    }
    if let (true, Some(sch)) = ((&sch_name, &sch_file) != (&now.5[1].0, &now.5[1].1), restored.schematic.as_mut()) {
        sch.extras.drawing_sheet = sch_name;
        if let Some(f) = sch_file {
            sch.extras.embedded.put(f);
        }
    }
    if used != now.4 {
        if let Some(sch) = restored.schematic.as_mut() {
            sch.extras.used_designators = used;
        }
    }
    if (&plot, &ipc, &zone) != (&now.0, &now.1, &now.2) {
        let d = restored.drawings.get_or_insert_with(Default::default);
        (d.plot_params, d.ipc2581_bom, (d.zone_defaults, d.zone_defaults_locked)) = (plot, ipc, zone);
    }
    if bom != now.3 {
        if let Some(sch) = restored.schematic.as_mut() {
            let project = sch.extras.project_schematic.get_or_insert_with(Default::default);
            for (key, value) in BOM_VIEW_KEYS.into_iter().zip(bom) {
                match value {
                    Some(v) => {
                        project.insert(key.into(), v);
                    }
                    None => {
                        project.remove(key);
                    }
                }
            }
        }
    }
    restored
}

/// Undo/redo history: two stacks of whole-design snapshots, under the
/// board's own directory. Small on purpose (see the task notes this was
/// written from): no diffing, no branching redo tree, just two stacks of
/// files named by a monotonic nanosecond timestamp so "latest" is a
/// lexical (and numeric) max with no separate counter to maintain. Each
/// file's name also carries the `Domain` the command that produced it
/// belonged to (`<timestamp>.<pcb|schematic>.json`) -- a purely additive
/// tag on top of the same one-file-per-edit scheme, not a second stack:
/// see `undo`/`redo`'s own doc for what it is used for and GAPS.md #15
/// for the bug this exists to fix (Ctrl+Z on the Schematic tab silently
/// undoing the last *PCB* edit).
fn history_root(dir: &Path) -> PathBuf {
    dir.join(".history")
}
fn undo_dir(dir: &Path) -> PathBuf {
    history_root(dir).join("undo")
}
fn redo_dir(dir: &Path) -> PathBuf {
    history_root(dir).join("redo")
}

fn domain_tag(d: Domain) -> &'static str {
    match d {
        Domain::Pcb => "pcb",
        Domain::Schematic => "schematic",
        Domain::FootprintEditor => "footprint_editor",
        Domain::SymbolEditor => "symbol_editor",
    }
}

/// The tag of a whole-design step (an outside edit of `design.json`):
/// it matches every undo scope and always restores the whole design.
const FILE_TAG: &str = "file";

/// The tag of a step that changed both editors' halves of the design at once (`Cmd::spans_both_editors`: a rename of a part moves the schematic's symbol and the
/// board's footprint). Undone from the PCB tab or the schematic tab alike, and takes back both halves ([`restore_both`]); the library editors keep their own history.
const BOTH_TAG: &str = "both";

/// The tag a command's step is kept under: `pcb`, `schematic`, `both`, `footprint_editor` or `symbol_editor` (the studio's `/api/cmd` reply says it, so the page knows
/// which editor's content a command modified: `IsContentModified`).
pub(crate) fn step_tag(cmd: &Cmd) -> &'static str {
    snapshot_tag(cmd)
}

/// The tag a command's step is kept under.
fn snapshot_tag(cmd: &Cmd) -> &'static str {
    if cmd.spans_both_editors() {
        BOTH_TAG
    } else {
        domain_tag(cmd.domain())
    }
}

/// Push a snapshot named `<timestamp>.<tag>.json`, with its author (`ui`,
/// `agent`, `file`, ...) in a `<timestamp>.<tag>.by` sidecar.
fn push_snapshot_tagged(stack_dir: &Path, design: &eda_model::ir::Design, tag: &str, by: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(stack_dir)?;
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let s = serde_json::to_string(design).unwrap_or_default();
    std::fs::write(stack_dir.join(format!("{t:020}.{tag}.by")), by)?;
    std::fs::write(stack_dir.join(format!("{t:020}.{tag}.json")), s)
}

/// One popped history step.
struct Snapshot {
    /// `None` for a `file` step (whole design).
    domain: Option<Domain>,
    tag: String,
    by: String,
    design: eda_model::ir::Design,
}

/// The most recent snapshot on the stack, removed from it -- the most
/// recent *overall* when `scope` is `None` (every CLI call site: `eda
/// board undo`/`redo` have no notion of "tab" to scope by, so they keep
/// exactly the single-timeline behavior this had before `Domain` existed),
/// or the most recent whose own tag matches `scope` otherwise (every
/// studio HTTP call site, scoped to whichever tab issued the request).
/// Scoping never removes a *different*-domain entry sitting more recently
/// on the stack -- it is left exactly where it is, for a later undo of
/// *that* domain to find.
fn pop_snapshot(stack_dir: &Path, scope: Option<Domain>) -> Option<Snapshot> {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(stack_dir)
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .collect();
    entries.sort();
    let matches = |p: &Path| -> Option<Option<Domain>> {
        let name = p.file_stem()?.to_str()?; // "<timestamp>.<tag>"
        let tag = name.rsplit('.').next()?;
        let domain = match tag {
            // A whole-design step matches the board's own scopes; the
            // library editors keep their own local history, as in KiCad.
            FILE_TAG => return (!matches!(scope, Some(Domain::FootprintEditor | Domain::SymbolEditor))).then_some(None),
            // both editors' halves: found from the PCB tab and from the schematic tab
            BOTH_TAG => return (!matches!(scope, Some(Domain::FootprintEditor | Domain::SymbolEditor))).then_some(None),
            "schematic" => Domain::Schematic,
            "footprint_editor" => Domain::FootprintEditor,
            "symbol_editor" => Domain::SymbolEditor,
            _ => Domain::Pcb,
        };
        (scope.is_none() || scope == Some(domain)).then_some(Some(domain))
    };
    let (idx, domain) = entries.iter().enumerate().rev().find_map(|(i, p)| matches(p).map(|d| (i, d)))?;
    let path = entries.remove(idx);
    let design = std::fs::read_to_string(&path).ok().and_then(|s| serde_json::from_str(&s).ok())?;
    let by_path = path.with_extension("by");
    let by = std::fs::read_to_string(&by_path).unwrap_or_else(|_| "?".into());
    let tag = path.file_stem().and_then(|n| n.to_str()).and_then(|n| n.rsplit('.').next()).unwrap_or("pcb").to_string();
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(&by_path);
    Some(Snapshot { domain, tag, by, design })
}

/// `EDA_BASE_FRAME::ClearUndoRedoList` of a library editor: a symbol or footprint loaded into it starts with no history -- KiCad's
/// `SYMBOL_EDIT_FRAME::LoadSymbol` / `LoadOneLibrarySymbolAux` / `emptyScreen` and `FOOTPRINT_EDIT_FRAME`'s `LoadFootprintFromLibrary` (load_select_footprint.cpp)
/// clear it -- so Ctrl+Z there never reaches the symbol or footprint shown before, nor its opening or making (UI-LEFT-2 YY8's click-through: six undos of
/// six edits went on into the symbol opened before). Only that editor's own steps go; the board's, the schematic's and the whole-design ones stay.
pub(crate) fn clear_editor_history(dir: &Path, scope: Domain) {
    if !matches!(scope, Domain::SymbolEditor | Domain::FootprintEditor) {
        return;
    }
    let _lock = lock(dir);
    let tag = domain_tag(scope);
    for stack in [undo_dir(dir), redo_dir(dir)] {
        let Ok(entries) = std::fs::read_dir(&stack) else { continue };
        for p in entries.filter_map(|e| e.ok()).map(|e| e.path()) {
            let own = p.file_stem().and_then(|n| n.to_str()).and_then(|n| n.rsplit('.').next()) == Some(tag);
            if own && p.extension().is_some_and(|e| e == "json" || e == "by") {
                let _ = std::fs::remove_file(&p);
            }
        }
    }
}

fn clear_dir(stack_dir: &Path) {
    let _ = std::fs::remove_dir_all(stack_dir);
}

/// `PCB_EDIT_FRAME::ClearUndoRedoList()` after Board Setup deleted the items of removed layers (`PANEL_SETUP_LAYERS::TransferDataFromWindow`: "Undo state may have
/// copies of pointers deleted above"): no step of the board editor is left to undo or redo, so nothing brings the deleted items back and the question's "...cannot be
/// undone." holds. KiCad's list is the board editor's own; the schematic editor and the library editors keep theirs. Here the history is one pair of stacks with a tag
/// per step, so the steps that would restore the board go: the board's (`pcb`) and the whole-design ones (`file`, an outside edit of `design.json`). A step that
/// changed both editors' halves (`both`) keeps its schematic half -- KiCad made that edit as one commit in each frame -- and is kept as a `schematic` step.
fn clear_board_history(dir: &Path) {
    for stack in [undo_dir(dir), redo_dir(dir)] {
        let Ok(entries) = std::fs::read_dir(&stack) else { continue };
        for path in entries.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "json")) {
            let Some(stem) = path.file_stem().and_then(|n| n.to_str()).map(str::to_string) else { continue };
            let Some((stamp, tag)) = stem.rsplit_once('.') else { continue };
            let by = path.with_extension("by");
            match tag {
                "schematic" | "footprint_editor" | "symbol_editor" => {}
                BOTH_TAG => {
                    let _ = std::fs::rename(&by, stack.join(format!("{stamp}.schematic.by")));
                    let _ = std::fs::rename(&path, stack.join(format!("{stamp}.schematic.json")));
                }
                _ => {
                    let _ = std::fs::remove_file(&path);
                    let _ = std::fs::remove_file(&by);
                }
            }
        }
    }
}

/// The Schematic scope's undo also follows the symbol library's published entries. Update Symbol(s) (`SchCmd::UpdateLibrarySymbols`) is run from the
/// schematic but flips `LibrarySymbol::published` in the symbol library, which the Schematic scope does not otherwise restore -- so the edit could
/// never be undone: the flags come from the snapshot (a symbol the snapshot does not have keeps its own), never the symbols' own edits.
///
/// A schematic command can also ADD published entries: a paste brings the symbols of its fragment, and placing a symbol of an installed library keeps
/// its definition (`Cmd::EmbedLibSymbol`). Undo takes those back with the command: a published entry the snapshot lacks goes when nothing in the
/// restored schematic (`used`: the `lib_id`s of its symbols, on every sheet) draws from it; and redo, whose snapshot has it, puts it back.
fn follow_published(
    mut library: Option<eda_model::ir::SymbolLibrarySection>,
    snapshot: Option<&eda_model::ir::SymbolLibrarySection>,
    used: &std::collections::BTreeSet<String>,
) -> Option<eda_model::ir::SymbolLibrarySection> {
    if let (Some(lib), Some(snap)) = (library.as_mut(), snapshot) {
        for sym in lib.symbols.iter_mut() {
            if let Some(old) = snap.by_lib_id(&sym.lib_id) {
                sym.published = old.published;
            }
        }
    }
    if let Some(lib) = library.as_mut() {
        lib.symbols.retain(|s| !(s.published && !used.contains(&s.lib_id) && snapshot.is_none_or(|snap| snap.by_lib_id(&s.lib_id).is_none())));
    }
    if let Some(snap) = snapshot {
        for sym in snap.symbols.iter().filter(|s| s.published && used.contains(&s.lib_id)) {
            let lib = library.get_or_insert_with(Default::default);
            if lib.by_lib_id(&sym.lib_id).is_none() {
                lib.symbols.push(sym.clone());
                lib.symbols.sort_by(|a, b| a.lib_id.cmp(&b.lib_id));
            }
        }
    }
    // A library the schematic command made out of nothing is none again.
    if snapshot.is_none() && library.as_ref().is_some_and(|l| l.symbols.is_empty()) {
        library = None;
    }
    library
}

/// The `lib_id` of every symbol and power symbol on every sheet of the schematic.
fn schematic_lib_ids(root: Option<&eda_model::ir::SchematicSection>, sheets: Option<&std::collections::BTreeMap<String, eda_model::ir::SchematicSection>>) -> std::collections::BTreeSet<String> {
    root.into_iter().chain(sheets.into_iter().flat_map(|c| c.values())).flat_map(|sch| sch.symbols.iter().map(|s| s.lib_id.clone()).chain(sch.power_symbols.iter().map(|p| p.lib_id.clone()))).collect()
}

/// Overlay `scope`'s own half of `snapshot` onto `current`, leaving
/// everything else untouched -- `None` is a full restore (the original,
/// single-timeline undo/redo behavior: `snapshot` replaces `current`
/// outright), `Some(Schematic)` touches only `schematic`, `Some(Pcb)`
/// touches everything *except* `schematic`. Symmetric: the exact same
/// function reconstructs the pre-undo state in `redo`, by swapping which
/// side is "current" and which is "the snapshot" -- see that pair's own
/// doc for why this is the whole fix for GAPS.md #15 rather than two
/// independent undo stacks.
fn restore_domain(current: eda_model::ir::Design, snapshot: eda_model::ir::Design, scope: Option<Domain>) -> eda_model::ir::Design {
    match scope {
        None => snapshot,
        Some(Domain::Schematic) => {
            let used = schematic_lib_ids(snapshot.schematic.as_ref(), snapshot.sheet_contents.as_ref());
            let symbol_library = follow_published(current.symbol_library, snapshot.symbol_library.as_ref(), &used);
            // The sheets' own content (`sheet_contents`) is schematic too: an edit inside a sheet is undone with the root.
            // The project's bus aliases are the schematic's too (Schematic Setup > Bus Alias Definitions, Import Sheet).
            eda_model::ir::Design { schematic: snapshot.schematic, sheet_contents: snapshot.sheet_contents, nets: snapshot.nets, symbol_library, bus_aliases: snapshot.bus_aliases, ..current }
        }
        // GAPS.md #8: the Footprint Editor's own scope touches only
        // `footprint_library`, same reasoning `Schematic`'s own arm
        // documents -- an undo on that tab must never revert a PCB edit
        // (or vice versa), which is also why `Pcb`'s arm below now
        // excludes `footprint_library` from what it restores too.
        Some(Domain::FootprintEditor) => eda_model::ir::Design { footprint_library: snapshot.footprint_library, ..current },
        // The Symbol Editor tab's own scope, same independence
        // `FootprintEditor`'s own arm documents.
        Some(Domain::SymbolEditor) => eda_model::ir::Design { symbol_library: snapshot.symbol_library, ..current },
        Some(Domain::Pcb) => eda_model::ir::Design { schematic: current.schematic, sheet_contents: current.sheet_contents, nets: current.nets, footprint_library: current.footprint_library, symbol_library: current.symbol_library, bus_aliases: current.bus_aliases, ..snapshot },
    }
}

/// The design with a [`BOTH_TAG`] step taken back (or brought back, for redo): the board's half and the schematic's half of `snapshot` over `current`.
/// The libraries of the Footprint Editor are not part of it.
fn restore_both(current: eda_model::ir::Design, snapshot: eda_model::ir::Design) -> eda_model::ir::Design {
    let board = restore_domain(current, snapshot.clone(), Some(Domain::Pcb));
    restore_domain(board, snapshot, Some(Domain::Schematic))
}

/// `eda board undo` (CLI, `scope: None`) or `POST /api/undo` (studio UI,
/// `scope: Some(state.tab)`): back to the state before the last edit --
/// the last edit *of any kind* for the CLI (unchanged from before
/// `Domain` existed), or the last edit *in that tab's own editor* for the
/// UI, so Ctrl+Z on the Schematic tab with nothing drawn there yet is
/// correctly "nothing to undo" instead of reverting whatever was last
/// done on the PCB tab (GAPS.md #15). A `Some(Pcb)` undo still reverts
/// routing the same way an unscoped one always did -- if the edit being
/// undone was itself a route, undo removes the routing along with it.
pub(crate) fn undo(dir: &Path, by: &str, scope: Option<Domain>) -> Result<String, Vec<CheckResult>> {
    let _lock = lock(dir);
    carry::settle_locked(dir);
    sync_external_edits_locked(dir);
    let (_, current, _) = load(dir)?;
    let Some(snap) = pop_snapshot(&undo_dir(dir), scope) else {
        let msg = "nothing to undo".to_string();
        log_activity(dir, by, "undo", false, &msg);
        return Err(fail("board_no_undo", "undo", msg));
    };
    let _ = push_snapshot_tagged(&redo_dir(dir), &current, &snap.tag, &snap.by);
    // A whole-design (`file`) step restores everything, whatever the scope; one that changed both editors' halves restores both.
    let kept = (snap.tag != FILE_TAG).then(|| outside_history_of(&current));
    let restored = if snap.tag == BOTH_TAG { restore_both(current, snap.design) } else { restore_domain(current, snap.design, if snap.domain.is_none() { None } else { scope }) };
    let restored = match kept {
        Some(kept) => keep_outside_history(kept, restored),
        None => restored,
    };
    save(dir, &restored)?;
    let msg = format!("undo: reverted the last edit (by {})", snap.by);
    log_activity(dir, by, "undo", true, &msg);
    Ok(msg)
}

/// KiCad's `APPEND_UNDO` for the router: the edit just made becomes part of the PCB edit before it, so one undo steps back over both
/// (`ROUTER_TOOL::routerContinueFromEnd`: "We want the next router commit to be one undo at the UI layer"). The newest PCB entry of the
/// undo stack -- the pre-edit snapshot [`step`] pushed for the edit just made -- is dropped; the one under it, from before the first
/// of the two, stays. Call it only after a [`step`] that succeeded.
pub(crate) fn append_to_previous_undo(dir: &Path) {
    let _lock = lock(dir);
    let _ = pop_snapshot(&undo_dir(dir), Some(Domain::Pcb));
}

/// `eda board redo` / `POST /api/redo` -- see `undo`'s own doc; `scope`
/// means the same thing here. Anything undone is invalidated the moment a
/// new edit happens (`step` clears the whole redo stack, not just one
/// domain's -- see its own doc comment), same as any other undo/redo
/// stack.
pub(crate) fn redo(dir: &Path, by: &str, scope: Option<Domain>) -> Result<String, Vec<CheckResult>> {
    let _lock = lock(dir);
    carry::settle_locked(dir);
    sync_external_edits_locked(dir);
    let (_, current, _) = load(dir)?;
    let Some(snap) = pop_snapshot(&redo_dir(dir), scope) else {
        let msg = "nothing to redo".to_string();
        log_activity(dir, by, "redo", false, &msg);
        return Err(fail("board_no_redo", "redo", msg));
    };
    let _ = push_snapshot_tagged(&undo_dir(dir), &current, &snap.tag, &snap.by);
    // A whole-design (`file`) step restores everything, whatever the scope; one that changed both editors' halves restores both.
    let kept = (snap.tag != FILE_TAG).then(|| outside_history_of(&current));
    let restored = if snap.tag == BOTH_TAG { restore_both(current, snap.design) } else { restore_domain(current, snap.design, if snap.domain.is_none() { None } else { scope }) };
    let restored = match kept {
        Some(kept) => keep_outside_history(kept, restored),
        None => restored,
    };
    save(dir, &restored)?;
    let msg = format!("redo: re-applied the undone edit (by {})", snap.by);
    log_activity(dir, by, "redo", true, &msg);
    Ok(msg)
}

/// Every in-process gate result that bears on this board right now: the
/// placement gates `Board::checks` already runs, plus the routing gates when
/// there is any routing to judge. A hand-added track or via goes through
/// `check_routing` exactly like the router's own output does -- same
/// clearance test, same wrong-net test, same function.
///
/// These are cheap (microseconds to milliseconds), so every edit counts them
/// before and after. KiCad's own gates (courtyard overlap, copper-to-edge
/// clearance) are kicad-cli's and cost seconds, so only the judges ask for
/// them: [`judged_checks`], `eda board check`, and `--strict`.
fn all_checks(board: &Board, model: &ConstraintModel) -> Vec<CheckResult> {
    let mut out = board.checks();
    if board.design().routing.is_some() {
        out.extend(eda_gates::check_routing(board.design(), model));
    }
    out
}

/// [`all_checks`] plus KiCad's gates, from one kicad-cli DRC run on the
/// board as it is.
fn judged_checks(board: &Board, model: &ConstraintModel) -> Vec<CheckResult> {
    let mut out = all_checks(board, model);
    out.extend(eda_gates::kicad::check(board.design(), model));
    out
}

fn failures_in(checks: &[CheckResult]) -> usize {
    checks.iter().filter(|c| matches!(c.status, CheckStatus::Fail)).count()
}

fn all_failures(board: &Board, model: &ConstraintModel) -> usize {
    failures_in(&all_checks(board, model))
}

/// [`step_carrying`]'s work: the command applied, judged and saved. Answers the summary and the history tag of the step -- that of the command as it was applied
/// (the studio's server may have added to it, e.g. the exchange of a footprint a symbol's Footprint field names), so a step that changed both editors' halves of the
/// design is undone as one.
fn step_quiet(dir: &Path, cmd: &Cmd, strictness: Strictness, baseline: Option<eda_model::ir::Design>) -> Result<(String, &'static str), Vec<CheckResult>> {
    let (meta, mut design, mut model) = load(dir)?;
    // A symbol or footprint out of a library of the library tables goes in with its definition (`crate::library_place`).
    let with_definitions = crate::library_place::with_installed_definitions(dir, cmd, &design, &model)?;
    let cmd = with_definitions.as_ref().unwrap_or(cmd);
    // The Footprint Editor opening a library's footprint the design has no copy of: the library's file goes in with the open (`crate::library_place`).
    let with_opened = crate::library_place::with_opened_footprint(dir, cmd, &design)?;
    let cmd = with_opened.as_ref().unwrap_or(cmd);
    // ... and the Symbol Editor opening a library's symbol the design has no copy of: the library's symbol goes in with the open.
    let with_opened_symbol = crate::library_place::with_opened_symbol(dir, cmd, &design)?;
    let cmd = with_opened_symbol.as_ref().unwrap_or(cmd);
    // ... and Delete, Rename and New Footprint of a library's item with what the library holds (`crate::library_buffer`, UI-LEFT-2 LL1, LL2).
    let with_library_items = crate::library_buffer::with_library_items(dir, cmd, &design)?;
    let cmd = with_library_items.as_ref().unwrap_or(cmd);
    let tag = snapshot_tag(cmd);
    // A schematic file imported as a sheet is read here, into the command (`crate::sheet_import`).
    let with_file = crate::sheet_import::with_loaded_file(cmd, dir)?;
    let cmd = with_file.as_ref().unwrap_or(cmd);
    // Collect and Embed 3D Models: the model files the footprints name are read here, into the command (`crate::embedded_api`).
    let with_models = crate::embedded_api::with_collected_models(cmd, dir, &design, &model)?;
    let cmd = with_models.as_ref().unwrap_or(cmd);
    // The Embedded Files panel's OK with "Embed fonts" ticked: the files of the fonts the board's texts use are read here, into the command (`crate::embedded_api`).
    let with_fonts = crate::embedded_api::with_text_fonts(cmd, &design, &model);
    let cmd = with_fonts.as_ref().unwrap_or(cmd);
    // KiCad 10's via stitching: the vias a `set_via_stitch` leaves out are placed here, from the zone fills (`crate::via_stitch_api`).
    let with_vias = crate::via_stitch_api::with_planned_vias(cmd, dir, &design, &model, meta.snap_nm, meta.spacing_nm);
    let cmd = with_vias.as_ref().unwrap_or(cmd);
    // Repeat Layout judges a barcode by its polygon: the board's barcodes plotted by kicad-cli are put into the command here (`crate::barcode_api`, UI-LEFT-2 PP22).
    let with_barcodes = crate::barcode_api::with_barcode_shapes(cmd, dir, &design, &model);
    let cmd = with_barcodes.as_ref().unwrap_or(cmd);
    // Draw Via's check measures a barcode by its polygon too (`VIA_PLACER::checkDRCViolation`, UI-LEFT-3 P3-32).
    let with_via_barcodes = crate::barcode_api::with_via_barcode_shapes(cmd, dir, &design, &model);
    let cmd = with_via_barcodes.as_ref().unwrap_or(cmd);
    // A board imported from another EDA format brings a model of its own: the file the command names is written before it runs (`crate::import_foreign`).
    crate::import_foreign::prepare_board(cmd, dir)?;
    // The studio shows a board with no stored schematic as the one derived
    // from its intent; the first schematic edit stores that derived one, so
    // editing what is on screen works (an undo goes back to "none stored").
    // (A batch that edits the board first and then a symbol -- Footprint Properties' new Value or Reference, UI-LEFT P14 -- edits the schematic too.)
    let edits_schematic = |c: &Cmd| -> bool {
        fn any(c: &Cmd) -> bool {
            match c {
                Cmd::Batch { cmds } => cmds.iter().any(any),
                c => c.domain() == Domain::Schematic,
            }
        }
        any(c)
    };
    if edits_schematic(cmd) && design.schematic.is_none() {
        // The schematic the studio shows -- module sheets for a design of more than one module -- so the edit lands on what is on
        // screen, in whichever sheet the command names.
        let derived = derived_schematic(&design, &model)?;
        design.schematic = derived.schematic;
        design.sheet_contents = derived.sheet_contents;
    }
    // What the nets were drawn as before the command, for a command that can change what is connected (`reconcile_schematic`).
    let drawn_before = (cmd.domain() == Domain::Schematic && cmd.edits_connectivity()).then(|| {
        let mut before = design.clone();
        // A schematic that replaces the drawing is traced against nothing: every net of the new drawing is a net the command made.
        if cmd.replaces_schematic() {
            before.schematic = None;
            before.sheet_contents = None;
        }
        before
    });
    // The zones' fills, which the teardrop update reads (`areItemsInSameZone`, UI-LEFT-3 P3-5): loaded only for a board that can have a teardrop.
    let zone_copper = || eda_connectivity::teardrop::teardrops_possible(&design).then(|| eda_kicad::zone_fills::load(dir).map(|f| f.copper(&design))).flatten();
    let fills = zone_copper();
    let mut board = Board::new(design, &model, meta.snap_nm, meta.spacing_nm).with_zone_copper(fills.clone());
    // Reorganizing into sheets draws the design's nets anew: let it give a net back the name the intent declared for it.
    if matches!(cmd, Cmd::ReorganizeSheets) {
        if let Some(intent) = std::fs::read_to_string(&meta.intent).ok().and_then(|t| serde_yaml::from_str::<ConstraintModel>(&t).ok()) {
            board = board.with_intent_nets(intent.nets);
        }
    }
    let before = all_failures(&board, &model);
    let was = board.fork();
    // What the gates compare the result with: the board as it is, or -- for the drop of a carried placement -- the design its step began from, with the model
    // that design makes (`step_carrying`'s `baseline`).
    let baseline_model = baseline.as_ref().and_then(|d| build_model(dir, &meta, d).ok());
    let baseline_board = baseline.zip(baseline_model.as_ref()).map(|(d, m)| (Board::new(d, m, meta.snap_nm, meta.spacing_nm), m));
    let (judged_before, judged_was, judged_was_model): (usize, &Board, &ConstraintModel) = match &baseline_board {
        Some((b, m)) => (all_failures(b, m), b, m),
        None => (before, &was, &model),
    };

    // A refused command is not a crash: it is an answer. The caller
    // asked whether this move is possible and the gates said no, with a
    // reason -- which is exactly the signal a decision layer needs.
    board.apply(cmd)?;

    // A command that made footprints of its own (Duplicate, Paste) added parts the model loaded before it ran has not heard of;
    // the board that results is judged against a model that has them, as the next load will have.
    let board_parts = |d: &eda_model::ir::Design| d.drawings.as_ref().map(|dr| (dr.board_parts.clone(), dr.board_nets.clone())).unwrap_or_default();
    // Likewise a pad edit changes the footprint its part has (`fold_footprint_edits`).
    let pad_edits = |d: &eda_model::ir::Design| d.drawings.as_ref().map(|dr| dr.footprint_edits.iter().map(|e| (e.id.clone(), e.pads.clone(), e.models3d.clone())).collect::<Vec<_>>()).unwrap_or_default();
    // A rename moves the intent's part under a new reference and an exchange puts a part on another footprint: the model is built again for the design that
    // results, as the next load will build it.
    let renames = |d: &eda_model::ir::Design| d.drawings.as_ref().map(|dr| (dr.renamed_parts.clone(), dr.footprint_assignments.clone(), dr.net_renames.clone(), dr.imported_netlist.clone())).unwrap_or_default();
    let intent_file = |d: &eda_model::ir::Design| d.drawings.as_ref().and_then(|dr| dr.intent_file.clone());
    // A new stackup (Board Setup's, or the copper layers a placed design block grows, `AppendBoard`'s `SetCopperLayerCount`): the copper is judged on the layers that result.
    let stackup = |d: &eda_model::ir::Design| d.drawings.as_ref().and_then(|dr| dr.rules.as_ref()).and_then(|r| r.stackup.clone());
    let refolded: Option<ConstraintModel> = if renames(board.design()) != renames(was.design()) || intent_file(board.design()) != intent_file(was.design()) || stackup(board.design()) != stackup(was.design()) {
        build_model(dir, &meta, board.design()).ok()
    } else {
        (board_parts(board.design()) != board_parts(was.design()) || pad_edits(board.design()) != pad_edits(was.design())).then(|| {
            let mut m = model.clone();
            fold_board_parts(board.design(), &mut m);
            fold_footprint_edits(board.design(), &mut m);
            m
        })
    };
    let judged: &ConstraintModel = refolded.as_ref().unwrap_or(&model);
    let mut board = if refolded.is_some() { Board::new(board.design().clone(), judged, meta.snap_nm, meta.spacing_nm).with_zone_copper(fills) } else { board };
    // KiCad 10's drill charts report the board, so a command that changed a hole has made them wrong: they are built again in the same step (`OnModify`'s
    // `RefreshGeneratedTables`), against the board as the command left it -- the model with the footprints a Paste, a pad edit or a new board brought (`refolded`).
    board.refresh_drill_charts();
    // The teardrops of a pad the command reshaped, on the pad as the model now has it (`teardrop_upkeep.rs`; the command's own update saw the old model).
    if refolded.is_some() {
        board.refresh_teardrops(cmd, &model);
    }

    let after = all_failures(&board, judged);
    eda_ops::episode::record(&was, &model, cmd, before, after, 0);

    // An import (File > Import > Non-KiCad ...) is not a move: the file is what it is, and the gates do not refuse it.
    if strictness != Strictness::Off && after > judged_before && !cmd.replaces_board() && !cmd.replaces_schematic() && !cmd.adds_only_rule_areas() && !cmd.imports_session() {
        let before = judged_before;
        let new: Vec<String> = all_checks(&board, judged)
            .iter()
            .filter(|c| matches!(c.status, eda_model::CheckStatus::Fail))
            .filter(|c| !all_checks(judged_was, judged_was_model).iter().any(|w| w.check == c.check && w.location == c.location && matches!(w.status, eda_model::CheckStatus::Fail)))
            .map(|c| format!("{} @ {}", c.check, c.location.clone().unwrap_or_default()))
            .collect();
        return Err(fail(
            "board_worse",
            &cmd.subjects().join(","),
            format!("that move takes the board from {before} failure(s) to {after} ({}); refused because --strict", new.join("; ")),
        ));
    }
    if strictness == Strictness::Judged && !cmd.replaces_board() && !cmd.replaces_schematic() && !cmd.adds_only_rule_areas() && !cmd.imports_session() {
        // `--strict` from the CLI also judges with KiCad's own gates: one
        // kicad-cli run on each side of the move.
        if eda_kicad_engine::find_cli().is_none() {
            return Err(fail("kicad_cli_missing", "kicad-cli", "--strict judges a move with KiCad's own gates (courtyard overlap, edge clearance), which need kicad-cli; set EDA_KICAD_CLI or install KiCad"));
        }
        let was_all = judged_checks(&was, &model);
        let now_all = judged_checks(&board, judged);
        let (strict_before, strict_after) = (failures_in(&was_all), failures_in(&now_all));
        if strict_after > strict_before {
            let new: Vec<String> = now_all
                .iter()
                .filter(|c| matches!(c.status, CheckStatus::Fail))
                .filter(|c| !was_all.iter().any(|w| w.check == c.check && w.location == c.location && matches!(w.status, CheckStatus::Fail)))
                .map(|c| format!("{} @ {}", c.check, c.location.clone().unwrap_or_default()))
                .collect();
            return Err(fail(
                "board_worse",
                &cmd.subjects().join(","),
                format!("that move takes the board from {strict_before} failure(s) to {strict_after} ({}); refused because --strict", new.join("; ")),
            ));
        }
    }

    // the courtyard conflicts of the footprints the command moved, reported and not refused (KiCad's move tool shows them: `DRC_INTERACTIVE_COURTYARD_CLEARANCE`)
    let moved = cmd.moved_footprints();
    if !moved.is_empty() {
        eda_ops::notice::note_courtyard_overlaps(board.courtyard_overlaps(&moved));
    }
    let (done, placed, failures) = progress(&board, judged);
    let n_parts = judged.parts.len();
    let mut design = board.design().clone();
    // `board` borrows the model for its whole lifetime (pad/pin lookups,
    // decoupling pairs); `reconcile_schematic` below needs `model` back
    // mutably (a brand-new symbol can add a `Part` nothing else has heard
    // of yet), so this drop makes that borrow's end explicit rather than
    // relying on NLL to notice `board` is never read again.
    drop(board);
    // No command takes the routing with it (bug C: placing, moving, turning, flipping or swapping one part used to delete every track, via and zone).
    // KiCad never deletes copper when a footprint is added, moved, rotated, flipped or swapped (`EDIT_TOOL::Move` / `Rotate` / `Flip` / `Swap`,
    // `BOARD_EDITOR_CONTROL::PlaceFootprint`, `BOARD_NETLIST_UPDATER::addNewFootprint`): a connection the move breaks becomes unrouted, and the ratsnest and
    // DRC report it.
    // Schematic connectivity only needs retracing after a schematic edit
    // -- see `reconcile_schematic`'s own doc on why this is the entire
    // "one netlist" mechanism and why it never touches a PCB-only board.
    if cmd.domain() == Domain::Schematic {
        let nets_before = model.nets.clone();
        reconcile_schematic(&mut design, &mut model, drawn_before.as_ref());
        // A net the command left with the same pins under another name (Reorganize into Module Sheets draws the nets anew) keeps its copper.
        if let Some(after) = design.nets.clone() {
            crate::net_names::follow_renames(&mut design, &nets_before, &after);
        }
    }
    save(dir, &design)?;
    let summary = format!(
        "{}: {placed}/{} placed ({:.0}%), {failures} failure(s){}",
        cmd_name(cmd),
        n_parts,
        done * 100.0,
        match after as i64 - before as i64 {
            0 => String::new(),
            d if d < 0 => format!(", {} closed", -d),
            d => format!(", {d} opened"),
        },
    );
    Ok((summary, tag))
}

/// Who the activity log says issued a CLI command: `EDA_ACTOR`, so a
/// model driving the CLI shows up as itself, or plain "cli".
fn actor() -> String {
    std::env::var("EDA_ACTOR").ok().filter(|a| !a.is_empty()).unwrap_or_else(|| "cli".into())
}

/// The failures' messages, one line. A sentence several failures share is said once, with how many said it: a board with 200 tracks on a net its netlist lacks
/// refuses with 200 copies of the same message, and a dialog showing all of them is a wall of text nobody reads (`message (x200)`).
pub(crate) fn reasons(e: &[CheckResult]) -> String {
    let mut said: Vec<(String, usize)> = Vec::new();
    let mut index: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for c in e {
        let message = c.hint.clone().unwrap_or_else(|| c.check.clone());
        match index.get(&message) {
            Some(&i) => said[i].1 += 1,
            None => {
                index.insert(message.clone(), said.len());
                said.push((message, 1));
            }
        }
    }
    said.into_iter().map(|(m, n)| if n > 1 { format!("{m} (x{n})") } else { m }).collect::<Vec<_>>().join("; ")
}

/// Append what was done, by whom, to the board's `activity.jsonl`.
pub(crate) fn log_activity(dir: &Path, by: &str, line: &str, ok: bool, message: &str) {
    use std::io::Write;
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    let entry = serde_json::json!({ "t": t as u64, "by": by, "cmd": line, "ok": ok, "message": message });
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("activity.jsonl")) {
        let _ = writeln!(f, "{entry}");
    }
}

/// The command as it would be typed after `eda board`.
fn cmd_line(c: &Cmd) -> String {
    let mm = |v: Nm| format!("{:.2}", eda_model::units::to_mm(v));
    let pts = |pts: &[Point]| pts.iter().map(|p| format!("{},{}", mm(p.x), mm(p.y))).collect::<Vec<_>>().join(" ");
    match c {
        Cmd::Place { part, anchor, side } => format!("place {part} --near {anchor} --side {}", side.as_str()),
        Cmd::PlaceEdge { part, edge, fraction } => format!("place {part} --edge {} --along {fraction}", edge.as_str()),
        Cmd::PlaceRegion { part, region } => format!("place {part} --region {}", region.as_str()),
        Cmd::PlaceAt { part, x, y } => format!("place {part} --at {},{}", mm(*x), mm(*y)),
        Cmd::MoveTo { part, x, y } => format!("move {part} --to {},{}", mm(*x), mm(*y)),
        Cmd::Nudge { part, dir, steps } => format!("move {part} --dir {} --steps {steps}", dir.as_str()),
        Cmd::Rotate { part, quarter_turns } => format!("rotate {part} --quarters {quarter_turns}"),
        Cmd::Swap { a, b } => format!("swap {a} {b}"),
        Cmd::Rip { part } => format!("rip {part}"),
        Cmd::Flip { part } => format!("flip {part}"),
        Cmd::SetLabelSide { part, side } => format!("label-side {part} --side {side:?}"),
        Cmd::SetFootprintZoneConnection { part, zone_connection, clearance } => format!("footprint-zone-connection {part} --connection {zone_connection:?} --clearance {clearance:?}"),
        Cmd::SetPadZoneOverrides { part, pad, zone_connection, thermal_gap, thermal_spoke_width, thermal_spoke_angle_mdeg, clearance } => {
            format!("pad-zone-overrides {part}.{pad} --connection {zone_connection:?} --gap {thermal_gap:?} --spoke-width {thermal_spoke_width:?} --spoke-angle {thermal_spoke_angle_mdeg:?} --clearance {clearance:?}")
        }

        Cmd::AddTrack { net, layer, width, pts: p } => format!("track add --net {net} --layer {layer} --width {} --pts \"{}\"", mm(*width), pts(p)),
        Cmd::DeleteTrack { id } => format!("track delete {id}"),
        Cmd::SetTrackWidth { id, width } => format!("track width {id} --width {}", mm(*width)),

        Cmd::AddVia { net, x, y, drill, diameter, from_layer, to_layer } => {
            format!("via add --net {net} --at {},{} --drill {} --dia {} --from {from_layer} --to-layer {to_layer}", mm(*x), mm(*y), mm(*drill), mm(*diameter))
        }
        Cmd::PlaceVia { net, x, y, drill, diameter, from_layer, to_layer, split_track, allow_drc_violations, hidden_layers, free, .. } => format!(
            "via place --net {net:?} --at {},{} --drill {} --dia {} --from {from_layer} --to-layer {to_layer}{}{}{}{}",
            mm(*x),
            mm(*y),
            mm(*drill),
            mm(*diameter),
            split_track.as_ref().map(|t| format!(" --split {t}")).unwrap_or_default(),
            if *allow_drc_violations { " --allow-drc" } else { "" },
            if hidden_layers.is_empty() { String::new() } else { format!(" --hidden {:?}", hidden_layers.join(" ")) },
            if *free { " --free" } else { "" },
        ),
        Cmd::DeleteVia { id } => format!("via delete {id}"),
        Cmd::MoveVia { id, x, y } => format!("via move {id} --to {},{}", mm(*x), mm(*y)),
        Cmd::EditVia { id, diameter, drill } => format!("via edit {id} --dia {} --drill {}", mm(*diameter), mm(*drill)),
        Cmd::SetTrackWidthPresets { widths } => format!("board-setup track-widths \"{}\"", widths.iter().map(|w| mm(*w)).collect::<Vec<_>>().join(" ")),
        Cmd::SetViaPresets { presets } => format!("board-setup via-sizes \"{}\"", presets.iter().map(|p| format!("{}/{}", mm(p.diameter), mm(p.drill))).collect::<Vec<_>>().join(" ")),
        Cmd::SetDiffPairPresets { presets } => format!("board-setup diff-pairs \"{}\"", presets.iter().map(|p| format!("{}/{}/{}", mm(p.width), mm(p.gap), mm(p.via_gap))).collect::<Vec<_>>().join(" ")),
        Cmd::SetViaStackPresets { presets } => format!("board-setup microvia-stacks ({} presets)", presets.len()),
        Cmd::EditTracksAndVias { ids, .. } => format!("global-edit tracks-and-vias {}", ids.join(" ")),

        Cmd::AddZone { net, layer, outline } => format!("zone add --net {net} --layer {layer} --pts \"{}\"", pts(outline)),
        Cmd::DeleteZone { id } => format!("zone delete {id}"),
        Cmd::EditZone { id, net, layer, clearance, min_thickness, priority, .. } => {
            format!("zone edit {id} --net {net} --layer {layer} --clearance {} --min-width {} --priority {priority}", mm(*clearance), mm(*min_thickness))
        }
        Cmd::SetZoneOutline { id, outline, .. } => format!("zone outline {id} --pts \"{}\"", pts(outline)),

        Cmd::AddShape { shape } => format!("shape add --kind {} --layer {}", shape_kind(shape), shape.layer()),
        Cmd::DeleteShape { id } => format!("shape delete {id}"),
        Cmd::MoveShape { id, dx, dy } => format!("shape move {id} --dx {} --dy {}", mm(*dx), mm(*dy)),
        Cmd::EditShape { id, layer, stroke_width, filled } => format!("shape edit {id} --layer {layer} --width {} --filled {filled}", mm(*stroke_width)),

        Cmd::AddText { text } | Cmd::PlaceText { text, .. } => format!("text add --content {:?} --at {},{} --layer {}", text.content, mm(text.at.x), mm(text.at.y), text.layer),
        Cmd::EditText { id, content, layer, .. } => format!("text edit {id} --content {content:?} --layer {layer}"),
        Cmd::DeleteText { id } => format!("text delete {id}"),
        Cmd::MoveText { id, x, y } => format!("text move {id} --to {},{}", mm(*x), mm(*y)),
        Cmd::EditTextAndGraphics { shape_ids, text_ids, dimension_ids, layer_defaults, footprint, .. } => {
            let fp = footprint.field_ids.len() + footprint.text_ids.len() + footprint.shape_ids.len();
            format!("global-edit text-and-graphics --shapes {} --texts {} --dimensions {}{}{}", shape_ids.len(), text_ids.len(), dimension_ids.len(), if fp > 0 { format!(" --footprint-items {fp}") } else { String::new() }, if *layer_defaults { " --layer-defaults" } else { "" })
        }
        Cmd::SetViaLayers { ids, edit } => format!("via-layers {}{}{}{}", ids.join(","), edit.kind.map(|k| format!(" --type {k:?}")).unwrap_or_default(), edit.from_layer.as_ref().map(|l| format!(" --from {l}")).unwrap_or_default(), edit.to_layer.as_ref().map(|l| format!(" --to {l}")).unwrap_or_default()),
        Cmd::RemoveUnusedPads { selected, vias, pads, remove, .. } => format!("remove-unused-pads {}{}{}{}", if *remove { "--remove" } else { "--restore" }, if *vias { " --vias" } else { "" }, if *pads { " --pads" } else { "" }, selected.as_ref().map(|s| format!(" --selected {}", s.len())).unwrap_or_default()),
        Cmd::SwapPadNets { ids, .. } => format!("swap-pad-nets {}", ids.join(" ")),
        Cmd::SwapGateNets { ids, target, .. } => format!("swap-gate-nets {}{}", ids.join(" "), target.as_ref().map(|t| format!(" --with {t}")).unwrap_or_default()),
        Cmd::TrackViaNets { ids, net, .. } => format!("track-via-nets {}{}", ids.join(" "), net.as_ref().map(|n| format!(" --net {n}")).unwrap_or_default()),
        Cmd::RenameNet { from, to } => format!("net rename {from:?} {to:?}"),
        Cmd::DeleteNets { names } => format!("net delete {}", names.iter().map(|n| format!("{n:?}")).collect::<Vec<_>>().join(" ")),
        Cmd::AddNet { name } => format!("net add {name:?}"),
        Cmd::SetTeardropSettings { .. } => "board-setup teardrops".to_string(),
        Cmd::AddAllTeardrops => "teardrops add-all".to_string(),
        Cmd::RemoveAllTeardrops => "teardrops remove-all".to_string(),
        Cmd::Group { ids } => format!("group {}", ids.join(" ")),
        Cmd::Ungroup { ids } => format!("ungroup {}", ids.join(" ")),
        Cmd::AddToGroup { group_id, ids } => format!("group add-to {group_id} {}", ids.join(" ")),
        Cmd::RemoveFromGroup { ids } => format!("group remove-from {}", ids.join(" ")),
        Cmd::EditGroup { id, name, member_ids, design_block } => format!("group edit {id} --name {name:?} --members {}{}", member_ids.join(" "), design_block.as_ref().map_or(String::new(), |b| format!(" --design-block {b:?}"))),
        Cmd::LinkDesignBlock { ids, block } => format!("design-block link {block} {}", ids.join(" ")),
        // no block: Append Board (`AppendBoard( .., nullptr )`)
        Cmd::PlaceDesignBlock { block, at, as_group, group_name, text } if block.is_empty() => format!("append-board --at {},{}{}{} ({} bytes of KiCad text)", mm(at.x), mm(at.y), if *as_group { " --group" } else { "" }, if group_name.is_empty() { String::new() } else { format!(" --group-name {group_name:?}") }, text.len()),
        Cmd::PlaceDesignBlock { block, at, as_group, group_name, text } => format!("design-block place {block} --at {},{}{}{} ({} bytes of KiCad text)", mm(at.x), mm(at.y), if *as_group { " --group" } else { "" }, if group_name.is_empty() { String::new() } else { format!(" --group-name {group_name:?}") }, text.len()),
        Cmd::CreateArray { ids, arrange, .. } => format!("array{} {}", if *arrange { " --arrange" } else { "" }, ids.join(" ")),
        Cmd::AddDimension { .. } => "dimension add".to_string(),
        Cmd::DeleteDimension { id } => format!("dimension delete {id}"),
        Cmd::MoveDimension { id, dx, dy } => format!("dimension move {id} --by {},{}", mm(*dx), mm(*dy)),
        Cmd::EditDimension { id, .. } => format!("dimension edit {id}"),
        Cmd::SetDimensionSettings { .. } => "board-setup dimensions".to_string(),
        Cmd::SetNetClasses { settings } => format!("board-setup net-classes ({} classes)", settings.classes.len() + 1),
        Cmd::SetConstraints { .. } => "board-setup constraints".to_string(),
        Cmd::SetMaskPaste { .. } => "board-setup mask-paste".to_string(),
        Cmd::SetTextGraphicsDefaults { .. } => "board-setup text-graphics".to_string(),
        Cmd::SetStackup { settings, .. } => format!("board-setup stackup --layers {}", settings.copper_layers),
        Cmd::SetRuleSeverities { .. } => "board-setup severities".to_string(),
        Cmd::SetCustomRules { .. } => "board-setup custom-rules".to_string(),
        Cmd::DropDrcRule { name, target_name, .. } => format!("drc-rule-editor drop {name:?} on {target_name:?}"),
        Cmd::EditDrcRule { action, name, rule, .. } => format!("drc-rule-editor {} {:?}", serde_json::to_value(action).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default(), rule.as_ref().map_or(name.as_str(), |r| r.name.as_str())),
        Cmd::SetTextVariables { variables } => format!("board-setup text-variables ({} variables)", variables.len()),
        Cmd::SetBoardLayers { settings } => format!("board-setup layers ({} enabled)", settings.enabled.len()),
        Cmd::SetFormatting { .. } => "board-setup formatting".to_string(),
        Cmd::SetZoneHatchOffsets { offsets } => format!("board-setup zone-hatch-offsets ({} layers)", offsets.len()),
        Cmd::SetTuningPatterns { .. } => "board-setup tuning-patterns".to_string(),
        Cmd::SetTuningProfiles { settings } => format!("board-setup tuning-profiles ({} profiles)", settings.profiles.len()),
        Cmd::SetComponentClasses { settings } => format!("board-setup component-classes ({} assignments)", settings.assignments.len()),
        Cmd::AddDrcExclusions { exclusions } => format!("drc exclude {}", exclusions.iter().map(|e| format!("{}:{}", e.check, e.items.join("+"))).collect::<Vec<_>>().join(" ")),
        Cmd::DeleteDrcExclusions { exclusions } => format!("drc unexclude {}", exclusions.iter().map(|e| format!("{}:{}", e.check, e.items.join("+"))).collect::<Vec<_>>().join(" ")),
        Cmd::ClearDrcExclusions => "drc unexclude --all".to_string(),
        Cmd::SetErcSeverities { severities } => format!("schematic erc-severities ({} changed)", severities.len()),
        Cmd::SwapLayers { mapping } => format!("swap-layers {}", mapping.iter().map(|(a, b)| format!("{a}={b}")).collect::<Vec<_>>().join(" ")),
        Cmd::SetLocked { ids, locked } => format!("{} {}", if *locked { "lock" } else { "unlock" }, ids.join(" ")),
        Cmd::SetCustomProperty { ids, name, value, rename_to } => match (rename_to, value) {
            (Some(to), _) => format!("custom-property {} --rename {name:?} {to:?}", ids.join(" ")),
            (None, Some(v)) => format!("custom-property {} --set {name:?} {v:?}", ids.join(" ")),
            (None, None) => format!("custom-property {} --remove {name:?}", ids.join(" ")),
        },
        Cmd::SwapChain { parts } => format!("swap-chain {}", parts.join(" ")),
        Cmd::SwapItems { ids, .. } => format!("swap {}", ids.join(" ")),
        Cmd::BooleanShapes { operation, ids } => format!("shape boolean {} {}", serde_json::to_value(operation).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default(), ids.join(" ")),
        Cmd::ZoneCutout { id, cutout } => format!("zone cutout {id} --pts \"{}\"", pts(cutout)),
        Cmd::MergeZones { ids } => format!("zone merge {}", ids.join(" ")),
        Cmd::SetZonePriority { id, to } => format!("zone priority {id} --to {}", serde_json::to_value(to).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default()),
        Cmd::SetAuxOrigin { at: Some(p) } => format!("drill-origin --at {},{}", mm(p.x), mm(p.y)),
        Cmd::SetAuxOrigin { at: None } => "drill-origin --reset".to_string(),
        Cmd::SetPlotSettings { layers, use_aux_origin, plot_on_all_layers, options } => format!(
            "plot-settings{}{}{}{}",
            layers.as_ref().map(|l| format!(" --layers {}", l.join(","))).unwrap_or_default(),
            use_aux_origin.map(|a| format!(" --use-aux-origin {a}")).unwrap_or_default(),
            plot_on_all_layers.as_ref().map(|l| format!(" --plot-on-all-layers {}", l.join(","))).unwrap_or_default(),
            options.iter().flatten().map(|(k, v)| format!(" --{k} {v:?}")).collect::<String>()
        ),
        Cmd::SetIpc2581Bom { bom } => format!("ipc2581-bom {}", serde_json::to_string(bom).unwrap_or_default()),
        Cmd::SetGridOrigin { at: Some(p) } => format!("grid-origin --at {},{}", mm(p.x), mm(p.y)),
        Cmd::SetGridOrigin { at: None } => "grid-origin --reset".to_string(),
        Cmd::SetDrawingSheet { schematic, path, embed, remove_embedded } => format!(
            "{}drawing-sheet {}{}{}",
            if *schematic { "schematic " } else { "" },
            path.as_deref().map_or("--default".to_string(), |p| format!("\"{p}\"")),
            embed.as_ref().map_or(String::new(), |e| format!(" --embed \"{}\"", e.name)),
            remove_embedded.iter().map(|n| format!(" --remove-embedded \"{n}\"")).collect::<String>()
        ),
        Cmd::SetBoardPage { page, title_block } => format!("page --paper {}{} --title \"{}\"", page.paper, if page.portrait { " --portrait" } else { "" }, title_block.title),
        Cmd::SetSchematicPage { page, title_block, .. } => format!("schematic page --paper {}{} --title \"{}\"", page.paper, if page.portrait { " --portrait" } else { "" }, title_block.title),
        Cmd::RepairBoard => "repair".to_string(),
        Cmd::ExportFootprintsToLibrary => "export footprints".to_string(),

        Cmd::Batch { cmds } => format!("batch [{}]", cmds.iter().map(cmd_line).collect::<Vec<_>>().join("; ")),
        Cmd::Duplicate { ids } => format!("duplicate {}", ids.join(" ")),
        Cmd::PasteItems { tracks, vias, zones, shapes, texts } => {
            format!("paste --tracks {} --vias {} --zones {} --shapes {} --texts {}", tracks.len(), vias.len(), zones.len(), shapes.len(), texts.len())
        }
        Cmd::PasteClipboard { text, at } => format!("paste-clipboard --at {},{} ({} bytes of KiCad text)", mm(at.x), mm(at.y), text.len()),
        Cmd::ImportNetlist(r) => format!("import-netlist {} ({} bytes of file)", r.name, r.text.len()),
        Cmd::ImportGraphics(r) => format!("import-graphics --format {:?} --layer {} --scale {} --offset {},{} ({} bytes of file)", r.format, r.layer, r.scale, r.offset_x_nm.mm(), r.offset_y_nm.mm(), r.text.len()),
        Cmd::ImportSchGraphics(r) => format!("import-sch-graphics --format {:?} --scale {} --offset {},{} ({} bytes of file)", r.format, r.scale, r.offset_x_nm.mm(), r.offset_y_nm.mm(), r.text.len()),
        Cmd::ImportSymbolGraphics(r) => format!("import-symbol-graphics {} --unit {} --format {:?} --scale {} --offset {},{} ({} bytes of file)", r.lib_id, r.unit, r.format, r.scale, r.offset_x_nm.mm(), r.offset_y_nm.mm(), r.text.len()),
        Cmd::PasteSpecial { text, at, mode, clear_nets } => format!("paste-special --at {},{} --references {mode:?}{} ({} bytes of KiCad text)", mm(at.x), mm(at.y), if *clear_nets { " --clear-nets" } else { "" }, text.len()),
        Cmd::MoveExact { parts, dx, dy, rotate_millideg, pivot } => format!(
            "move-exact {} --by {},{} --rotate {:.3} --pivot {}",
            parts.join(" "),
            mm(*dx),
            mm(*dy),
            *rotate_millideg as f64 / 1000.0,
            pivot.map_or("self".to_string(), |p| format!("{},{}", mm(p.x), mm(p.y)))
        ),
        Cmd::MoveItems { ids, dx, dy } => format!("move-items {} --by {},{}", ids.join(" "), mm(*dx), mm(*dy)),
        Cmd::RotateItems { ids, pivot, angle_millideg } => format!("rotate-items {} --by {:.3} --pivot {},{}", ids.join(" "), *angle_millideg as f64 / 1000.0, mm(pivot.x), mm(pivot.y)),
        Cmd::FlipItems { ids, pivot, direction } => format!("flip-items {} --{} --pivot {},{}", ids.join(" "), if *direction == eda_ops::FlipDirection::LeftRight { "left-right" } else { "top-bottom" }, mm(pivot.x), mm(pivot.y)),
        Cmd::MirrorItems { ids, pivot, direction } => format!("mirror-items {} --{} --pivot {},{}", ids.join(" "), if *direction == eda_ops::FlipDirection::LeftRight { "left-right" } else { "top-bottom" }, mm(pivot.x), mm(pivot.y)),
        Cmd::MirrorTracks { ids, pivot, direction } => format!("mirror-tracks {} --{} --pivot {},{}", ids.join(" "), if *direction == eda_ops::FlipDirection::LeftRight { "left-right" } else { "top-bottom" }, mm(pivot.x), mm(pivot.y)),
        Cmd::EditTrack { id, start, end } => {
            let at = |p: &Option<Point>| p.map(|p| format!("{},{}", mm(p.x), mm(p.y)));
            format!("track edit {id}{}{}", at(start).map(|s| format!(" --start {s}")).unwrap_or_default(), at(end).map(|e| format!(" --end {e}")).unwrap_or_default())
        }
        Cmd::SetItemNet { ids, net } => format!("net-set {} --net {net}", ids.join(" ")),
        Cmd::SetZoneName { id, name } => format!("zone name {id} --name {name:?}"),
        Cmd::ReplaceShape { id, .. } => format!("shape replace {id}"),
        Cmd::EditTextStyle { id, .. } => format!("text style {id}"),
        Cmd::SetSolderMask { ids, solder_mask, .. } => format!("solder-mask {} {}", if *solder_mask { "on" } else { "off" }, ids.join(" ")),
        Cmd::SetCornerRadius { ids, radius } => format!("shape corner-radius {} {}", mm(*radius), ids.join(" ")),
        Cmd::SetViaProps { id, .. } => format!("via props {id}"),
        Cmd::SetViaFree { ids, free } => format!("via free {} {}", if *free { "on" } else { "off" }, ids.join(" ")),
        Cmd::SetTeardropParams { ids, .. } => format!("teardrop params {}", ids.join(" ")),
        Cmd::EditBoardFootprintText { id, delete, .. } => format!("footprint text {id}{}", if *delete { " delete" } else { "" }),
        Cmd::SetFootprintPasteMargin { part, .. } => format!("footprint paste-margin {part}"),
        Cmd::SetFootprintSolderMask { part, .. } => format!("footprint solder-mask {part}"),
        Cmd::EditBoardFootprint { part, reference, value, fields, attrs } => {
            let mut what: Vec<&str> = Vec::new();
            if reference.is_some() {
                what.push("reference");
            }
            if value.is_some() {
                what.push("value");
            }
            if fields.is_some() {
                what.push("fields");
            }
            if attrs.is_some() {
                what.push("attributes");
            }
            format!("footprint edit {part} ({})", what.join(", "))
        }
        Cmd::EditBoardField { part, name, .. } => format!("field edit {part}:{name}"),
        Cmd::EditBoardPad { part, edit } => format!("pad edit {}", edit.pad_id(part)),
        Cmd::SetPadNumber { pad, number } => format!("pad number {pad} {number:?}"),
        Cmd::RemoveBoardPad { pad } => format!("pad remove {pad}"),
        Cmd::SetZoneDefaults { .. } => "zone defaults".to_string(),
        Cmd::MigrateBoardModels { replacements } => format!("3d models migrate ({} name(s))", replacements.len()),
        Cmd::SetBoardModels { part, models } => format!("3d models {part} ({} model(s))", models.len()),
        Cmd::SetExtrudedBody { part, body } => format!("3d extruded-body {part} {}", if body.is_some() { "set" } else { "clear" }),
        Cmd::SetLibraryExtrudedBody { name, body } => format!("footprint extruded-body {name:?} {}", if body.is_some() { "set" } else { "clear" }),
        Cmd::AddBoardModel { part, model, .. } => format!("3d model add {part} {}", model.path),
        Cmd::RemoveBoardModel { part, index } => format!("3d model remove {part} {}", index + 1),
        Cmd::MoveBoardModel { part, from, to } => format!("3d model move {part} {} -> {}", from + 1, to + 1),
        Cmd::EditBoardModel { part, index, .. } => format!("3d model edit {part} {}", index + 1),

        // No real `eda board` CLI subcommand parses these yet (the studio
        // UI is their only caller so far) -- this text exists purely for
        // activity.jsonl's own human-readable log line, same role `mm`/
        // `pts` already play above for the PCB verbs, not a promise that
        // typing it back in works.
        Cmd::MoveSymbol { id, x, y, .. } => format!("schematic move {id} --to {},{}", mm(*x), mm(*y)),
        Cmd::DragSymbol { id, x, y, .. } => format!("schematic drag {id} --to {},{}", mm(*x), mm(*y)),
        Cmd::RotateSymbol { id, quarter_turns, .. } => format!("schematic rotate {id} --quarters {quarter_turns}"),
        Cmd::MirrorSymbol { id, .. } => format!("schematic mirror {id}"),
        Cmd::MirrorSymbolVertical { id, .. } => format!("schematic mirror-vertical {id}"),
        Cmd::DeleteSymbol { id, .. } => format!("schematic delete-symbol {id}"),
        Cmd::AddWire { pts: p, bus } => format!("schematic {} --pts \"{}\"", if *bus { "bus" } else { "wire" }, pts(p)),
        Cmd::DeleteWire { id } => format!("schematic delete-wire {id}"),
        Cmd::AddNoConnect { at } => format!("schematic no-connect --at {},{}", mm(at.x), mm(at.y)),
        Cmd::DeleteNoConnect { id } => format!("schematic delete-no-connect {id}"),
        Cmd::AddBusEntry { at, size } => format!("schematic bus-entry --at {},{} --size {},{}", mm(at.x), mm(at.y), mm(size.x), mm(size.y)),
        Cmd::DeleteBusEntry { id } => format!("schematic delete-bus-entry {id}"),
        Cmd::AddJunction { at } => format!("schematic junction --at {},{}", mm(at.x), mm(at.y)),
        Cmd::DeleteJunction { id } => format!("schematic delete-junction {id}"),
        Cmd::AddSchLine { pts, .. } => format!("schematic line --points {}", pts.len()),
        Cmd::DeleteSchLine { id } => format!("schematic delete-line {id}"),
        Cmd::AddSheet { name, file, at, .. } => format!("schematic sheet {name:?} --file {file:?} --at {},{}", mm(at.x), mm(at.y)),
        Cmd::ReplaceBoard { name, text, .. } => format!("import-board {name:?} ({} bytes of .kicad_pcb)", text.len()),
        Cmd::Specctra { name, session } => format!("import-ses {name:?} ({} bytes of session)", session.len()),
        Cmd::ReplaceSchematic { name, content } => format!("import-schematic {name:?} ({} sheet(s))", 1 + content.screens.len()),
        Cmd::ImportSheet { source, as_sheet, name, file, at, keep_annotations, as_group, group_name, block, .. } => format!(
            "schematic import-sheet {source:?} {} --name {name:?} --file {file:?} --at {},{}{}{}{}{}",
            if *as_sheet { "--as-sheet" } else { "--contents" },
            mm(at.x),
            mm(at.y),
            if *keep_annotations { " --keep-annotations" } else { "" },
            if *as_group { " --group" } else { "" },
            if group_name.is_empty() { String::new() } else { format!(" --group-name {group_name:?}") },
            if block.is_empty() { String::new() } else { format!(" --design-block {block:?}") },
        ),
        Cmd::SwapSchItems { a, b } => format!("schematic swap {a} {b}"),
        Cmd::PasteSch { fragment, dx, dy, .. } => format!("schematic paste --items {} --by {},{}", fragment.section.symbols.len() + fragment.section.power_symbols.len() + fragment.section.wires.len() + fragment.section.labels.len() + fragment.section.texts.len() + fragment.section.no_connects.len() + fragment.section.bus_entries.len() + fragment.section.junctions.len() + fragment.section.lines.len() + fragment.section.extras.graphics.len(), mm(*dx), mm(*dy)),
        Cmd::SchEdit(c) => c.describe(),
        Cmd::SchMove(c) => c.describe(),
        Cmd::PcbItem(c) => c.describe(),
        Cmd::FpItem(c) => c.describe(),
        Cmd::FpEditor(c) => c.describe(),
        Cmd::Embedded(c) => c.describe(),
        Cmd::Microwave(c) => c.describe(),
        Cmd::Autoplace(c) => c.describe(),
        Cmd::Multichannel(c) => c.describe(),
        Cmd::Table(c) => c.describe(),
        Cmd::SchTable(c) => format!("schematic {}", c.describe()),
        Cmd::AddErcExclusion { check, location, .. } => format!("schematic erc-exclude {check:?} {location:?}"),
        Cmd::DeleteErcExclusion { check, location, .. } => format!("schematic erc-unexclude {check:?} {location:?}"),
        Cmd::ClearErcExclusions => "schematic erc-unexclude --all".to_string(),
        Cmd::SetConnectionGrid { mils } => format!("schematic connection-grid {mils}"),
        Cmd::SetIntersheetRefs { settings } => format!("schematic intersheet-refs {}", if settings.show { "shown" } else { "hidden" }),
        Cmd::SetSchFormatting { .. } => "schematic setup formatting".to_string(),
        Cmd::SetAnnotationSettings { .. } => "schematic setup annotation".to_string(),
        Cmd::SetSymbolParity { .. } => "schematic setup compare symbols".to_string(),
        Cmd::SetFieldNameTemplates { fields } => format!("schematic setup field-name-templates ({})", fields.len()),
        Cmd::SetBomPresets { .. } => "schematic setup bom-presets".to_string(),
        Cmd::SetBomView { save, delete, .. } => format!("schematic fields-table view{}{}", save.as_ref().and_then(|p| p.get("name")).and_then(|n| n.as_str()).map(|n| format!(" --save {n:?}")).unwrap_or_default(), delete.as_ref().map(|n| format!(" --delete {n:?}")).unwrap_or_default()),
        Cmd::SetBusAliases { aliases } => format!("schematic setup bus-aliases ({})", aliases.len()),
        Cmd::SetSimulator { workbook, .. } => format!("schematic simulator{}", if workbook.is_some() { " (workbook)" } else { "" }),
        Cmd::AddLabel { net, at, .. } => format!("schematic label {net} --at {},{}", mm(at.x), mm(at.y)),
        Cmd::DeleteLabel { id } => format!("schematic delete-label {id}"),
        Cmd::AddSchText { content, at, .. } => format!("schematic text add --content {content:?} --at {},{}", mm(at.x), mm(at.y)),
        Cmd::DeleteSchText { id } => format!("schematic text delete {id}"),
        Cmd::EditSymbolFields { id, value, footprint, datasheet } => format!(
            "schematic edit-fields {id}{}{}{}",
            value.as_ref().map(|v| format!(" --value {v:?}")).unwrap_or_default(),
            footprint.as_ref().map(|f| format!(" --footprint {f:?}")).unwrap_or_default(),
            datasheet.as_ref().map(|d| format!(" --datasheet {d:?}")).unwrap_or_default(),
        ),
        Cmd::RenameSymbol { id, new_id } => format!("schematic rename {id} {new_id}"),
        Cmd::CarrySymbolFields { id, fields, remove } => format!("schematic carry-fields {id} --fields {} --remove {}", fields.len(), remove.len()),
        Cmd::SetSymbolFields { edits, add_fields, rename_fields, remove_fields } => format!("schematic fields-table --edits {} --add {} --rename {} --remove {}", edits.len(), add_fields.len(), rename_fields.len(), remove_fields.len()),
        Cmd::ReplaceText { search, items, all_sheets } => format!("schematic replace {:?} {:?}{}{}", search.find, search.replace, items.as_ref().map(|i| format!(" --items {}", i.len())).unwrap_or_default(), if *all_sheets { " --all-sheets" } else { "" }),
        Cmd::SetErcPinMapCell { a, b, level } => format!("schematic erc-pin-map {a} {b} {level}"),
        Cmd::ResetErcPinMap => "schematic erc-pin-map-reset".to_string(),
        Cmd::AddPowerSymbol { lib_id, at, net, rot_millideg, .. } => format!("schematic power {lib_id} --net {net} --at {},{} --rot {:.3}", mm(at.x), mm(at.y), *rot_millideg as f64 / 1000.0),
        Cmd::DeletePowerSymbol { id } => format!("schematic delete-power {id}"),
        Cmd::AddSymbol { id, lib_id, at, .. } => format!("schematic place {id} --lib {lib_id} --at {},{}", mm(at.x), mm(at.y)),
        Cmd::EmbedLibSymbol { symbol } => format!("schematic keep-symbol {:?}", symbol.lib_id),
        Cmd::PlaceFootprint { footprint, at, reference, .. } => format!("footprint place {footprint:?} --at {},{} --ref {reference:?}", mm(at.x), mm(at.y)),
        Cmd::ExchangeFootprints { references, footprint, .. } => match footprint {
            Some(f) => format!("footprint change {} --to {f:?}", references.join(",")),
            None => format!("footprint update {}", references.join(",")),
        },
        Cmd::ReannotateBoard { options, selection } => format!("footprint reannotate --direction {} --scope {:?}{}", options.direction, options.scope, if selection.is_empty() { String::new() } else { format!(" --selection {}", selection.join(",")) }),
        Cmd::OnSheet { sheet, cmd } => format!("on-sheet {sheet:?} {}", cmd_line(cmd)),
        Cmd::InGroup { group, cmd } => format!("in-group {group:?} {}", cmd_line(cmd)),
        Cmd::OverrideLocks { cmd } => format!("override-locks {}", cmd_line(cmd)),
        Cmd::ReorganizeSheets => "schematic reorganize-sheets".to_string(),
        Cmd::Annotate { reset_existing, order, ids, .. } => format!(
            "schematic annotate{}{}{}",
            if *reset_existing { " --reset" } else { "" },
            match order {
                eda_ops::AnnotateOrder::XThenY => " --order x-then-y",
                eda_ops::AnnotateOrder::YThenX => "",
            },
            ids.as_ref().map(|v| format!(" --selection {}", v.join(","))).unwrap_or_default(),
        ),
        Cmd::SetSymbolAttrs { ids, dnp, exclude_from_bom, exclude_from_board, exclude_from_sim } => {
            let flag = |name: &str, v: &Option<bool>| v.map(|v| format!(" --{name} {}", if v { "on" } else { "off" })).unwrap_or_default();
            format!("schematic attrs {}{}{}{}{}", ids.join(","), flag("dnp", dnp), flag("exclude-from-bom", exclude_from_bom), flag("exclude-from-board", exclude_from_board), flag("exclude-from-sim", exclude_from_sim))
        }
        Cmd::AddDesignVariant { name, description } => format!("schematic variant add {name:?} {description:?}"),
        Cmd::RemoveDesignVariant { name } => format!("schematic variant remove {name:?}"),
        Cmd::EditDesignVariantDescription { name, description } => format!("schematic variant describe {name:?} {description:?}"),
        Cmd::RenameDesignVariant { name, new_name } => format!("schematic variant rename {name:?} {new_name:?}"),
        Cmd::CopyDesignVariant { name, new_name } => format!("schematic variant copy {name:?} {new_name:?}"),
        Cmd::SetSymbolVariant { variant, ids, .. } => format!("schematic variant set {variant:?} {}", ids.join(",")),
        Cmd::SetVariantSymbol { variant, id, lib_id: Some(l) } => format!("schematic variant symbol {variant:?} {id} {l}"),
        Cmd::SetVariantSymbol { variant, id, lib_id: None } => format!("schematic variant symbol {variant:?} {id} clear"),
        Cmd::SetSheetPage { sheet, page, .. } => format!("schematic sheet-page {sheet} {page:?}"),
        Cmd::SetSchItemText { id, text } => format!("schematic item-text {id} {text:?}"),
        Cmd::SetSymbolLibIds { changes, .. } => format!("schematic lib-ids {}", changes.iter().map(|(a, b)| format!("{a}={b}")).collect::<Vec<_>>().join(",")),
        Cmd::RescueSymbols { changes, .. } => format!("schematic rescue-symbols {}", changes.iter().map(|(a, b)| format!("{a}={b}")).collect::<Vec<_>>().join(",")),
        Cmd::IncrementAnnotations { start, increment, .. } => format!("schematic increment-annotations {start} {increment}"),
        Cmd::CommitRoute { tracks, vias, remove_track_ids, remove_via_ids, .. } => {
            format!("route: +{} track(s) +{} via(s), -{} track(s) -{} via(s)", tracks.len(), vias.len(), remove_track_ids.len(), remove_via_ids.len())
        }
        Cmd::CommitTuning { pattern, remove_pattern, tracks, remove_track_ids, .. } => {
            let what = match (pattern, remove_pattern) {
                (Some(_), Some(_)) => "re-tune",
                (Some(_), None) => "tune",
                (None, _) => "remove the tuning of",
            };
            format!("{what}: +{} track(s), -{} track(s)", tracks.len(), remove_track_ids.len())
        }

        // GAPS.md #8. No real `eda board` CLI subcommand parses these
        // either (same reasoning the schematic verbs' own comment above
        // gives) -- activity.jsonl's human-readable line only.
        Cmd::OpenFootprintForEdit { name } => format!("footprint open {name:?}"),
        Cmd::NewFootprint { name } => format!("footprint new {name:?}"),
        Cmd::NewSymbol { lib_id } => format!("symbol new {lib_id:?}"),
        Cmd::DeleteLibraryFootprint { name } => format!("footprint delete {name:?}"),
        Cmd::PutLibraryFootprint { footprint, overwrite } => format!("footprint put {:?}{}", footprint.name, if *overwrite { " --overwrite" } else { "" }),
        Cmd::RenameLibraryFootprint { name, new_name, overwrite } => format!("footprint rename {name:?} {new_name:?}{}", if *overwrite { " --overwrite" } else { "" }),
        Cmd::ForgetLibraryFootprints { names } => format!("footprint revert {}", names.join(" ")),
        Cmd::RepairFootprint { name } => format!("footprint repair {name:?}"),
        Cmd::EditFootprintProperties { name, description, .. } => format!("footprint properties {name:?} --description {description:?}"),
        Cmd::SetFootprintAnchor { name, at } => format!("footprint anchor {name:?} --at {},{}", mm(at.x), mm(at.y)),
        Cmd::UpdateFootprintOnBoard { name } => format!("footprint update-on-board {name:?}"),
        Cmd::AddPad { footprint, pad } => format!("pad add {footprint:?} --number {:?} --at {},{}", pad.number, mm(pad.at.x), mm(pad.at.y)),
        Cmd::MovePad { footprint, id, x, y } => format!("pad move {footprint:?} {id} --to {},{}", mm(*x), mm(*y)),
        Cmd::RotatePad { footprint, id, quarter_turns } => format!("pad rotate {footprint:?} {id} --quarters {quarter_turns}"),
        Cmd::DeletePad { footprint, id } => format!("pad delete {footprint:?} {id}"),
        Cmd::EditPad { footprint, id, pad } => format!("pad edit {footprint:?} {id} --number {:?}", pad.number),
        Cmd::PushPadProperties { footprint, source_pad_id, .. } => format!("pad push-properties {footprint:?} {source_pad_id}"),
        Cmd::SetPadNumbers { footprint, numbers } => format!("pad set-numbers {footprint:?} --count {}", numbers.len()),
        Cmd::RenumberPads { footprint, start, prefix, step } => format!("pad renumber {footprint:?} --start {start} --prefix {prefix:?} --step {step}"),
        Cmd::AddFootprintGraphic { footprint, shape } => format!("footprint-shape add {footprint:?} --kind {} --layer {}", shape_kind(shape), shape.layer()),
        Cmd::DeleteFootprintGraphic { footprint, id } => format!("footprint-shape delete {footprint:?} {id}"),
        Cmd::MoveFootprintGraphic { footprint, id, dx, dy } => format!("footprint-shape move {footprint:?} {id} --dx {} --dy {}", mm(*dx), mm(*dy)),
        Cmd::EditFootprintGraphic { footprint, id, layer, stroke_width, filled } => format!("footprint-shape edit {footprint:?} {id} --layer {layer} --width {} --filled {filled}", mm(*stroke_width)),
        Cmd::AddFootprintText { footprint, text } => format!("footprint-text add {footprint:?} --content {:?} --at {},{}", text.content, mm(text.at.x), mm(text.at.y)),
        Cmd::EditFootprintText { footprint, id, content, layer, .. } => format!("footprint-text edit {footprint:?} {id} --content {content:?} --layer {layer}"),
        Cmd::DeleteFootprintText { footprint, id } => format!("footprint-text delete {footprint:?} {id}"),
        Cmd::MoveFootprintText { footprint, id, x, y } => format!("footprint-text move {footprint:?} {id} --to {},{}", mm(*x), mm(*y)),
        Cmd::CreateFootprintArray { footprint, ids, arrange, .. } => format!("footprint-array {footprint:?} --items {}{}", ids.len(), if *arrange { " --arrange" } else { "" }),
        Cmd::ExplodePad { footprint, id } => format!("pad-explode {footprint:?} {id}"),
        Cmd::RecombinePad { footprint } => format!("pad-recombine {footprint:?}"),

        // The Symbol Editor tab. No real `eda board` CLI subcommand parses
        // these either, same reasoning as the footprint-editor verbs just
        // above -- activity.jsonl's human-readable line only.
        Cmd::OpenSymbolForEdit { lib_id } => format!("symbol open {lib_id:?}"),
        Cmd::DeleteLibrarySymbol { lib_id } => format!("symbol delete {lib_id:?}"),
        Cmd::PutLibrarySymbol { symbol, overwrite } => format!("symbol put {:?}{}", symbol.lib_id, if *overwrite { " --overwrite" } else { "" }),
        Cmd::RenameLibrarySymbol { lib_id, new_lib_id, overwrite } => format!("symbol rename {lib_id:?} {new_lib_id:?}{}", if *overwrite { " --overwrite" } else { "" }),
        Cmd::ForgetLibrarySymbols { lib_ids } => format!("symbol revert {}", lib_ids.join(" ")),
        Cmd::SetSymbolAnchor { lib_id, at } => format!("symbol anchor {lib_id:?} --at {:.2},{:.2}", at.x, at.y),
        Cmd::EditSymbolProperties { lib_id, description, .. } => format!("symbol properties {lib_id:?} --description {description:?}"),
        Cmd::EditSymbolUnitsAndConnections { lib_id, demorgan, body_style_names, .. } => format!("symbol units {lib_id:?} --demorgan {demorgan} --body-styles {body_style_names:?}"),
        Cmd::UpdateSymbolOnBoard { lib_id } => format!("symbol update-on-board {lib_id:?}"),
        Cmd::AddSymbolPin { lib_id, pin } => format!("pin add {lib_id:?} --number {:?} --at {:.2},{:.2}", pin.number, pin.at.x, pin.at.y),
        Cmd::MoveSymbolPin { lib_id, id, x, y } => format!("pin move {lib_id:?} {id} --to {x:.2},{y:.2}"),
        Cmd::DeleteSymbolPin { lib_id, id } => format!("pin delete {lib_id:?} {id}"),
        Cmd::EditSymbolPin { lib_id, id, pin } => format!("pin edit {lib_id:?} {id} --number {:?}", pin.number),
        Cmd::PushPinProperty { lib_id, source_pin_id, field, .. } => format!("pin push-property {lib_id:?} {source_pin_id} --field {field:?}"),
        Cmd::AddSymbolGraphic { lib_id, .. } => format!("symbol-shape add {lib_id:?}"),
        Cmd::DeleteSymbolGraphic { lib_id, id } => format!("symbol-shape delete {lib_id:?} {id}"),
        Cmd::MoveSymbolGraphic { lib_id, id, dx_mm, dy_mm } => format!("symbol-shape move {lib_id:?} {id} --dx {dx_mm:.2} --dy {dy_mm:.2}"),
        Cmd::EditSymbolGraphic { lib_id, id, stroke_mm, .. } => format!("symbol-shape edit {lib_id:?} {id} --width {stroke_mm:.2}"),
        Cmd::EditSymbolText { lib_id, id, text, .. } => format!("symbol-text edit {lib_id:?} {id} --content {text:?}"),
        Cmd::ReplaceSymbolGraphic { lib_id, id, .. } => format!("symbol-shape replace {lib_id:?} {id}"),
        Cmd::SetSymbolGraphicLooks { lib_id, id, .. } => format!("symbol-shape looks {lib_id:?} {id}"),
        Cmd::SetSymbolFieldLooks { lib_id, name, .. } => format!("symbol fields looks {lib_id:?} {name:?}"),
        Cmd::DeriveSymbol { parent, lib_id, .. } => format!("symbol derive {lib_id:?} --from {parent:?}"),
        Cmd::FlattenSymbol { lib_id } => format!("symbol flatten {lib_id:?}"),
        Cmd::UpdateSymbolFields { lib_id, fields, .. } => format!("symbol update-fields {lib_id:?} --fields {}", fields.join(",")),
        Cmd::SetSymbolParent { lib_id, parent } => format!("symbol set-parent {lib_id:?} {parent:?}"),
        Cmd::EditLibrarySymbolFields { lib_id, fields } => format!("symbol fields {lib_id:?} --count {}", fields.len()),
    }
}

fn shape_kind(shape: &Shape) -> &'static str {
    match shape {
        Shape::Segment { .. } => "segment",
        Shape::Arc { .. } => "arc",
        Shape::Rect { .. } => "rect",
        Shape::Circle { .. } => "circle",
        Shape::Polygon { .. } => "polygon",
        Shape::Bezier { .. } => "bezier",
    }
}

/// The windows of the zones' current fills (`<board>/.kicad/zone_fills.json`), as KiCad's Specctra export writes them
/// (`specctra_export.cpp`): per zone and copper layer with a fill that is not empty, the zone's outline less the fill, unfractured, each
/// outline of the difference a window. A zone with no current fill has none, and the router takes its whole outline for copper.
pub(crate) fn zone_windows(dir: &Path, design: &eda_model::ir::Design) -> eda::ZoneWindows {
    use eda_clipper2::Point64;
    use eda_shape_poly_set::ShapePolySet;
    let mut out = eda::ZoneWindows::new();
    let Some(fills) = eda_kicad::zone_fills::load(dir).map(|f| f.fills_nm(design)) else { return out };
    let chain = |ring: &[eda_model::ir::Point]| ring.iter().map(|p| Point64::new(p.x.get(), p.y.get())).collect::<Vec<_>>();
    for z in design.routing.as_ref().map_or(&[][..], |r| r.zones.as_slice()) {
        if z.is_rule_area || z.outline.len() < 3 {
            continue;
        }
        for layer in z.layer_set() {
            let Some(fill) = fills.get(&(z.id.clone(), layer.to_string())) else { continue };
            if fill.is_empty() {
                continue;
            }
            let mut fill = fill.clone();
            fill.unfracture();
            let mut cutouts = ShapePolySet::from_outline(chain(&z.outline));
            for h in &z.holes {
                cutouts.add_hole(chain(h), Some(0));
            }
            cutouts.boolean_subtract(&fill);
            let windows: Vec<Vec<eda_model::ir::Point>> = (0..cutouts.outline_count())
                .map(|c| cutouts.outline(c).iter().map(|p| eda_model::ir::Point { x: eda_model::units::Nm::new(p.x), y: eda_model::units::Nm::new(p.y) }).collect::<Vec<_>>())
                .filter(|w| w.len() >= 3)
                .collect();
            if !windows.is_empty() {
                out.insert((z.id.clone(), layer.to_string()), windows);
            }
        }
    }
    out
}

/// Route the board as it stands and keep the routing, logged as `by` did it: at most `max_passes` batch passes (the default when `None`), `zones_are_obstacles` in place of the tuning's
/// when given, and `progress` to report to and take a stop from. A run stopped keeps the board as routed so far. A staged run (a set of
/// nets, the copper kept) is `route_stage::route_staged`.
pub(crate) fn route_board_with(dir: &Path, by: &str, max_passes: Option<i32>, zones_are_obstacles: Option<bool>, fanout: Option<bool>, progress: Option<std::sync::Arc<eda::RouteProgress>>) -> Result<String, Vec<CheckResult>> {
    let r = (|| {
        let (_, design, mut model) = load(dir)?;
        if let Some(z) = zones_are_obstacles {
            model.board.tuning.zones_are_obstacles = z;
        }
        let t = std::time::Instant::now();
        let windows = zone_windows(dir, &design);
        let mut opts = eda::default_route_options(&model.board);
        if let Some(n) = max_passes {
            opts.max_passes = n;
        }
        if let Some(f) = fanout {
            opts.fanout = f;
        }
        opts.zone_windows = (!windows.is_empty()).then_some(&windows);
        opts.progress = progress.clone();
        let (routed, fails) = eda::route_partial_with(&design, &model, &model.board, &opts);
        let stopped = progress.as_ref().is_some_and(|p| p.stop_requested());
        let Some(routed) = routed else { return Err(fails) };
        // Stopped before it laid any copper, the run has nothing to keep: the board stays as it was, its own routing and all.
        if stopped && routed.routing.as_ref().is_none_or(|r| r.tracks.is_empty() && r.vias.is_empty()) {
            return Err(fail("route_stopped", "route", "the route was stopped before it laid any copper; the board is as it was".to_string()));
        }
        let summary = format!(
            "route{}: {} track(s), {} via(s) in {:.1?}{}",
            if stopped { " (stopped)" } else { "" },
            routed.routing.as_ref().map_or(0, |r| r.tracks.len()),
            routed.routing.as_ref().map_or(0, |r| r.vias.len()),
            t.elapsed(),
            if fails.is_empty() { String::new() } else { format!("; {} problem(s): {}", fails.len(), reasons(&fails)) }
        );
        // Routing takes a while; anyone may have edited meanwhile. Keep the
        // result only if the board is still the one that was routed, so a
        // route never writes back over someone else's newer edit.
        let _lock = lock(dir);
        sync_external_edits_locked(dir);
        let (_, now, _) = load(dir)?;
        if serde_json::to_value(&now).ok() != serde_json::to_value(&design).ok() {
            return Err(fail("board_changed", "route", "the board changed while routing; route again".to_string()));
        }
        let _ = push_snapshot_tagged(&undo_dir(dir), &design, domain_tag(Domain::Pcb), by);
        clear_dir(&redo_dir(dir));
        save(dir, &routed)?;
        Ok(summary)
    })();
    match &r {
        Ok(s) => log_activity(dir, by, "route", true, s),
        Err(e) => log_activity(dir, by, "route", false, &reasons(e)),
    }
    r
}

fn cmd_name(c: &Cmd) -> &'static str {
    match c {
        Cmd::Place { .. } | Cmd::PlaceAt { .. } | Cmd::PlaceEdge { .. } | Cmd::PlaceRegion { .. } => "place",
        Cmd::MoveTo { .. } | Cmd::Nudge { .. } => "move",
        Cmd::Rotate { .. } => "rotate",
        Cmd::Swap { .. } => "swap",
        Cmd::Rip { .. } => "rip",
        Cmd::Flip { .. } => "flip",
        Cmd::SetLabelSide { .. } => "label-side",
        Cmd::SetFootprintZoneConnection { .. } | Cmd::SetPadZoneOverrides { .. } => "pad-zone",
        Cmd::AddTrack { .. } | Cmd::DeleteTrack { .. } | Cmd::SetTrackWidth { .. } => "track",
        Cmd::AddVia { .. } | Cmd::PlaceVia { .. } | Cmd::DeleteVia { .. } | Cmd::MoveVia { .. } | Cmd::EditVia { .. } => "via",
        Cmd::SetTrackWidthPresets { .. } | Cmd::SetViaPresets { .. } | Cmd::SetDiffPairPresets { .. } | Cmd::SetViaStackPresets { .. } => "board-setup",
        Cmd::EditTracksAndVias { .. } => "global-edit-tracks-and-vias",
        Cmd::AddZone { .. } | Cmd::DeleteZone { .. } | Cmd::EditZone { .. } | Cmd::SetZoneOutline { .. } => "zone",
        Cmd::AddShape { .. } | Cmd::DeleteShape { .. } | Cmd::MoveShape { .. } | Cmd::EditShape { .. } => "shape",
        Cmd::AddText { .. } | Cmd::PlaceText { .. } | Cmd::EditText { .. } | Cmd::DeleteText { .. } | Cmd::MoveText { .. } => "text",
        Cmd::EditTextAndGraphics { .. } => "global-edit-text-and-graphics",
        Cmd::RemoveUnusedPads { .. } => "remove-unused-pads",
        Cmd::SetViaLayers { .. } => "via-layers",
        Cmd::SwapPadNets { .. } | Cmd::SwapGateNets { .. } => "swap-nets",
        Cmd::TrackViaNets { .. } => "track-via-nets",
        Cmd::RenameNet { .. } => "net-rename",
        Cmd::DeleteNets { .. } => "net-delete",
        Cmd::AddNet { .. } => "net-add",
        Cmd::SetTeardropSettings { .. } => "board-setup-teardrops",
        Cmd::AddAllTeardrops => "teardrops-add-all",
        Cmd::RemoveAllTeardrops => "teardrops-remove-all",
        Cmd::Group { .. } => "group",
        Cmd::Ungroup { .. } => "ungroup",
        Cmd::AddToGroup { .. } => "group-add-to",
        Cmd::RemoveFromGroup { .. } => "group-remove-from",
        Cmd::EditGroup { .. } => "group-edit",
        Cmd::LinkDesignBlock { .. } => "group-edit",
        Cmd::PlaceDesignBlock { .. } => "duplicate",
        Cmd::CreateArray { .. } => "create-array",
        Cmd::AddDimension { .. } => "dimension-add",
        Cmd::DeleteDimension { .. } => "dimension-delete",
        Cmd::MoveDimension { .. } => "dimension-move",
        Cmd::EditDimension { .. } => "dimension-edit",
        Cmd::SetDimensionSettings { .. } => "dimension-settings",
        Cmd::SetNetClasses { .. } => "net-classes",
        Cmd::SetConstraints { .. } => "constraints",
        Cmd::SetMaskPaste { .. } => "mask-paste",
        Cmd::SetTextGraphicsDefaults { .. } => "text-graphics",
        Cmd::SetStackup { .. } => "stackup",
        Cmd::SetRuleSeverities { .. } => "severities",
        Cmd::SetCustomRules { .. } => "custom-rules",
        Cmd::EditDrcRule { .. } | Cmd::DropDrcRule { .. } => "drc-rule",
        Cmd::SetTextVariables { .. } => "text-variables",
        Cmd::SetBoardLayers { .. } => "board-layers",
        Cmd::SetFormatting { .. } => "formatting",
        Cmd::SetZoneHatchOffsets { .. } => "zone-hatch-offsets",
        Cmd::SetTuningPatterns { .. } => "tuning-patterns",
        Cmd::SetTuningProfiles { .. } => "tuning-profiles",
        Cmd::SetComponentClasses { .. } => "component-classes",
        Cmd::AddDrcExclusions { .. } | Cmd::DeleteDrcExclusions { .. } | Cmd::ClearDrcExclusions => "drc-exclusion",
        Cmd::SetErcSeverities { .. } => "schematic-erc-severities",
        Cmd::SwapLayers { .. } => "swap-layers",
        Cmd::SetLocked { .. } => "lock",
        Cmd::SetCustomProperty { .. } => "custom_property",
        Cmd::SwapChain { .. } | Cmd::SwapItems { .. } => "swap",
        Cmd::BooleanShapes { .. } => "shape",
        Cmd::ZoneCutout { .. } | Cmd::MergeZones { .. } | Cmd::SetZonePriority { .. } => "zone",
        Cmd::SetAuxOrigin { .. } => "drill-origin",
        Cmd::SetPlotSettings { .. } => "plot-settings",
        Cmd::SetIpc2581Bom { .. } => "ipc2581-bom",
        Cmd::SetGridOrigin { .. } => "grid-origin",
        Cmd::SetBoardPage { .. } => "page",
        Cmd::SetDrawingSheet { .. } => "drawing-sheet",
        Cmd::SetSchematicPage { .. } => "schematic-page",
        Cmd::RepairBoard => "repair",
        Cmd::ExportFootprintsToLibrary => "footprint",
        Cmd::Duplicate { .. } | Cmd::PasteItems { .. } | Cmd::PasteClipboard { .. } | Cmd::PasteSpecial { .. } => "duplicate",
        Cmd::ImportGraphics(_) => "import-graphics",
        Cmd::ImportNetlist(_) => "import-netlist",
        Cmd::ImportSchGraphics(_) | Cmd::ImportSymbolGraphics(_) => "import-graphics",
        Cmd::CommitRoute { .. } => "route",
        Cmd::CommitTuning { .. } => "tune",
        Cmd::Batch { .. } => "batch",
        Cmd::MoveExact { .. } => "move-exact",
        Cmd::MoveItems { .. } => "move-items",
        Cmd::RotateItems { .. } => "rotate-items",
        Cmd::FlipItems { .. } => "flip-items",
        Cmd::MirrorTracks { .. } => "mirror-tracks",
        Cmd::MirrorItems { .. } => "mirror-items",
        Cmd::EditTrack { .. } => "track",
        Cmd::SetItemNet { .. } => "net-set",
        Cmd::SetZoneName { .. } => "zone",
        Cmd::ReplaceShape { .. } => "shape",
        Cmd::EditTextStyle { .. } => "text",
        Cmd::SetSolderMask { .. } => "solder-mask",
        Cmd::SetCornerRadius { .. } => "shape",
        Cmd::SetViaProps { .. } | Cmd::SetViaFree { .. } => "via",
        Cmd::SetTeardropParams { .. } => "teardrops",
        Cmd::EditBoardFootprintText { .. } => "footprint-text",
        Cmd::SetFootprintPasteMargin { .. } | Cmd::SetFootprintSolderMask { .. } => "footprint",
        Cmd::EditBoardFootprint { .. } => "footprint-edit",
        Cmd::EditBoardField { .. } => "field-edit",
        Cmd::EditBoardPad { .. } => "pad-edit",
        Cmd::SetPadNumber { .. } => "pad-number",
        Cmd::RemoveBoardPad { .. } => "pad-remove",
        Cmd::SetZoneDefaults { .. } => "zone-defaults",
        Cmd::SetBoardModels { .. } | Cmd::AddBoardModel { .. } | Cmd::RemoveBoardModel { .. } | Cmd::MoveBoardModel { .. } | Cmd::EditBoardModel { .. } | Cmd::MigrateBoardModels { .. } | Cmd::SetExtrudedBody { .. } => "3d-models",

        Cmd::MoveSymbol { .. } | Cmd::DragSymbol { .. } => "schematic-move",
        Cmd::RotateSymbol { .. } => "schematic-rotate",
        Cmd::MirrorSymbol { .. } => "schematic-mirror",
        Cmd::MirrorSymbolVertical { .. } => "schematic-mirror-vertical",
        Cmd::DeleteSymbol { .. } => "schematic-delete-symbol",
        Cmd::AddWire { .. } | Cmd::DeleteWire { .. } => "schematic-wire",
        Cmd::AddNoConnect { .. } | Cmd::DeleteNoConnect { .. } => "schematic-no-connect",
        Cmd::AddBusEntry { .. } | Cmd::DeleteBusEntry { .. } => "schematic-bus-entry",
        Cmd::AddJunction { .. } | Cmd::DeleteJunction { .. } => "schematic-junction",
        Cmd::AddSchLine { .. } | Cmd::DeleteSchLine { .. } => "schematic-line",
        Cmd::AddSheet { .. } => "schematic-sheet",
        Cmd::ImportSheet { .. } => "schematic-import-sheet",
        Cmd::ReplaceBoard { .. } => "import-board",
        Cmd::Specctra { .. } => "import-ses",
        Cmd::ReplaceSchematic { .. } => "import-schematic",
        Cmd::SwapSchItems { .. } => "schematic-swap",
        Cmd::PasteSch { .. } => "schematic-paste",
        Cmd::SchEdit(c) => c.kind(),
        Cmd::SchMove(c) => c.kind(),
        Cmd::PcbItem(c) => c.kind(),
        Cmd::FpItem(_) => "footprint",
        Cmd::FpEditor(eda_ops::fp_editor::FpEditorCmd::OpenFromBoard { .. } | eda_ops::fp_editor::FpEditorCmd::SetSettings { .. } | eda_ops::fp_editor::FpEditorCmd::ImportGraphics { .. } | eda_ops::fp_editor::FpEditorCmd::SetAttributes { .. }) => "footprint",
        Cmd::FpEditor(eda_ops::fp_editor::FpEditorCmd::SaveToBoard { .. }) => "update-footprint",
        Cmd::Embedded(c) => c.kind(),
        Cmd::Microwave(c) => c.kind(),
        Cmd::Autoplace(_) => "autoplace",
        Cmd::Multichannel(c) => c.kind(),
        Cmd::AddErcExclusion { .. } | Cmd::DeleteErcExclusion { .. } | Cmd::ClearErcExclusions => "schematic-erc-exclusion",
        Cmd::SetConnectionGrid { .. } => "schematic-connection-grid",
        Cmd::SetIntersheetRefs { .. } => "schematic-intersheet-refs",
        Cmd::SetSchFormatting { .. } | Cmd::SetAnnotationSettings { .. } | Cmd::SetSymbolParity { .. } | Cmd::SetFieldNameTemplates { .. } | Cmd::SetBomPresets { .. } | Cmd::SetBomView { .. } | Cmd::SetBusAliases { .. } => "schematic-setup",
        Cmd::SetSimulator { .. } => "schematic-simulator",
        Cmd::AddLabel { .. } | Cmd::DeleteLabel { .. } => "schematic-label",
        Cmd::AddSchText { .. } | Cmd::DeleteSchText { .. } => "schematic-text",
        Cmd::AddPowerSymbol { .. } | Cmd::DeletePowerSymbol { .. } => "schematic-power",
        Cmd::AddSymbol { .. } => "schematic-place",
        Cmd::EmbedLibSymbol { .. } => "schematic-keep-symbol",
        Cmd::PlaceFootprint { .. } => "place-footprint",
        Cmd::ExchangeFootprints { footprint: Some(_), .. } => "change-footprint",
        Cmd::ExchangeFootprints { footprint: None, .. } => "update-footprint",
        Cmd::ReannotateBoard { .. } => "reannotate",
        Cmd::OnSheet { cmd, .. } | Cmd::InGroup { cmd, .. } | Cmd::OverrideLocks { cmd } => cmd_name(cmd),
        Cmd::ReorganizeSheets => "schematic-reorganize-sheets",
        Cmd::EditSymbolFields { .. } => "schematic-edit-fields",
        Cmd::RenameSymbol { .. } => "schematic-rename",
        Cmd::SetSymbolFields { .. } => "schematic-fields-table",
        Cmd::CarrySymbolFields { .. } => "schematic-carry-fields",
        Cmd::ReplaceText { .. } => "schematic-replace-text",
        Cmd::SetErcPinMapCell { .. } | Cmd::ResetErcPinMap => "schematic-erc-pin-map",
        Cmd::Annotate { .. } | Cmd::IncrementAnnotations { .. } => "schematic-annotate",
        Cmd::SetSymbolAttrs { .. } => "schematic-attrs",
        Cmd::AddDesignVariant { .. } | Cmd::RemoveDesignVariant { .. } | Cmd::EditDesignVariantDescription { .. } | Cmd::RenameDesignVariant { .. } | Cmd::CopyDesignVariant { .. } | Cmd::SetSymbolVariant { .. } | Cmd::SetVariantSymbol { .. } => "schematic-variant",
        Cmd::SetSheetPage { .. } => "schematic-sheet-page",
        Cmd::SetSchItemText { .. } => "schematic-text",
        Cmd::SetSymbolLibIds { .. } => "schematic-lib-ids",
        Cmd::RescueSymbols { .. } => "schematic-rescue-symbols",

        Cmd::OpenFootprintForEdit { .. } | Cmd::NewFootprint { .. } | Cmd::DeleteLibraryFootprint { .. } | Cmd::PutLibraryFootprint { .. } | Cmd::RenameLibraryFootprint { .. } | Cmd::ForgetLibraryFootprints { .. } | Cmd::RepairFootprint { .. } | Cmd::EditFootprintProperties { .. } | Cmd::SetLibraryExtrudedBody { .. } | Cmd::SetFootprintAnchor { .. } | Cmd::UpdateFootprintOnBoard { .. } => "footprint",
        Cmd::AddPad { .. } | Cmd::MovePad { .. } | Cmd::RotatePad { .. } | Cmd::DeletePad { .. } | Cmd::EditPad { .. } | Cmd::PushPadProperties { .. } | Cmd::SetPadNumbers { .. } | Cmd::RenumberPads { .. } => "pad",
        Cmd::AddFootprintGraphic { .. } | Cmd::DeleteFootprintGraphic { .. } | Cmd::MoveFootprintGraphic { .. } | Cmd::EditFootprintGraphic { .. } => "footprint-shape",
        Cmd::AddFootprintText { .. } | Cmd::EditFootprintText { .. } | Cmd::DeleteFootprintText { .. } | Cmd::MoveFootprintText { .. } => "footprint-text",
        Cmd::CreateFootprintArray { .. } => "footprint-array",
        Cmd::ExplodePad { .. } | Cmd::RecombinePad { .. } => "pad-edit",

        Cmd::OpenSymbolForEdit { .. } | Cmd::NewSymbol { .. } | Cmd::DeleteLibrarySymbol { .. } | Cmd::PutLibrarySymbol { .. } | Cmd::RenameLibrarySymbol { .. } | Cmd::ForgetLibrarySymbols { .. } | Cmd::SetSymbolAnchor { .. } | Cmd::EditSymbolProperties { .. } | Cmd::EditSymbolUnitsAndConnections { .. } | Cmd::UpdateSymbolOnBoard { .. } => "symbol",
        Cmd::DeriveSymbol { .. } | Cmd::FlattenSymbol { .. } | Cmd::UpdateSymbolFields { .. } | Cmd::SetSymbolParent { .. } | Cmd::EditLibrarySymbolFields { .. } | Cmd::SetSymbolFieldLooks { .. } => "symbol-derive",
        Cmd::AddSymbolPin { .. } | Cmd::MoveSymbolPin { .. } | Cmd::DeleteSymbolPin { .. } | Cmd::EditSymbolPin { .. } | Cmd::PushPinProperty { .. } => "symbol-pin",
        Cmd::AddSymbolGraphic { .. } | Cmd::DeleteSymbolGraphic { .. } | Cmd::MoveSymbolGraphic { .. } | Cmd::EditSymbolGraphic { .. } | Cmd::ReplaceSymbolGraphic { .. } | Cmd::SetSymbolGraphicLooks { .. } => "symbol-shape",
        Cmd::EditSymbolText { .. } => "symbol-text",
        Cmd::Table(_) => "table",
        Cmd::SchTable(_) => "schematic-table",
    }
}

fn dir_arg(rest: &[String]) -> PathBuf {
    board_dir(&flag(rest, "-C").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(".")))
}

/// The board folder a command was given (`-C`), made absolute once on entry: KiCad's `KIPRJMOD` is the project file's folder as an absolute path
/// (`PROJECT::GetProjectPath`), and every board-relative path (the library tables' `${KIPRJMOD}` rows, a relative `intent`, the exports) is resolved
/// against it. A relative `-C dog` once gave `KIPRJMOD=dog`, which a table's row then joined to the table's own folder a second time
/// (`dog/dog/dog.pretty`: no project footprints). The symlinks are resolved where the folder exists; one not made yet is only made absolute.
pub(crate) fn board_dir(given: &Path) -> PathBuf {
    std::fs::canonicalize(given).or_else(|_| std::path::absolute(given)).unwrap_or_else(|_| given.to_path_buf())
}

fn flag(rest: &[String], name: &str) -> Option<String> {
    rest.iter().position(|a| a == name).and_then(|i| rest.get(i + 1)).cloned()
}

fn has(rest: &[String], name: &str) -> bool {
    rest.iter().any(|a| a == name)
}

fn parse_dir(s: &str) -> Result<Dir, Vec<CheckResult>> {
    Ok(match s.to_ascii_lowercase().as_str() {
        "north" | "n" => Dir::North,
        "south" | "s" => Dir::South,
        "east" | "e" => Dir::East,
        "west" | "w" => Dir::West,
        other => return Err(fail("board_bad_side", other, "side must be north, south, east or west")),
    })
}

fn parse_region(s: &str) -> Result<Region, Vec<CheckResult>> {
    Region::ALL
        .into_iter()
        .find(|r| format!("{r:?}").to_ascii_lowercase() == s.to_ascii_lowercase().replace('-', ""))
        .ok_or_else(|| {
            fail(
                "board_bad_region",
                s,
                "region must be one of centre, north, south, east, west, north-east, north-west, south-east, south-west",
            )
        })
}

/// A millimetre value, as every position/size flag below takes it.
fn mm_arg(s: &str) -> Result<Nm, Vec<CheckResult>> {
    s.trim().parse::<f64>().map(eda_model::units::from_mm).map_err(|_| fail("board_usage", s, "expected a number, in millimetres"))
}

/// "x,y" in millimetres.
fn parse_point_mm(s: &str) -> Result<Point, Vec<CheckResult>> {
    let (x, y) = s.split_once(',').ok_or_else(|| fail("board_usage", s, "expected x,y in millimetres"))?;
    Ok(Point { x: mm_arg(x)?, y: mm_arg(y)? })
}

/// A whitespace-separated run of "x,y" pairs, millimetres: `--pts "0,0 10,0 10,10"`.
fn parse_pts_mm(s: &str) -> Result<Vec<Point>, Vec<CheckResult>> {
    s.split_whitespace().map(parse_point_mm).collect()
}

/// Degrees, as typed; stored as millidegrees, wrapped into 0..360000.
fn parse_angle(s: Option<&str>) -> Result<u32, Vec<CheckResult>> {
    let deg: f64 = s.unwrap_or("0").trim().parse().map_err(|_| fail("board_usage", "--angle", "expected a number, in degrees"))?;
    Ok(((deg * 1000.0).round() as i64).rem_euclid(360_000) as u32)
}

fn parse_shape(kind: &str, layer: String, stroke_width: Nm, filled: bool, pts: Vec<Point>) -> Result<Shape, Vec<CheckResult>> {
    Ok(match kind {
        "segment" => {
            let [start, end] = two_pts(&pts, "segment", "start,end")?;
            Shape::Segment { id: String::new(), layer, stroke_width, filled, start, end }
        }
        "arc" => {
            if pts.len() != 3 {
                return Err(fail("board_usage", "--pts", "an arc needs exactly 3 points: start,mid,end"));
            }
            Shape::Arc { id: String::new(), layer, stroke_width, filled, start: pts[0], mid: pts[1], end: pts[2] }
        }
        "rect" => {
            let [start, end] = two_pts(&pts, "rect", "start,end")?;
            Shape::Rect { id: String::new(), layer, stroke_width, filled, start, end }
        }
        "circle" => {
            let [center, end] = two_pts(&pts, "circle", "center,end")?;
            Shape::Circle { id: String::new(), layer, stroke_width, filled, center, end }
        }
        "polygon" => {
            if pts.len() < 3 {
                return Err(fail("board_usage", "--pts", "a polygon needs at least 3 points"));
            }
            Shape::Polygon { id: String::new(), layer, stroke_width, filled, pts }
        }
        other => return Err(fail("board_usage", other, "--kind must be segment, arc, rect, circle or polygon")),
    })
}

fn two_pts(pts: &[Point], kind: &str, names: &str) -> Result<[Point; 2], Vec<CheckResult>> {
    if pts.len() != 2 {
        return Err(fail("board_usage", "--pts", format!("a {kind} needs exactly 2 points: {names}")));
    }
    Ok([pts[0], pts[1]])
}

fn parse_justify(s: Option<&str>) -> Result<TextJustify, Vec<CheckResult>> {
    Ok(match s.unwrap_or("center") {
        "left" => TextJustify::Left,
        "center" | "centre" => TextJustify::Center,
        "right" => TextJustify::Right,
        other => return Err(fail("board_usage", other, "--justify must be left, center or right")),
    })
}

/// `eda board <verb> ...`
pub fn run(
    rest: &[String],
    seed_outline: impl Fn(&ConstraintModel) -> Result<eda_model::ir::Design, Vec<CheckResult>>,
) -> Result<(), Vec<CheckResult>> {
    let verb = rest.first().map(String::as_str).unwrap_or("");
    let dir = dir_arg(rest);
    let strict = if has(rest, "--strict") { Strictness::Judged } else { Strictness::Off };

    match verb {
        "new" => {
            let intent = rest.get(1).ok_or_else(|| fail("board_usage", "new", "usage: eda board new <intent.yaml> -o <dir> [--origin x,y]"))?;
            let out = flag(rest, "-o").map(PathBuf::from).ok_or_else(|| fail("board_usage", "new", "eda board new needs -o <dir>"))?;
            let mut model: ConstraintModel = serde_yaml::from_str(
                &std::fs::read_to_string(intent).map_err(|e| fail("board_no_intent", intent, e.to_string()))?,
            )
            .map_err(|e| fail("board_bad_intent", intent, e.to_string()))?;
            crate::resolve_footprint_libraries(&mut model);
            crate::resolve_symbol_libraries(&mut model);
            std::fs::create_dir_all(&out).map_err(|e| fail("board_mkdir", &out.display().to_string(), e.to_string()))?;
            let mut design = seed_outline(&model)?;
            // Where the outline goes on the page (UI-LEFT-2 CC4). KiCad shows the drawing sheet on a new board and puts what first
            // comes onto it in the middle of the page (`eda_model::board::on_page`); `--origin x,y` (mm) puts the outline's
            // top-left corner there instead, for scripts written against fixed coordinates (`--origin 0,0`: the page's corner).
            let origin = match flag(rest, "--origin") {
                Some(at) => {
                    let (x, y) = at.split_once(',').ok_or_else(|| fail("board_usage", "--origin", "--origin takes x,y in millimetres"))?;
                    let mm = |s: &str| -> Result<Nm, Vec<CheckResult>> {
                        s.trim().parse::<f64>().map(eda_model::units::from_mm).map_err(|_| fail("board_usage", "--origin", "x and y must be numbers, in millimetres"))
                    };
                    Some((mm(x)?, mm(y)?))
                }
                None => None,
            };
            if let Some(p) = design.placement.as_mut() {
                p.outline = match origin {
                    Some((x, y)) => {
                        let (x0, y0) = (p.outline.iter().map(|q| q.x).min().unwrap_or_default(), p.outline.iter().map(|q| q.y).min().unwrap_or_default());
                        p.outline.iter().map(|q| Point { x: q.x - x0 + x, y: q.y - y0 + y }).collect()
                    }
                    None => {
                        let page = design.drawings.as_ref().and_then(|d| d.page.clone()).unwrap_or_default();
                        let (w, h) = page.size_nm().map_err(|e| fail("board_page", "page", e))?;
                        eda_model::board::on_page(&p.outline, w, h)
                    }
                };
            }
            let abs = std::fs::canonicalize(intent).unwrap_or_else(|_| PathBuf::from(intent));
            let meta = Meta {
                intent: abs.display().to_string(),
                snap_nm: model.solver.place_snap_nm,
                spacing_nm: model.solver.place_spacing_nm,
            };
            std::fs::write(meta_path(&out), serde_json::to_string_pretty(&meta).expect("meta encodes"))
                .map_err(|e| fail("board_write", "board.json", e.to_string()))?;
            save(&out, &design)?;
            eprintln!("board: {} part(s) to place in {}", model.parts.len(), out.display());
            Ok(())
        }
        "status" => {
            let (meta, design, model) = load(&dir)?;
            let board = Board::new(design, &model, meta.snap_nm, meta.spacing_nm);
            print_status(&board, &model)
        }
        "check" => {
            let (meta, design, model) = load(&dir)?;
            let board = Board::new(design, &model, meta.snap_nm, meta.spacing_nm);
            let checks = judged_checks(&board, &model);
            let failed: Vec<CheckResult> = checks.iter().filter(|c| matches!(c.status, eda_model::CheckStatus::Fail)).cloned().collect();
            for c in &failed {
                eprintln!("FAIL {} @ {}: {}", c.check, c.location.clone().unwrap_or_default(), c.hint.clone().unwrap_or_default());
            }
            if failed.is_empty() {
                let (done, placed, _) = progress(&board, &model);
                eprintln!("check: {placed}/{} placed ({:.0}%), no failures", model.parts.len(), done * 100.0);
                Ok(())
            } else {
                Err(failed)
            }
        }
        "place" => {
            let part = rest.get(1).cloned().ok_or_else(|| fail("board_usage", "place", "usage: eda board place <REF> [--region R | --edge E | --near P --side S | --at x,y]"))?;
            let cmd = if let Some(r) = flag(rest, "--region") {
                Cmd::PlaceRegion { part, region: parse_region(&r)? }
            } else if let Some(e) = flag(rest, "--edge") {
                let fraction = flag(rest, "--along").map(|f| f.parse::<f64>().unwrap_or(0.5)).unwrap_or(0.5);
                Cmd::PlaceEdge { part, edge: parse_dir(&e)?, fraction }
            } else if let Some(n) = flag(rest, "--near") {
                let side = flag(rest, "--side").ok_or_else(|| fail("board_usage", "place", "--near also needs --side north|south|east|west"))?;
                Cmd::Place { part, anchor: n, side: parse_dir(&side)? }
            } else if let Some(at) = flag(rest, "--at") {
                let (x, y) = at.split_once(',').ok_or_else(|| fail("board_usage", "--at", "--at takes x,y in millimetres"))?;
                let mm = |s: &str| -> Result<Nm, Vec<CheckResult>> {
                    s.trim().parse::<f64>().map(eda_model::units::from_mm).map_err(|_| fail("board_usage", "--at", "x and y must be numbers, in millimetres"))
                };
                Cmd::PlaceAt { part, x: mm(x)?, y: mm(y)? }
            } else {
                return Err(fail("board_usage", "place", "say where: --region R, --edge E, --near P --side S, or --at x,y"));
            };
            step_with(&dir, cmd, strict, &actor()).map(|s| eprintln!("{s}"))
        }
        "move" => {
            let part = rest.get(1).cloned().ok_or_else(|| fail("board_usage", "move", "usage: eda board move <REF> (--dir north|south|east|west [--steps N] | --to x,y)"))?;
            if let Some(to) = flag(rest, "--to") {
                let (x, y) = to.split_once(',').ok_or_else(|| fail("board_usage", "--to", "--to takes x,y in millimetres"))?;
                let mm = |s: &str| -> Result<Nm, Vec<CheckResult>> {
                    s.trim().parse::<f64>().map(eda_model::units::from_mm).map_err(|_| fail("board_usage", "--to", "x and y must be numbers, in millimetres"))
                };
                return step_with(&dir, Cmd::MoveTo { part, x: mm(x)?, y: mm(y)? }, strict, &actor()).map(|s| eprintln!("{s}"));
            }
            let d = flag(rest, "--dir").ok_or_else(|| fail("board_usage", "move", "move needs --dir north|south|east|west, or --to x,y"))?;
            let steps = flag(rest, "--steps").and_then(|s| s.parse().ok()).unwrap_or(1);
            step_with(&dir, Cmd::Nudge { part, dir: parse_dir(&d)?, steps }, strict, &actor()).map(|s| eprintln!("{s}"))
        }
        "rotate" => {
            let part = rest.get(1).cloned().ok_or_else(|| fail("board_usage", "rotate", "usage: eda board rotate <REF> [--quarters N]"))?;
            let q = flag(rest, "--quarters").and_then(|s| s.parse().ok()).unwrap_or(1);
            step_with(&dir, Cmd::Rotate { part, quarter_turns: q }, strict, &actor()).map(|s| eprintln!("{s}"))
        }
        "swap" => {
            let a = rest.get(1).cloned().ok_or_else(|| fail("board_usage", "swap", "usage: eda board swap <A> <B>"))?;
            let b = rest.get(2).cloned().ok_or_else(|| fail("board_usage", "swap", "usage: eda board swap <A> <B>"))?;
            step_with(&dir, Cmd::Swap { a, b }, strict, &actor()).map(|s| eprintln!("{s}"))
        }
        "rip" => {
            let part = rest.get(1).cloned().ok_or_else(|| fail("board_usage", "rip", "usage: eda board rip <REF>"))?;
            step_with(&dir, Cmd::Rip { part }, strict, &actor()).map(|s| eprintln!("{s}"))
        }
        "flip" => {
            let part = rest.get(1).cloned().ok_or_else(|| fail("board_usage", "flip", "usage: eda board flip <REF>"))?;
            step_with(&dir, Cmd::Flip { part }, strict, &actor()).map(|s| eprintln!("{s}"))
        }
        "track" => match rest.get(1).map(String::as_str).unwrap_or("") {
            "add" => {
                let net = flag(rest, "--net").ok_or_else(|| fail("board_usage", "track add", "needs --net N"))?;
                let layer = flag(rest, "--layer").ok_or_else(|| fail("board_usage", "track add", "needs --layer L"))?;
                let width = mm_arg(&flag(rest, "--width").ok_or_else(|| fail("board_usage", "track add", "needs --width, mm"))?)?;
                let pts = parse_pts_mm(&flag(rest, "--pts").ok_or_else(|| fail("board_usage", "track add", "needs --pts \"x1,y1 x2,y2 ...\", mm"))?)?;
                step_with(&dir, Cmd::AddTrack { net, layer, width, pts }, strict, &actor()).map(|s| eprintln!("{s}"))
            }
            "delete" => {
                let id = rest.get(2).cloned().ok_or_else(|| fail("board_usage", "track delete", "usage: eda board track delete <id>"))?;
                step_with(&dir, Cmd::DeleteTrack { id }, strict, &actor()).map(|s| eprintln!("{s}"))
            }
            "width" => {
                let id = rest.get(2).cloned().ok_or_else(|| fail("board_usage", "track width", "usage: eda board track width <id> --width mm"))?;
                let width = mm_arg(&flag(rest, "--width").ok_or_else(|| fail("board_usage", "track width", "needs --width, mm"))?)?;
                step_with(&dir, Cmd::SetTrackWidth { id, width }, strict, &actor()).map(|s| eprintln!("{s}"))
            }
            other => Err(fail("board_usage", other, "usage: eda board track <add|delete|width> ...")),
        },
        "via" => match rest.get(1).map(String::as_str).unwrap_or("") {
            "add" => {
                let net = flag(rest, "--net").ok_or_else(|| fail("board_usage", "via add", "needs --net N"))?;
                let Point { x, y } = parse_point_mm(&flag(rest, "--at").ok_or_else(|| fail("board_usage", "via add", "needs --at x,y, mm"))?)?;
                let drill = mm_arg(&flag(rest, "--drill").ok_or_else(|| fail("board_usage", "via add", "needs --drill, mm"))?)?;
                let diameter = mm_arg(&flag(rest, "--dia").ok_or_else(|| fail("board_usage", "via add", "needs --dia, mm"))?)?;
                let from_layer = flag(rest, "--from").ok_or_else(|| fail("board_usage", "via add", "needs --from LAYER"))?;
                let to_layer = flag(rest, "--to-layer").ok_or_else(|| fail("board_usage", "via add", "needs --to-layer LAYER"))?;
                step_with(&dir, Cmd::AddVia { net, x, y, drill, diameter, from_layer, to_layer }, strict, &actor()).map(|s| eprintln!("{s}"))
            }
            // The Draw Via tool's via (`Cmd::PlaceVia`): the net may be none, the DRC check refuses it unless --allow-drc, --split cuts that track at it
            // (round 6 C6-9: the activity log wrote this line with no verb to read it).
            "place" => {
                let net = flag(rest, "--net").unwrap_or_default();
                let Point { x, y } = parse_point_mm(&flag(rest, "--at").ok_or_else(|| fail("board_usage", "via place", "needs --at x,y, mm"))?)?;
                let drill = mm_arg(&flag(rest, "--drill").ok_or_else(|| fail("board_usage", "via place", "needs --drill, mm"))?)?;
                let diameter = mm_arg(&flag(rest, "--dia").ok_or_else(|| fail("board_usage", "via place", "needs --dia, mm"))?)?;
                let from_layer = flag(rest, "--from").ok_or_else(|| fail("board_usage", "via place", "needs --from LAYER"))?;
                let to_layer = flag(rest, "--to-layer").ok_or_else(|| fail("board_usage", "via place", "needs --to-layer LAYER"))?;
                let split_track = flag(rest, "--split");
                let hidden_layers = flag(rest, "--hidden").map(|h| h.split_whitespace().map(str::to_string).collect()).unwrap_or_default();
                let cmd = Cmd::PlaceVia { net, x, y, drill, diameter, from_layer, to_layer, split_track, allow_drc_violations: has(rest, "--allow-drc"), hidden_layers, barcode_shapes: Default::default(), free: has(rest, "--free") };
                step_with(&dir, cmd, strict, &actor()).map(|s| eprintln!("{s}"))
            }
            "delete" => {
                let id = rest.get(2).cloned().ok_or_else(|| fail("board_usage", "via delete", "usage: eda board via delete <id>"))?;
                step_with(&dir, Cmd::DeleteVia { id }, strict, &actor()).map(|s| eprintln!("{s}"))
            }
            "move" => {
                let id = rest.get(2).cloned().ok_or_else(|| fail("board_usage", "via move", "usage: eda board via move <id> --to x,y"))?;
                let Point { x, y } = parse_point_mm(&flag(rest, "--to").ok_or_else(|| fail("board_usage", "via move", "needs --to x,y, mm"))?)?;
                step_with(&dir, Cmd::MoveVia { id, x, y }, strict, &actor()).map(|s| eprintln!("{s}"))
            }
            // `PCB_VIA::SetIsFree` (Track & Via Properties' "Automatically update via nets" off): `eda board via free on|off <id>..`
            "free" => {
                let free = match rest.get(2).map(String::as_str) {
                    Some("on") => true,
                    Some("off") => false,
                    _ => return Err(fail("board_usage", "via free", "usage: eda board via free on|off <id>..")),
                };
                let ids: Vec<String> = rest.iter().skip(3).cloned().collect();
                if ids.is_empty() {
                    return Err(fail("board_usage", "via free", "usage: eda board via free on|off <id>.."));
                }
                step_with(&dir, Cmd::SetViaFree { ids, free }, strict, &actor()).map(|s| eprintln!("{s}"))
            }
            other => Err(fail("board_usage", other, "usage: eda board via <add|place|delete|move|free> ...")),
        },
        "zone" => match rest.get(1).map(String::as_str).unwrap_or("") {
            "add" => {
                let net = flag(rest, "--net").ok_or_else(|| fail("board_usage", "zone add", "needs --net N"))?;
                let layer = flag(rest, "--layer").ok_or_else(|| fail("board_usage", "zone add", "needs --layer L"))?;
                let outline = parse_pts_mm(&flag(rest, "--pts").ok_or_else(|| fail("board_usage", "zone add", "needs --pts \"x1,y1 x2,y2 ...\", mm"))?)?;
                step_with(&dir, Cmd::AddZone { net, layer, outline }, strict, &actor()).map(|s| eprintln!("{s}"))
            }
            "delete" => {
                let id = rest.get(2).cloned().ok_or_else(|| fail("board_usage", "zone delete", "usage: eda board zone delete <id>"))?;
                step_with(&dir, Cmd::DeleteZone { id }, strict, &actor()).map(|s| eprintln!("{s}"))
            }
            other => Err(fail("board_usage", other, "usage: eda board zone <add|delete> ...")),
        },
        "fill" => {
            let want_zone = flag(rest, "--zone");
            let want_layer = flag(rest, "--layer");
            let as_json = has(rest, "--json");
            print_fill(&dir, want_zone.as_deref(), want_layer.as_deref(), as_json, has(rest, "--last"))
        }
        "shape" => match rest.get(1).map(String::as_str).unwrap_or("") {
            "add" => {
                let kind = flag(rest, "--kind").ok_or_else(|| fail("board_usage", "shape add", "needs --kind segment|arc|rect|circle|polygon"))?;
                let layer = flag(rest, "--layer").ok_or_else(|| fail("board_usage", "shape add", "needs --layer L"))?;
                // No --width: the line thickness Board Setup > Text & Graphics > Defaults gives the layer's class (`BOARD_DESIGN_SETTINGS::GetLineThickness`).
                let stroke_width = match flag(rest, "--width") {
                    Some(w) => mm_arg(&w)?,
                    None => load(&dir)?.2.board.text_graphics.line_thickness_nm(&layer),
                };
                let filled = has(rest, "--filled");
                let pts = parse_pts_mm(&flag(rest, "--pts").ok_or_else(|| fail("board_usage", "shape add", "needs --pts \"x,y ...\", mm"))?)?;
                let shape = parse_shape(&kind, layer, stroke_width, filled, pts)?;
                step_with(&dir, Cmd::AddShape { shape }, strict, &actor()).map(|s| eprintln!("{s}"))
            }
            "delete" => {
                let id = rest.get(2).cloned().ok_or_else(|| fail("board_usage", "shape delete", "usage: eda board shape delete <id>"))?;
                step_with(&dir, Cmd::DeleteShape { id }, strict, &actor()).map(|s| eprintln!("{s}"))
            }
            "move" => {
                let id = rest.get(2).cloned().ok_or_else(|| fail("board_usage", "shape move", "usage: eda board shape move <id> --dx mm --dy mm"))?;
                let dx = mm_arg(&flag(rest, "--dx").ok_or_else(|| fail("board_usage", "shape move", "needs --dx, mm"))?)?;
                let dy = mm_arg(&flag(rest, "--dy").ok_or_else(|| fail("board_usage", "shape move", "needs --dy, mm"))?)?;
                step_with(&dir, Cmd::MoveShape { id, dx, dy }, strict, &actor()).map(|s| eprintln!("{s}"))
            }
            other => Err(fail("board_usage", other, "usage: eda board shape <add|delete|move> ...")),
        },
        "text" => match rest.get(1).map(String::as_str).unwrap_or("") {
            "add" => {
                let content = flag(rest, "--content").ok_or_else(|| fail("board_usage", "text add", "needs --content \"...\""))?;
                let at = parse_point_mm(&flag(rest, "--at").ok_or_else(|| fail("board_usage", "text add", "needs --at x,y, mm"))?)?;
                let angle = parse_angle(flag(rest, "--angle").as_deref())?;
                let layer = flag(rest, "--layer").ok_or_else(|| fail("board_usage", "text add", "needs --layer L"))?;
                // No --size or --width: what Board Setup > Text & Graphics > Defaults gives the layer's class (`GetTextSize`, `GetTextThickness`).
                let defaults = load(&dir)?.2.board.text_graphics;
                let size_nm = match flag(rest, "--size") {
                    Some(v) => mm_arg(&v)?,
                    None => defaults.text_size_nm(&layer).1,
                };
                let stroke_width = match flag(rest, "--width") {
                    Some(v) => mm_arg(&v)?,
                    None => defaults.text_thickness_nm(&layer),
                };
                let justify = parse_justify(flag(rest, "--justify").as_deref())?;
                let mirror = has(rest, "--mirror");
                let text = Text { id: String::new(), content, at, angle, layer, size_nm, stroke_width, justify, mirror };
                step_with(&dir, Cmd::AddText { text }, strict, &actor()).map(|s| eprintln!("{s}"))
            }
            "edit" => {
                let id = rest.get(2).cloned().ok_or_else(|| fail("board_usage", "text edit", "usage: eda board text edit <id> ..."))?;
                let content = flag(rest, "--content").ok_or_else(|| fail("board_usage", "text edit", "needs --content \"...\""))?;
                let angle = parse_angle(flag(rest, "--angle").as_deref())?;
                let layer = flag(rest, "--layer").ok_or_else(|| fail("board_usage", "text edit", "needs --layer L"))?;
                let size_nm = mm_arg(&flag(rest, "--size").ok_or_else(|| fail("board_usage", "text edit", "needs --size, mm"))?)?;
                let stroke_width = mm_arg(&flag(rest, "--width").unwrap_or_else(|| "0.15".into()))?;
                let justify = parse_justify(flag(rest, "--justify").as_deref())?;
                let mirror = has(rest, "--mirror");
                step_with(&dir, Cmd::EditText { id, content, angle, layer, size_nm, stroke_width, justify, mirror, bold: None }, strict, &actor()).map(|s| eprintln!("{s}"))
            }
            "delete" => {
                let id = rest.get(2).cloned().ok_or_else(|| fail("board_usage", "text delete", "usage: eda board text delete <id>"))?;
                step_with(&dir, Cmd::DeleteText { id }, strict, &actor()).map(|s| eprintln!("{s}"))
            }
            "move" => {
                let id = rest.get(2).cloned().ok_or_else(|| fail("board_usage", "text move", "usage: eda board text move <id> --to x,y"))?;
                let Point { x, y } = parse_point_mm(&flag(rest, "--to").ok_or_else(|| fail("board_usage", "text move", "needs --to x,y, mm"))?)?;
                step_with(&dir, Cmd::MoveText { id, x, y }, strict, &actor()).map(|s| eprintln!("{s}"))
            }
            other => Err(fail("board_usage", other, "usage: eda board text <add|edit|delete|move> ...")),
        },
        // `--nets A,B`, `--keep-existing`, `--window-mm F`, `--max-window-mm F`, `--width NET=MM`, `--max-passes N`, `--optimizer-passes N`, `--zones-cross`, `--drc`,
        // `--fanout` / `--no-fanout` (`route_stage`)
        "route" => {
            let req = crate::route_stage::RouteRequest::from_args(rest).map_err(|e| fail("board_usage", "route", e))?;
            if req.is_staged() {
                let drc = |d: &Path| {
                    let opts = eda_kicad_engine::DrcOptions { refill_zones: true, schematic_parity: false, all_track_errors: false };
                    crate::kicad_engine::drc_with_options(d, opts).unwrap_or_else(|e| serde_json::json!({ "error": reasons(&e) }))
                };
                crate::route_stage::route_staged(&dir, &actor(), &req, None, &drc).map(|v| {
                    eprintln!("{}", v["summary"].as_str().unwrap_or(""));
                    if has(rest, "--json") {
                        println!("{v}");
                    }
                })
            } else {
                route_board_with(&dir, &actor(), req.max_passes, req.zones_are_obstacles, req.fanout, None).map(|s| eprintln!("{s}"))
            }
        }
        // CLI undo/redo has no "tab" to scope by -- `None` is the original,
        // single-timeline behavior (the most recent edit of any kind),
        // unchanged from before `Domain`-scoped undo existed for the
        // studio UI's own `/api/undo`/`/api/redo` (see their own doc).
        "undo" => undo(&dir, &actor(), None).map(|s| eprintln!("{s}")),
        "redo" => redo(&dir, &actor(), None).map(|s| eprintln!("{s}")),
        // Any kicad-cli export of the current design:
        // `eda board export --kicad gerbers [-- kicad-cli args...]` (a `pcb
        // export` kind), `eda board export --kicad-sch netlist` (a `sch
        // export` kind).
        "import-ses" => {
            // `eda board import-ses FILE.ses`: File > Import > Specctra Session..., `Cmd::Specctra` (one undo step), the session's text in the command as the studio sends it.
            let file = rest.get(1).filter(|a| !a.starts_with('-')).map(PathBuf::from).ok_or_else(|| fail("board_usage", "import-ses", "usage: eda board import-ses <file.ses> [-C dir]"))?;
            let cmd = crate::specctra_api::import_cmd(&file)?;
            // KiCad 25ec2335 warns once when it skipped unresolvable items (`specctra_api::take_session_warning`, as the studio's reply carries it).
            step_with(&dir, cmd, strict, &actor()).map(|s| {
                eprintln!("{s}");
                if let Some(w) = crate::specctra_api::take_session_warning() {
                    eprintln!("{w}");
                }
                eprintln!("Session file imported and merged OK.");
            })
        }
        "export" if rest.get(1).map(String::as_str) == Some("specctra") => {
            // `eda board export specctra -o FILE.dsn`: the Specctra DSN of the board, written by kicad-cli (`pcb export specctra`), or by our own exporter where
            // this machine's kicad-cli has no such command (`specctra_api::engine`).
            let out = flag(rest, "-o").map(PathBuf::from).ok_or_else(|| fail("board_usage", "export specctra", "usage: eda board export specctra -o <file.dsn> [-C dir]"))?;
            let (warnings, engine) = crate::specctra_api::export_to(&dir, &out)?;
            for w in &warnings {
                eprintln!("warning: {w}");
            }
            eprintln!("BOARD exported OK: {} (engine: {engine})", out.display());
            Ok(())
        }
        "export" => {
            let pass: Vec<String> = rest.iter().skip_while(|a| *a != "--").skip(1).cloned().collect();
            let usage = || fail("board_usage", "export", "usage: eda board export --kicad <gerbers|drill|pos|step|glb|pdf|svg|ipc2581|odb|...> | --kicad-sch <netlist|bom|pdf|svg|...> [-- args]");
            let v = if let Some(kind) = rest.iter().position(|a| a == "--kicad-sch").and_then(|i| rest.get(i + 1)) {
                crate::kicad_engine::export_sch(&dir, kind, &pass)?
            } else {
                let kind = rest.iter().position(|a| a == "--kicad").and_then(|i| rest.get(i + 1)).ok_or_else(usage)?;
                crate::kicad_engine::export(&dir, kind, &pass)?
            };
            println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
            Ok(())
        }
        // ERC and DRC are kicad-cli's, run on the exported schematic/board
        // (`--kicad` is accepted and ignored: there is no other engine).
        "erc" => {
            println!("{}", serde_json::to_string_pretty(&crate::kicad_engine::erc(&dir)?).unwrap_or_default());
            Ok(())
        }
        "drc" => {
            // `--schematic-parity`: also compare the board with the schematic (the studio's "Test for parity between PCB and schematic").
            println!("{}", serde_json::to_string_pretty(&crate::kicad_engine::drc_with(&dir, has(rest, "--refill-zones"), has(rest, "--schematic-parity"))?).unwrap_or_default());
            Ok(())
        }
        // Our own checks, the ones KiCad does not have (`eda-lint`):
        // placement quality, net-class width, schematic readability.
        "lint" => {
            println!("{}", serde_json::to_string_pretty(&crate::kicad_engine::lint(&dir)?).unwrap_or_default());
            Ok(())
        }
        // Shared view state (`view_api`): print it, or select / switch tab /
        // zoom to items in the studio as this actor.
        "gui" => {
            let list = |k: &str| flag(rest, k).map(|v| v.split(',').filter(|s| !s.is_empty()).map(str::to_string).collect::<Vec<_>>());
            let mut patch = serde_json::Map::new();
            if let Some(sel) = list("--select") {
                patch.insert("selection".into(), serde_json::json!(sel));
            }
            if let Some(tab) = flag(rest, "--tab") {
                patch.insert("tab".into(), serde_json::json!(tab));
            }
            if let Some(z) = list("--zoom-to") {
                patch.insert("zoom_to".into(), serde_json::json!(z));
            }
            let v = if patch.is_empty() { crate::view_api::get(&dir) } else { crate::view_api::set(&dir, &serde_json::Value::Object(patch), &actor()) };
            println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
            Ok(())
        }
        "serve" => {
            let port = flag(rest, "--port").and_then(|p| p.parse().ok()).unwrap_or(8765);
            let ui = flag(rest, "--ui").map(PathBuf::from);
            // `--workspace <dir>`: several projects in one folder, one open at a time (`crate::workspace`); `-C` then names the one to open first, and
            // without it the most recently opened one is (or none).
            match flag(rest, "--workspace").map(PathBuf::from) {
                Some(ws) => crate::studio::serve_in(flag(rest, "-C").map(PathBuf::from).as_deref(), Some(&ws), port, ui),
                None => crate::studio::serve(&dir, port, ui),
            }
        }
        other => Err(fail(
            "board_usage",
            other,
            "usage: eda board <new|status|check|place|move|rotate|flip|swap|rip|track|via|zone|fill|shape|text|route|undo|redo|drc|erc|lint|export|gui|serve> [-C dir] [--strict]",
        )),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use eda_model::ir::{Design, FootprintInstance, PlacementSection, Provenance, Side, Nm};
    use eda_model::{Footprint, Net, Pad, PadKind, PadShape, Part, Pin, PinKind};
    use eda_model::units::mm;

    pub(crate) fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("eda_cli_board_copper_test_{}_{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A two-part, two-net board, footprints placed directly (no placer
    /// involved) at known coordinates, so a hand-added track's endpoints
    /// can be pointed exactly at a pad. U1 and U2 each have pad 1 on GND
    /// and pad 2 on VCC; U1's pads sit at board (4000,5000) and
    /// (6000,5000).
    pub(crate) fn setup(dir: &Path) {
        let fp = Footprint {
            name: "2PAD".into(),
            pads: vec![
                Pad { opposite_side: false, ext: Default::default(), number: "1".into(), at: (mm(-1.0), Nm::ZERO), size: (mm(0.8), mm(0.8)), shape: PadShape::Rect, kind: PadKind::Smd, drill: None, drill_slot: None, rot: 0, roundrect_ratio: None },
                Pad { opposite_side: false, ext: Default::default(), number: "2".into(), at: (mm(1.0), Nm::ZERO), size: (mm(0.8), mm(0.8)), shape: PadShape::Rect, kind: PadKind::Smd, drill: None, drill_slot: None, rot: 0, roundrect_ratio: None },
            ],
            courtyard: Some((mm(2.0), mm(1.0))),
            model: None,
            courtyard_outlines: vec![],
            models3d: vec![],
            art: Default::default(),
            library: None,
        };
        let part = |r: &str| Part {
            reference: r.into(),
            mpn: None,
            lcsc: None,
            value: None,
            package: Some("2PAD".into()),
            footprint: Some("2PAD".into()),
            pins: vec![Pin { number: "1".into(), name: None, kind: PinKind::Passive }, Pin { number: "2".into(), name: None, kind: PinKind::Passive }],
            body_nm: None, symbol: None, datasheet: None,
            edge: None,
        };
        let model = ConstraintModel {
            parts: vec![part("U1"), part("U2")],
            nets: vec![Net { name: "GND".into(), pins: vec!["U1.1".into(), "U2.1".into()] }, Net { name: "VCC".into(), pins: vec!["U1.2".into(), "U2.2".into()] }],
            footprints: vec![fp],
            ..Default::default()
        };
        let intent_path = dir.join("intent.yaml");
        std::fs::write(&intent_path, serde_yaml::to_string(&model).unwrap()).unwrap();

        let design = Design {
            footprint_library: None, sheet_contents: None, bus_aliases: vec![], symbol_library: None,
            schema: eda_model::ir::SCHEMA_VERSION,
            provenance: Provenance { engine_version: "t".into(), intent_hash: "x".into(), seed: 0, stage_hashes: vec![] },
            schematic: None,
            nets: None,
            placement: Some(PlacementSection {
                outline: vec![Point { x: Nm::ZERO, y: Nm::ZERO }, Point { x: mm(20.0), y: Nm::ZERO }, Point { x: mm(20.0), y: mm(20.0) }, Point { x: Nm::ZERO, y: mm(20.0) }],
                footprints: vec![
                    FootprintInstance { id: "U1".into(), at: Point { x: mm(5.0), y: mm(5.0) }, rot: 0, side: Side::Top, label: Default::default() },
                    FootprintInstance { id: "U2".into(), at: Point { x: mm(15.0), y: mm(5.0) }, rot: 0, side: Side::Top, label: Default::default() },
                ],
                modules: vec![],
            }),
            routing: None,
            drawings: None,
        };
        save(dir, &design).unwrap();
        let meta = Meta { intent: intent_path.display().to_string(), snap_nm: mm(0.1), spacing_nm: mm(0.3) };
        std::fs::write(meta_path(dir), serde_json::to_string_pretty(&meta).unwrap()).unwrap();
    }

    /// dog-board-todo item 5: a move with Strict off that puts a courtyard over another is made, and the step notes the conflict for the `/api/cmd`
    /// reply's `collides` (KiCad's move tool shows it: `DRC_INTERACTIVE_COURTYARD_CLEARANCE`); a move that leaves none notes none.
    #[test]
    fn a_move_that_overlaps_a_courtyard_is_made_and_its_conflict_noted_for_the_reply() {
        let dir = scratch("move_collides");
        setup(&dir);
        eda_ops::notice::clear();
        // U2 (courtyard 4 x 2 mm) next to U1 at (5, 5): their boxes overlap
        step(&dir, Cmd::MoveTo { part: "U2".into(), x: mm(7.0), y: mm(5.0) }, false, "ui").unwrap();
        assert_eq!(eda_ops::notice::take_courtyard_overlaps(), [("U2".to_string(), vec!["U1".to_string()])]);
        let (_, design, _) = load(&dir).unwrap();
        assert_eq!(design.placement.unwrap().footprints.iter().find(|f| f.id == "U2").unwrap().at, Point { x: mm(7.0), y: mm(5.0) }, "the move was made");
        // Move Exactly away again: nothing to report
        eda_ops::notice::clear();
        step(&dir, Cmd::MoveExact { parts: vec!["U2".into()], dx: mm(8.0), dy: Nm::ZERO, rotate_millideg: 180_000, pivot: None }, false, "ui").unwrap();
        assert!(eda_ops::notice::take_courtyard_overlaps().is_empty());
        // a turn that swings U2's courtyard over U1's: at (5, 7.6) it is y 6.6..8.6, clear of U1's 4..6; turned a quarter it is y 5.6..9.6
        step(&dir, Cmd::MoveTo { part: "U2".into(), x: mm(5.0), y: mm(7.6) }, false, "ui").unwrap();
        assert!(eda_ops::notice::take_courtyard_overlaps().is_empty());
        eda_ops::notice::clear();
        step(&dir, Cmd::Rotate { part: "U2".into(), quarter_turns: 1 }, false, "ui").unwrap();
        assert_eq!(eda_ops::notice::take_courtyard_overlaps(), [("U2".to_string(), vec!["U1".to_string()])]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Round 7 R7-3 / P4: the studio's state says whether a board text is bold (`TextExtra::bold`, what the Text Properties dialog's Bold button starts as), and
    /// `edit_text`'s `bold` sets it.
    #[test]
    fn the_studio_state_says_whether_a_board_text_is_bold() {
        let dir = scratch("text_bold_state");
        setup(&dir);
        let text = Text { id: String::new(), content: "R7".into(), at: Point { x: mm(3.0), y: mm(12.0) }, angle: 0, layer: "F.Cu".into(), size_nm: mm(1.5), stroke_width: mm(0.3), justify: Default::default(), mirror: false };
        step(&dir, Cmd::AddText { text }, false, "ui").unwrap();
        let id = load(&dir).unwrap().1.drawings.unwrap().texts[0].id.clone();
        let bold = |dir: &Path| {
            let job: std::sync::Arc<std::sync::Mutex<String>> = Default::default();
            crate::studio::state(dir, &job, crate::text_vars_json::clock_of("/api/state")).unwrap()["drawings"]["texts"][0]["bold"].clone()
        };
        assert_eq!(bold(&dir), serde_json::json!(false));
        let edit = Cmd::EditText { id, content: "R7".into(), angle: 0, layer: "F.Cu".into(), size_nm: mm(1.5), stroke_width: mm(0.3), justify: Default::default(), mirror: false, bold: Some(true) };
        step(&dir, edit, false, "ui").unwrap();
        assert_eq!(bold(&dir), serde_json::json!(true));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_hand_added_track_on_the_wrong_net_fails_the_same_gate_autorouted_copper_would() {
        let dir = scratch("wrong_net");
        setup(&dir);
        // U1's pad 2 (VCC) sits at board (6000, 5000); a GND track landed
        // on it is copper of two different nets touching -- exactly what
        // `routing_clearance` exists to catch, whoever drew the track.
        let cmd = Cmd::AddTrack { net: "GND".into(), layer: "F.Cu".into(), width: mm(0.2), pts: vec![Point { x: mm(2.0), y: mm(5.0) }, Point { x: mm(6.0), y: mm(5.0) }] };
        step(&dir, cmd, false, "test").expect("adding the track itself is legal; only the copper it creates is bad");

        let (meta, design, model) = load(&dir).unwrap();
        let board = Board::new(design, &model, meta.snap_nm, meta.spacing_nm);
        let checks = all_checks(&board, &model);
        assert!(
            checks.iter().any(|c| c.check == "routing_clearance" && matches!(c.status, CheckStatus::Fail)),
            "a track landing on a foreign-net pad must fail routing_clearance, same as the router's own output would: {checks:?}"
        );

        // Same command with --strict: refused up front instead of merely
        // reported, exactly like a placement move that makes things worse.
        let dir2 = scratch("wrong_net_strict");
        setup(&dir2);
        let cmd = Cmd::AddTrack { net: "GND".into(), layer: "F.Cu".into(), width: mm(0.2), pts: vec![Point { x: mm(2.0), y: mm(5.0) }, Point { x: mm(6.0), y: mm(5.0) }] };
        let err = step(&dir2, cmd, true, "test").unwrap_err();
        assert_eq!(err[0].check, "board_worse");
    }

    /// The CLI's `--strict` also judges with kicad-cli (skipped without one);
    /// the studio's Strict switch (`step`, in-process gates only) does not,
    /// because a kicad-cli run per drag would take seconds.
    #[test]
    fn cli_strict_refuses_a_move_kicad_cli_calls_a_courtyard_overlap_and_the_studios_does_not() {
        if eda_kicad_engine::find_cli().is_none() {
            eprintln!("kicad-cli not found; skipping");
            return;
        }
        // U2 onto U1's spot. The in-process gates have nothing to say about
        // stacked courtyards (KiCad's `courtyards_overlap`); kicad-cli does.
        let cmd = Cmd::MoveTo { part: "U2".into(), x: mm(5.0), y: mm(5.0) };
        let studio = scratch("strict_studio");
        setup(&studio);
        step(&studio, cmd.clone(), true, "test").expect("the studio's strict counts in-process gates only");
        let cli = scratch("strict_cli");
        setup(&cli);
        let err = step_with(&cli, cmd, Strictness::Judged, "test").unwrap_err();
        assert_eq!(err[0].check, "board_worse", "{err:?}");
        assert!(err[0].hint.as_deref().unwrap_or("").contains("placement_courtyard_overlap"), "{err:?}");
    }

    /// kicad-cli's violation counts by type on the board in `dir`, as the studio's DRC reports them.
    pub(super) fn drc_counts(dir: &Path) -> std::collections::BTreeMap<String, u64> {
        let report = crate::kicad_engine::drc_with(dir, false, false).expect("kicad-cli ran");
        report["counts"].as_object().unwrap().iter().map(|(k, v)| (k.clone(), v.as_u64().unwrap())).collect()
    }

    /// Two tracks on different nets, 450 um centre to centre and 200 um wide: 250 um of air between them.
    fn two_close_tracks(dir: &Path) {
        step(dir, Cmd::AddTrack { net: "GND".into(), layer: "F.Cu".into(), width: mm(0.2), pts: vec![Point { x: mm(2.0), y: mm(12.0) }, Point { x: mm(12.0), y: mm(12.0) }] }, false, "test").unwrap();
        step(dir, Cmd::AddTrack { net: "VCC".into(), layer: "F.Cu".into(), width: mm(0.2), pts: vec![Point { x: mm(2.0), y: mm(12.45) }, Point { x: mm(12.0), y: mm(12.45) }] }, false, "test").unwrap();
    }

    /// Board Setup's edits reach kicad-cli: the two tracks of [`two_close_tracks`] are clean under the board's 200 um
    /// clearance and a `clearance` violation once the Default class asks for 300 um; Undo takes the edit back. The overlay
    /// lives in `design.json`, `board::load` lays it over the intent's rules, the derived `.kicad_pcb` carries the class.
    #[test]
    fn a_changed_clearance_in_board_setup_changes_what_kicad_cli_reports_and_undo_takes_it_back() {
        if eda_kicad_engine::find_cli().is_none() {
            eprintln!("kicad-cli not found; skipping");
            return;
        }
        let dir = scratch("board_setup_clearance");
        setup(&dir);
        two_close_tracks(&dir);
        let clearance = |dir: &Path| drc_counts(dir).get("clearance").copied().unwrap_or(0);
        assert_eq!(clearance(&dir), 0, "250 um apart is fine under 200 um");

        let (_, _, model) = load(&dir).unwrap();
        let mut settings = eda_model::rules::net_class_settings_of(&model.board);
        settings.default.clearance = Some(mm(0.3));
        step(&dir, Cmd::SetNetClasses { settings }, false, "ui").unwrap();
        assert_eq!(load(&dir).unwrap().2.board.clearance, mm(0.3), "board::load lays the overlay over the intent's rules");
        assert!(clearance(&dir) >= 1, "250 um apart is too close for a 300 um clearance");
        undo(&dir, "test", Some(Domain::Pcb)).unwrap();
        assert_eq!(clearance(&dir), 0, "Undo takes the edit back, overlay and all");
        assert_eq!(load(&dir).unwrap().2.board.clearance, model.board.clearance);
    }

    /// The Text Variables page is one undo step, it replaces the board folder's `path-variables.json` as the project's variables, the derived project
    /// carries it for kicad-cli, and Configure Paths is the same list seen through the names it can list.
    #[test]
    fn the_text_variables_page_is_one_undo_step_and_configure_paths_edits_the_same_list() {
        use std::collections::BTreeMap;
        let dir = scratch("text_variables_undo");
        setup(&dir);
        let rows = |r: &[(&str, &str)]| -> BTreeMap<String, String> { r.iter().map(|(n, v)| (n.to_string(), v.to_string())).collect() };
        let seed = rows(&[("SEED", "1")]);
        eda_kicad::library_table::write_project_variables(&dir, &seed).unwrap();
        assert_eq!(crate::text_variables::project_variables(&dir), seed, "a board whose page was never used has its folder's variables");

        let page = rows(&[("REV", "B"), ("Designer name", "Ada")]);
        step(&dir, Cmd::SetTextVariables { variables: page.clone() }, false, "ui").unwrap();
        assert_eq!(crate::text_variables::project_variables(&dir), page, "the page replaces the seed");
        let (_, design, model) = load(&dir).unwrap();
        let pro: serde_json::Value = serde_json::from_str(&eda_kicad::export_kicad_pro_for(&design, &model)).unwrap();
        assert_eq!(pro["text_variables"], serde_json::json!({ "REV": "B", "Designer name": "Ada" }), "the derived project carries the page, for kicad-cli");
        assert!(step(&dir, Cmd::SetTextVariables { variables: rows(&[("A.B", "x")]) }, false, "ui").is_err());
        assert_eq!(crate::text_variables::project_variables(&dir), page, "a refused page changes nothing");

        // Configure Paths lists the names it can (REV, not "Designer name") and saves through the same verb, keeping the ones it cannot list.
        let m = crate::library_tables::tests::machine("vars_in_board", true);
        let env = m.env();
        let view = crate::library_tables::view_with(&env, &dir);
        assert_eq!(view["variables"]["project"], serde_json::json!([{ "name": "REV", "value": "B" }]));
        let body = serde_json::to_vec(&serde_json::json!({ "variables": [{ "name": "REV", "value": "C" }, { "name": "TEAM", "value": "/srv/libs" }] })).unwrap();
        let reply = crate::library_tables::set_variables_with(&env, &dir, &body);
        assert_eq!(reply["ok"], true, "{reply}");
        assert_eq!(crate::text_variables::project_variables(&dir), rows(&[("REV", "C"), ("TEAM", "/srv/libs"), ("Designer name", "Ada")]));

        // Each edit is one step: Undo takes the Configure Paths edit back, then the page; the seed is the set again.
        undo(&dir, "test", Some(Domain::Pcb)).unwrap();
        assert_eq!(crate::text_variables::project_variables(&dir), page);
        undo(&dir, "test", Some(Domain::Pcb)).unwrap();
        assert_eq!(crate::text_variables::project_variables(&dir), seed, "back before the page: the folder's variables");
        let _ = std::fs::remove_dir_all(&m.root);
    }

    /// The (name, type, shown name) of every entry of a board file's `(layers ..)`, as KiCad reads or writes it.
    fn layer_entries(pcb: &str) -> Vec<(String, String, Option<String>)> {
        let start = pcb.find("(layers").expect("a layers section");
        let (mut depth, mut tokens, mut entries, mut word, mut quoted) = (0, Vec::<String>::new(), Vec::new(), String::new(), false);
        for c in pcb[start..].chars() {
            if quoted {
                if c == '"' { quoted = false; tokens.push(std::mem::take(&mut word)); } else { word.push(c); }
                continue;
            }
            match c {
                '"' => quoted = true,
                '(' => depth += 1,
                ')' | ' ' | '\n' | '\t' => {
                    if !word.is_empty() { tokens.push(std::mem::take(&mut word)); }
                    if c == ')' {
                        if depth == 2 && tokens.len() >= 3 { entries.push((tokens[1].clone(), tokens[2].clone(), tokens.get(3).cloned())); }
                        if depth == 2 { tokens.clear(); }
                        depth -= 1;
                        if depth == 0 { return entries; }
                    }
                }
                _ => word.push(c),
            }
        }
        entries
    }

    fn four_copper_layers(dir: &Path) {
        let path = dir.join("intent.yaml");
        let mut model: ConstraintModel = serde_yaml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        model.board.layers = eda_model::rules::copper_layer_names(4);
        std::fs::write(&path, serde_yaml::to_string(&model).unwrap()).unwrap();
    }

    fn a_layers_page() -> eda_model::layers::LayerSetup {
        use eda_model::layers::{LayerSetup, LayerType};
        let mut page = LayerSetup::default();
        page.enabled.extend(["User.1", "User.2", "User.3"].map(String::from));
        page.names.extend([("User.1", "Notes"), ("In1.Cu", "GND plane"), ("F.SilkS", "Top art")].map(|(l, n)| (l.to_string(), n.to_string())));
        page.types.extend([("In1.Cu", LayerType::Power), ("In2.Cu", LayerType::Mixed), ("User.2", LayerType::Front), ("User.3", LayerType::Back)].map(|(l, t)| (l.to_string(), t)));
        page
    }

    /// The Board Editor Layers page is one undo step, the state carries it, the derived board file is `formatBoardLayers`'s and `${LAYER}` shows the user's name.
    #[test]
    fn the_board_layers_page_is_one_undo_step_and_reaches_the_state_the_board_file_and_the_shown_text() {
        let dir = scratch("board_layers_undo");
        setup(&dir);
        four_copper_layers(&dir);
        let job: std::sync::Arc<std::sync::Mutex<String>> = Default::default();
        let clock = crate::text_vars_json::clock_of("/api/state");
        let before = crate::studio::state(&dir, &job, clock.clone()).unwrap();
        assert_eq!(before["board_rules"]["layer_setup"]["enabled"].as_array().unwrap().len(), 18, "a board starts with every standard technical layer");
        assert!(before["board_rules"]["overlay"].as_array().unwrap().iter().all(|o| o != "board_layers"));

        let page = a_layers_page();
        step(&dir, Cmd::SetBoardLayers { settings: page.clone() }, false, "ui").unwrap();
        let after = crate::studio::state(&dir, &job, clock.clone()).unwrap();
        let setup = &after["board_rules"]["layer_setup"];
        assert_eq!(setup["names"], serde_json::json!({ "F.SilkS": "Top art", "In1.Cu": "GND plane", "User.1": "Notes" }));
        assert_eq!(setup["types"], serde_json::json!({ "In1.Cu": "power", "In2.Cu": "mixed", "User.2": "front", "User.3": "back" }));
        assert_eq!(setup["enabled"].as_array().unwrap().len(), 21);
        assert!(after["board_rules"]["overlay"].as_array().unwrap().iter().any(|o| o == "board_layers"));

        // The derived board file lists them the way KiCad writes them.
        let (_, design, model) = load(&dir).unwrap();
        let pcb = eda_kicad::export_kicad_pcb(&design, &model, &eda_kicad::ExportMeta { date: "2026-10-10", title: "intent" }).expect("the board file");
        let entries = layer_entries(&pcb);
        let entry = |name: &str| entries.iter().find(|e| e.0 == name).cloned().unwrap_or_else(|| panic!("{name} in {entries:?}"));
        assert_eq!(entry("In1.Cu"), ("In1.Cu".into(), "power".into(), Some("GND plane".into())));
        assert_eq!(entry("In2.Cu"), ("In2.Cu".into(), "mixed".into(), None));
        assert_eq!(entry("User.1"), ("User.1".into(), "user".into(), Some("Notes".into())));
        assert_eq!(entry("User.2"), ("User.2".into(), "front".into(), None));
        assert_eq!(entry("User.3"), ("User.3".into(), "back".into(), None));
        assert_eq!(entry("F.SilkS"), ("F.SilkS".into(), "user".into(), Some("Top art".into())));
        assert_eq!(entries.len(), 4 + 21);

        // A bad page is refused naming the layer and changes nothing; Undo takes the one step back.
        let mut bad = page.clone();
        bad.names.insert("User.2".into(), "Notes".into());
        let e = step(&dir, Cmd::SetBoardLayers { settings: bad }, false, "ui").unwrap_err();
        assert!(format!("{e:?}").contains("Layer name 'Notes' already in use."), "{e:?}");
        undo(&dir, "test", Some(Domain::Pcb)).unwrap();
        let undone = crate::studio::state(&dir, &job, clock).unwrap();
        assert_eq!(undone["board_rules"]["layer_setup"], before["board_rules"]["layer_setup"], "one Undo is the page taken back");
        assert!(undone["board_rules"]["overlay"].as_array().unwrap().iter().all(|o| o != "board_layers"));
    }

    /// kicad-cli loads a board whose `(layers ..)` has a renamed user layer, a power plane and an off-board layer: its own rewrite of the file (`pcb upgrade`) keeps the names and
    /// types, and a text with `${LAYER}` on the renamed layer is plotted with the user's name -- the same plot as the literal text on a board that never renamed it (slow tier).
    #[test]
    fn kicad_cli_loads_a_board_with_a_renamed_user_layer_and_a_changed_layer_type() {
        if std::env::var_os("EDA_SLOW_TESTS").is_none() {
            eprintln!("skipped: slow test; set EDA_SLOW_TESTS=1 to run it");
            return;
        }
        let Some(cli) = eda_kicad_engine::find_cli() else {
            eprintln!("kicad-cli not found; skipping");
            return;
        };
        let (with, plain) = (scratch("board_layers_cli_a"), scratch("board_layers_cli_b"));
        let text = |content: &str| Cmd::AddText { text: Text { id: String::new(), content: content.into(), at: Point { x: mm(3.0), y: mm(12.0) }, angle: 0, layer: "User.1".into(), size_nm: mm(1.0), stroke_width: mm(0.15), justify: Default::default(), mirror: false } };
        for dir in [&with, &plain] {
            setup(dir);
            four_copper_layers(dir);
        }
        let mut page_without_names = a_layers_page();
        page_without_names.names.clear();
        step(&with, Cmd::SetBoardLayers { settings: a_layers_page() }, false, "ui").unwrap();
        step(&with, text("on ${LAYER} / ${LAYER}"), false, "ui").unwrap();
        step(&plain, Cmd::SetBoardLayers { settings: page_without_names }, false, "ui").unwrap();
        step(&plain, text("on User.1 / User.1"), false, "ui").unwrap();

        // The plot of the renamed layer shows the user's name where the board says LAYER; the other board has the layer's own name written out.
        let plot = |dir: &Path| -> String {
            let args: Vec<String> = ["--layers", "User.1,Edge.Cuts"].iter().map(|s| s.to_string()).collect();
            let done = crate::kicad_engine::export(dir, "svg", &args).expect("kicad-cli plotted the board");
            std::fs::read_to_string(dir.join(done["files"][0].as_str().expect("one svg"))).unwrap()
        };
        let body = |svg: &str| svg.lines().filter(|l| !l.contains("<title>") && !l.contains("<!--") && !l.contains("<desc>") && !l.contains("Created by") && !l.trim().is_empty()).collect::<Vec<_>>().join("\n");
        let (a, b) = (plot(&with), plot(&plain));
        assert!(a.len() > 2_000, "a real plot: {} bytes", a.len());
        assert_ne!(body(&a), body(&b), "the plots differ: 'Notes' is not 'User.1'");
        step(&plain, Cmd::SetBoardLayers { settings: { let mut p = a_layers_page(); p.names.clear(); p.names.insert("User.1".into(), "Notes".into()); p } }, false, "ui").unwrap();
        let text_id = load(&plain).unwrap().1.drawings.unwrap().texts[0].id.clone();
        step(&plain, Cmd::EditText { id: text_id, content: "on Notes / Notes".into(), angle: 0, layer: "User.1".into(), size_nm: mm(1.0), stroke_width: mm(0.15), justify: Default::default(), mirror: false, bold: None }, false, "ui").unwrap();
        assert_eq!(body(&plot(&with)), body(&plot(&plain)), "the LAYER variable on a renamed layer is the user's name, as the studio shows it");

        // kicad-cli's own rewrite of the derived board file keeps what the page set: the names, the types and the layers.
        let derived = std::fs::read_dir(with.join(".kicad")).unwrap().filter_map(|e| e.ok()).map(|e| e.path()).find(|p| p.extension().is_some_and(|x| x == "kicad_pcb")).expect("the derived board");
        let copy = with.join("upgraded.kicad_pcb");
        std::fs::copy(&derived, &copy).unwrap();
        let out = std::process::Command::new(&cli).args(["pcb", "upgrade", "--force"]).arg(&copy).output().expect("kicad-cli runs");
        assert!(out.status.success(), "pcb upgrade: {}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        let entries = layer_entries(&std::fs::read_to_string(&copy).unwrap());
        let entry = |name: &str| entries.iter().find(|e| e.0 == name).cloned().unwrap_or_else(|| panic!("{name} in {entries:?}"));
        assert_eq!(entry("In1.Cu"), ("In1.Cu".into(), "power".into(), Some("GND plane".into())));
        assert_eq!(entry("In2.Cu").1, "mixed");
        assert_eq!(entry("User.1"), ("User.1".into(), "user".into(), Some("Notes".into())));
        assert_eq!(entry("User.2").1, "front");
        assert_eq!(entry("User.3").1, "back");
        assert_eq!(entry("F.SilkS").2.as_deref(), Some("Top art"));
        assert!(entries.iter().any(|e| e.0 == "Dwgs.User") && entries.iter().any(|e| e.0 == "Margin"), "the standard technical layers are all there");
    }

    fn a_tuning_profile(name: &str) -> eda_model::setup_pages::TuningProfile {
        use eda_model::setup_pages::{ProfileLayerEntry, ProfileType, TuningProfile};
        TuningProfile { name: name.into(), profile_type: ProfileType::Differential, target_impedance: 90.0, enable_time_domain_tuning: true, layer_entries: vec![ProfileLayerEntry { signal_layer: "F.Cu".into(), top_reference_layer: None, bottom_reference_layer: Some("B.Cu".into()), width_nm: mm(0.13), diff_pair_gap_nm: mm(0.15), delay_as_per_mm: 6_100_000 }], via_propagation_delay_as: 25_000_000, via_overrides: vec![], ..Default::default() }
    }

    /// Formatting, Zone Hatch Offsets, Length-tuning Patterns and Tuning Profiles: each a page of one undo step, in the state the studio reads, and in the derived board file and project
    /// kicad-cli reads (`pcbplotparams`, `zone_defaults`, `defaults.apply_defaults_to_fp_*`, `tuning_pattern_settings`, `tuning_profiles`, and the net classes in the project when one names a profile).
    #[test]
    fn the_smaller_setup_pages_are_one_undo_step_each_and_reach_the_state_the_board_file_and_the_project() {
        use eda_model::setup_pages::{CornerStyle, FormattingSettings, HatchOffset, TuningPatterns, TuningProfiles};
        let dir = scratch("setup_pages_undo");
        setup(&dir);
        let job: std::sync::Arc<std::sync::Mutex<String>> = Default::default();
        let clock = crate::text_vars_json::clock_of("/api/state");
        let rules = |dir: &Path| crate::studio::state(dir, &job, clock.clone()).unwrap()["board_rules"].clone();
        let files = |dir: &Path| {
            let (_, design, model) = load(dir).unwrap();
            (eda_kicad::export_kicad_pcb(&design, &model, &eda_kicad::ExportMeta { date: "2026-10-10", title: "intent" }).unwrap(), serde_json::from_str::<serde_json::Value>(&eda_kicad::export_kicad_pro_for(&design, &model)).unwrap())
        };
        let before = rules(&dir);
        assert_eq!((before["formatting"]["dash_length_ratio"].as_f64(), before["tuning_patterns"]["diff_pair"]["spacing_nm"].as_i64(), before["zone_hatch_offsets"].as_object().map(|o| o.len()), before["tuning_profiles"]["profiles"].as_array().map(|a| a.len())), (Some(12.0), Some(1_000_000), Some(0), Some(0)));

        let formatting = FormattingSettings { dash_length_ratio: 8.0, gap_length_ratio: 2.0, apply_to_fp_fields: true, ..Default::default() };
        step(&dir, Cmd::SetFormatting { settings: formatting.clone() }, false, "ui").unwrap();
        step(&dir, Cmd::SetZoneHatchOffsets { offsets: [("F.Cu".to_string(), HatchOffset { x_nm: mm(1.5), y_nm: mm(-2.0) })].into() }, false, "ui").unwrap();
        let mut patterns = TuningPatterns::default();
        patterns.diff_pair.corner_style = CornerStyle::Chamfer;
        patterns.single_track.max_amplitude_nm = mm(1.5);
        step(&dir, Cmd::SetTuningPatterns { settings: patterns.clone() }, false, "ui").unwrap();
        let power = eda_model::NetClass { name: "power".into(), nets: vec!["VCC".into()], track_width: Some(mm(0.25)), clearance: None, via_diameter: None, via_drill: None, microvia_diameter: None, microvia_drill: None, diff_pair_width: None, diff_pair_gap: None, diff_pair_via_gap: None, priority: 0 };
        let defaults = eda_model::rules::net_class_settings_of(&load(&dir).unwrap().2.board);
        step(&dir, Cmd::SetNetClasses { settings: eda_model::rules::NetClassSettings { classes: vec![power], ..defaults } }, false, "ui").unwrap();
        let profiles = TuningProfiles { profiles: vec![a_tuning_profile("USB 90")], class_profiles: [("power".to_string(), "USB 90".to_string())].into() };
        step(&dir, Cmd::SetTuningProfiles { settings: profiles.clone() }, false, "ui").unwrap();

        let after = rules(&dir);
        assert_eq!(after["formatting"], serde_json::to_value(&formatting).unwrap());
        assert_eq!(after["zone_hatch_offsets"], serde_json::json!({ "F.Cu": { "x_nm": 1_500_000, "y_nm": -2_000_000 } }));
        assert_eq!(after["tuning_patterns"], serde_json::to_value(&patterns).unwrap());
        assert_eq!(after["tuning_profiles"]["class_profiles"], serde_json::json!({ "power": "USB 90" }));
        for page in ["formatting", "zone_hatch_offsets", "tuning_patterns", "tuning_profiles"] {
            assert!(after["overlay"].as_array().unwrap().iter().any(|o| o == page), "{page} is marked as set");
        }
        let (pcb, pro) = files(&dir);
        assert!(pcb.contains("(dashed_line_dash_ratio 8.000000)") && pcb.contains("(dashed_line_gap_ratio 2.000000)"));
        assert!(pcb.contains("(zone_defaults (property (layer \"F.Cu\") (hatch_position (xy 1.5 -2))))"));
        assert!(!pcb.contains("(net_class "), "the net classes are the project's when one names a profile");
        let ds = &pro["board"]["design_settings"];
        assert_eq!(ds["defaults"]["apply_defaults_to_fp_fields"], true);
        assert_eq!(ds["tuning_pattern_settings"]["diff_pair_defaults"]["corner_style"], 0);
        assert_eq!(ds["tuning_pattern_settings"]["single_track_defaults"]["max_amplitude"], 1.5);
        assert_eq!(pro["tuning_profiles"]["tuning_profiles_impedance_geometric"][0]["profile_name"], "USB 90");
        let classes = pro["net_settings"]["classes"].as_array().unwrap();
        assert!(classes.iter().any(|c| c["name"] == "power" && c["tuning_profile"] == "USB 90" && c["track_width"] == 0.25), "{classes:?}");
        assert_eq!(pro["net_settings"]["netclass_patterns"], serde_json::json!([{ "netclass": "power", "pattern": "VCC" }]));

        // A bad page is refused with the setting's name and stores nothing.
        let mut bad = patterns.clone();
        bad.diff_pair_skew.corner_radius_percentage = 120_000;
        assert!(format!("{:?}", step(&dir, Cmd::SetTuningPatterns { settings: bad }, false, "ui").unwrap_err()).contains("diff_pair_skew.corner_radius_percentage"));
        assert!(format!("{:?}", step(&dir, Cmd::SetTuningProfiles { settings: TuningProfiles { profiles: vec![a_tuning_profile("")], ..Default::default() } }, false, "ui").unwrap_err()).contains("profile 1"));
        assert_eq!(rules(&dir)["tuning_patterns"], serde_json::to_value(&patterns).unwrap());

        // Each Undo takes one page back: the profiles (and the board file's own net classes with them), the net classes, the patterns, the offsets, the formatting.
        undo(&dir, "test", Some(Domain::Pcb)).unwrap();
        assert!(rules(&dir)["tuning_profiles"]["class_profiles"].is_null() && files(&dir).0.contains("(net_class \"power\""), "no class names a profile, so the board file has the classes again");
        undo(&dir, "test", Some(Domain::Pcb)).unwrap();
        undo(&dir, "test", Some(Domain::Pcb)).unwrap();
        assert_eq!(rules(&dir)["tuning_patterns"], before["tuning_patterns"]);
        undo(&dir, "test", Some(Domain::Pcb)).unwrap();
        assert_eq!(rules(&dir)["zone_hatch_offsets"], before["zone_hatch_offsets"]);
        undo(&dir, "test", Some(Domain::Pcb)).unwrap();
        let back = rules(&dir);
        assert_eq!((&back["formatting"], &back["overlay"]), (&before["formatting"], &before["overlay"]));
        let (pcb, pro) = files(&dir);
        assert!(pcb.contains("(dashed_line_dash_ratio 12.000000)") && !pcb.contains("zone_defaults") && pro.get("tuning_profiles").is_none() && pro.get("net_settings").is_none());
    }

    /// kicad-cli reads the dash ratios of the derived board and loads it with its hatch offsets: its own rewrite of the file (`pcb upgrade`) keeps the ratios (slow tier).
    #[test]
    fn kicad_cli_keeps_the_dash_ratios_of_the_board_and_loads_it_with_its_hatch_offsets() {
        if std::env::var_os("EDA_SLOW_TESTS").is_none() {
            eprintln!("skipped: slow test; set EDA_SLOW_TESTS=1 to run it");
            return;
        }
        let Some(cli) = eda_kicad_engine::find_cli() else {
            eprintln!("kicad-cli not found; skipping");
            return;
        };
        let dir = scratch("setup_pages_cli_board");
        setup(&dir);
        step(&dir, Cmd::SetFormatting { settings: eda_model::setup_pages::FormattingSettings { dash_length_ratio: 8.0, gap_length_ratio: 2.5, ..Default::default() } }, false, "ui").unwrap();
        step(&dir, Cmd::SetZoneHatchOffsets { offsets: [("F.Cu".to_string(), eda_model::setup_pages::HatchOffset { x_nm: mm(1.5), y_nm: mm(-2.0) }), ("B.Cu".to_string(), eda_model::setup_pages::HatchOffset { x_nm: Nm::ZERO, y_nm: mm(0.7) })].into() }, false, "ui").unwrap();
        let (_, design, model) = load(&dir).unwrap();
        let copy = dir.join("upgraded.kicad_pcb");
        std::fs::write(&copy, eda_kicad::export_kicad_pcb(&design, &model, &eda_kicad::ExportMeta { date: "2026-10-10", title: "intent" }).unwrap()).unwrap();
        let out = std::process::Command::new(&cli).args(["pcb", "upgrade", "--force"]).arg(&copy).output().expect("kicad-cli runs");
        assert!(out.status.success(), "pcb upgrade: {}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        let text = std::fs::read_to_string(&copy).unwrap().split_whitespace().collect::<Vec<_>>().join(" ");
        let number_after = |key: &str| -> f64 { let i = text.find(key).unwrap_or_else(|| panic!("{key} in the file kicad-cli wrote")); text[i + key.len()..].trim_start().split(|c: char| c == ')' || c.is_whitespace()).next().unwrap().parse().unwrap() };
        assert_eq!((number_after("(dashed_line_dash_ratio"), number_after("(dashed_line_gap_ratio")), (8.0, 2.5), "kicad-cli read the ratios");
        // The offsets: kicad-cli parses `(zone_defaults (property (layer ..) (hatch_position (xy ..))))` without complaint, but at the KiCad snapshot this studio follows the parser
        // reads it into the default zone settings, which `formatSetup` does not write back, so its own rewrite no longer has them (the board's offsets are what a fill reads, and kicad-cli's
        // refill of the derived file is what fills those). The derived file has KiCad's own text for them.
        let (_, design, model) = load(&dir).unwrap();
        let derived = eda_kicad::export_kicad_pcb(&design, &model, &eda_kicad::ExportMeta { date: "2026-10-10", title: "intent" }).unwrap().split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(derived.contains("(zone_defaults (property (layer \"F.Cu\") (hatch_position (xy 1.5 -2))) (property (layer \"B.Cu\") (hatch_position (xy 0 0.7))))"), "{derived}");
    }

    /// kicad-cli's DRC reports `missing_tuning_profile` for a net class that names a profile the project does not have, and stops when the profile is defined (slow tier).
    #[test]
    fn kicad_cli_reports_a_net_class_that_names_a_tuning_profile_the_project_does_not_have() {
        use eda_model::setup_pages::TuningProfiles;
        if std::env::var_os("EDA_SLOW_TESTS").is_none() {
            eprintln!("skipped: slow test; set EDA_SLOW_TESTS=1 to run it");
            return;
        }
        if eda_kicad_engine::find_cli().is_none() {
            eprintln!("kicad-cli not found; skipping");
            return;
        }
        let dir = scratch("setup_pages_cli_profiles");
        setup(&dir);
        let count = |dir: &Path| drc_counts(dir).get("missing_tuning_profile").copied().unwrap_or(0);
        assert_eq!(count(&dir), 0);
        let power = eda_model::NetClass { name: "power".into(), nets: vec!["VCC".into()], track_width: Some(mm(0.25)), clearance: None, via_diameter: None, via_drill: None, microvia_diameter: None, microvia_drill: None, diff_pair_width: None, diff_pair_gap: None, diff_pair_via_gap: None, priority: 0 };
        let defaults = eda_model::rules::net_class_settings_of(&load(&dir).unwrap().2.board);
        step(&dir, Cmd::SetNetClasses { settings: eda_model::rules::NetClassSettings { classes: vec![power], ..defaults } }, false, "ui").unwrap();
        assert_eq!(count(&dir), 0, "a class that names no profile is fine");

        step(&dir, Cmd::SetTuningProfiles { settings: TuningProfiles { profiles: vec![], class_profiles: [("power".to_string(), "USB 90".to_string())].into() } }, false, "ui").unwrap();
        assert_eq!(count(&dir), 1, "the class names a profile the project does not have");
        // with KiCad 25ec2335's schema-2 keys set (UI-LEFT-3 B3-4): kicad-cli's `TUNING_PROFILES` reader takes the profile as written
        let profile = eda_model::setup_pages::TuningProfile { frequency_hz: 2.4e9, model_solder_mask: true, net_chain_bridge_delay_as_per_mm: 7_000_000, ..a_tuning_profile("USB 90") };
        step(&dir, Cmd::SetTuningProfiles { settings: TuningProfiles { profiles: vec![profile], class_profiles: [("power".to_string(), "USB 90".to_string())].into() } }, false, "ui").unwrap();
        assert_eq!(count(&dir), 0, "the profile is defined");
        // The classes moved into the project did not change what kicad-cli judges the board by: the class's own 250 um track width is read from the project.
        let report = crate::kicad_engine::drc_with(&dir, false, false).unwrap();
        assert!(report["counts"].get("clearance").is_none() || report["counts"]["clearance"] == 0, "{report}");
        undo(&dir, "test", Some(Domain::Pcb)).unwrap();
        assert_eq!(count(&dir), 1, "Undo takes the profile back");
    }

    /// A net in two classes has the settings of both, the class that takes precedence winning where both set one, and kicad-cli composes them the way the studio does: the classes are the
    /// project's in the order of the list, so moving a class up changes the clearance kicad-cli holds the net to (slow tier).
    #[test]
    fn kicad_cli_composes_the_settings_of_a_net_in_two_classes_in_the_order_the_studio_lists_them() {
        if std::env::var_os("EDA_SLOW_TESTS").is_none() {
            eprintln!("skipped: slow test; set EDA_SLOW_TESTS=1 to run it");
            return;
        }
        if eda_kicad_engine::find_cli().is_none() {
            eprintln!("kicad-cli not found; skipping");
            return;
        }
        let dir = scratch("composite_classes");
        setup(&dir);
        two_close_tracks(&dir);
        let count = |dir: &Path| drc_counts(dir).get("clearance").copied().unwrap_or(0);
        assert_eq!(count(&dir), 0, "250 um of air between GND and VCC is fine for the board's 200 um");
        let class = |name: &str, nets: &[&str], clearance: Nm| eda_model::NetClass { name: name.into(), nets: nets.iter().map(|s| s.to_string()).collect(), track_width: Some(mm(0.2)), clearance: Some(clearance), via_diameter: None, via_drill: None, microvia_diameter: None, microvia_drill: None, diff_pair_width: None, diff_pair_gap: None, diff_pair_via_gap: None, priority: 0 };
        let defaults = eda_model::rules::net_class_settings_of(&load(&dir).unwrap().2.board);
        // VCC is in both: `wide` names it, `power` has a pattern (`V??`, or the regular expression `V[A-Z]+`) that matches it. `wide` is first, so its 100 um is VCC's clearance.
        let (wide, power) = (class("wide", &["VCC"], mm(0.1)), class("power", &["V[A-Z]{2}"], mm(0.4)));
        step(&dir, Cmd::SetNetClasses { settings: eda_model::rules::NetClassSettings { classes: vec![wide.clone(), power.clone()], ..defaults.clone() } }, false, "ui").unwrap();
        let (_, _, model) = load(&dir).unwrap();
        assert_eq!(model.board.matching_classes("VCC").len(), 2, "the regular expression matches VCC");
        assert_eq!(model.board.clearance_of("VCC"), mm(0.1));
        assert_eq!(count(&dir), 0, "kicad-cli holds VCC to wide's 100 um first: the 200 um of GND is the larger of the two");
        // power first: its 400 um wins.
        step(&dir, Cmd::SetNetClasses { settings: eda_model::rules::NetClassSettings { classes: vec![power, wide], ..defaults } }, false, "ui").unwrap();
        assert_eq!(load(&dir).unwrap().2.board.clearance_of("VCC"), mm(0.4));
        assert!(count(&dir) >= 1, "now kicad-cli holds VCC to power's 400 um and the two tracks are too close");
        undo(&dir, "test", Some(Domain::Pcb)).unwrap();
        assert_eq!(count(&dir), 0, "Undo puts the order back");
    }

    /// `eda board shape add` and `text add` without a width or a size take what Text & Graphics > Defaults gives the layer's class, and follow the page.
    #[test]
    fn the_cli_starts_a_new_shape_and_text_from_the_defaults_of_the_layers_class() {
        let dir = scratch("cli_text_graphics_defaults");
        setup(&dir);
        let cli = |args: &[&str]| {
            let mut rest: Vec<String> = args.iter().map(|a| a.to_string()).collect();
            rest.extend(["-C".to_string(), dir.display().to_string()]);
            super::run(&rest, |_| Err(vec![])).unwrap_or_else(|e| panic!("{args:?}: {e:?}"));
        };
        cli(&["shape", "add", "--kind", "segment", "--layer", "F.SilkS", "--pts", "1,1 5,1"]);
        cli(&["shape", "add", "--kind", "segment", "--layer", "F.Cu", "--pts", "1,2 5,2"]);
        cli(&["shape", "add", "--kind", "segment", "--layer", "Edge.Cuts", "--pts", "1,3 5,3"]);
        cli(&["shape", "add", "--kind", "segment", "--layer", "F.Fab", "--width", "0.4", "--pts", "1,4 5,4"]);
        cli(&["text", "add", "--content", "hello", "--at", "3,6", "--layer", "F.SilkS"]);
        cli(&["text", "add", "--content", "copper", "--at", "3,8", "--layer", "F.Cu"]);
        let (_, design, _) = load(&dir).unwrap();
        let d = design.drawings.as_ref().unwrap();
        let widths: Vec<(String, Nm)> = d.shapes.iter().map(|s| match s { Shape::Segment { layer, stroke_width, .. } => (layer.clone(), *stroke_width), _ => unreachable!() }).collect();
        assert_eq!(widths, vec![("F.SilkS".into(), mm(0.1)), ("F.Cu".into(), mm(0.2)), ("Edge.Cuts".into(), mm(0.05)), ("F.Fab".into(), mm(0.4))], "KiCad's line thickness of each class; an explicit --width wins");
        assert_eq!(d.texts.iter().map(|t| (t.size_nm, t.stroke_width)).collect::<Vec<_>>(), vec![(mm(1.0), mm(0.1)), (mm(1.5), mm(0.3))]);

        // The page changes what the next item starts with.
        let mut defaults = eda_model::rules::TextGraphicsDefaults::default();
        defaults.silk.line_width_nm = mm(0.18);
        defaults.silk.text_width_nm = mm(1.2);
        defaults.silk.text_height_nm = mm(1.2);
        defaults.silk.text_thickness_nm = mm(0.2);
        step(&dir, Cmd::SetTextGraphicsDefaults { settings: defaults }, false, "ui").unwrap();
        cli(&["shape", "add", "--kind", "segment", "--layer", "B.SilkS", "--pts", "1,5 5,5"]);
        cli(&["text", "add", "--content", "again", "--at", "3,10", "--layer", "B.SilkS"]);
        let (_, design, _) = load(&dir).unwrap();
        let d = design.drawings.as_ref().unwrap();
        assert!(matches!(d.shapes.last(), Some(Shape::Segment { stroke_width, .. }) if *stroke_width == mm(0.18)));
        assert_eq!((d.texts.last().unwrap().size_nm, d.texts.last().unwrap().stroke_width), (mm(1.2), mm(0.2)));
    }

    fn variables_of(rows: &[(&str, &str)]) -> std::collections::BTreeMap<String, String> {
        rows.iter().map(|(n, v)| (n.to_string(), v.to_string())).collect()
    }

    /// `${NAME}` in a board text, a footprint's fields and the title block: the state carries the stored text and, where it differs, the shown one
    /// (`crate::text_vars_json`); the derived board keeps the stored text, and the project file the variables, so kicad-cli shows the same.
    #[test]
    fn the_state_shows_what_a_text_variable_stands_for_and_keeps_the_stored_text() {
        use eda_model::fp_edit::{FieldLayout, UserField};
        let dir = scratch("text_variables_shown");
        setup(&dir);
        step(&dir, Cmd::SetTextVariables { variables: variables_of(&[("REV", "B"), ("Designer name", "Ada")]) }, false, "ui").unwrap();
        let text = |content: &str, layer: &str| Cmd::AddText { text: Text { id: String::new(), content: content.into(), at: Point { x: mm(1.0), y: mm(1.0) }, angle: 0, layer: layer.into(), size_nm: mm(1.0), stroke_width: mm(0.15), justify: Default::default(), mirror: false } };
        for (content, layer) in [("Rev ${REV} by ${Designer name} on ${LAYER}, \\${REV}", "F.SilkS"), ("plain", "F.SilkS"), ("A{slash}B", "F.Fab"), ("${PROJECTNAME}/${FILENAME} ${CURRENT_DATE} ${U1:Value}", "F.SilkS")] {
            step(&dir, text(content, layer), false, "ui").unwrap();
        }
        let mut value = FieldLayout::new(Point { x: Nm::ZERO, y: mm(1.0) }, "F.Fab");
        value.text = Some("${REV}-10k".into());
        let user = |name: &str, text: &str| UserField { name: name.into(), text: text.into(), layout: FieldLayout::new(Point { x: Nm::ZERO, y: Nm::ZERO }, "F.Fab") };
        step(&dir, Cmd::EditBoardFootprint { part: "U1".into(), reference: None, value: Some(value), fields: Some(vec![user("MPN", "ERJ ${REV} ${LAYER}")]), attrs: None }, false, "ui").unwrap();
        step(&dir, Cmd::EditBoardFootprint { part: "U2".into(), reference: None, value: None, fields: Some(vec![user("Twin", "${U1:Value}"), user("Plain", "nothing")]), attrs: None }, false, "ui").unwrap();
        step(&dir, Cmd::SetBoardPage { page: eda_model::page::PageSettings { paper: "A4".into(), portrait: false, user_size_nm: None }, title_block: eda_model::ir::TitleBlock { title: "Board ${REV}".into(), rev: "C".into(), ..Default::default() } }, false, "ui").unwrap();

        let job: std::sync::Arc<std::sync::Mutex<String>> = Default::default();
        let clock = crate::text_vars_json::clock_of("/api/state?clock=2026-10-10T21:30:05");
        let state = crate::studio::state(&dir, &job, clock).unwrap();
        let texts = state["drawings"]["texts"].as_array().unwrap();
        let by = |content: &str| texts.iter().find(|t| t["content"] == content).unwrap_or_else(|| panic!("{content}: {texts:?}"));
        assert_eq!(by("Rev ${REV} by ${Designer name} on ${LAYER}, \\${REV}")["shown"], "Rev B by Ada on F.Silkscreen, ${REV}", "the stored text is kept beside the shown one");
        assert!(by("plain").get("shown").is_none(), "a text with nothing to show differently is sent as it always was");
        assert_eq!(by("A{slash}B")["shown"], "A/B");
        assert_eq!(by("${PROJECTNAME}/${FILENAME} ${CURRENT_DATE} ${U1:Value}")["shown"], "intent/intent.kicad_pcb 2026-10-10 B-10k", "the project's name, the derived board's file, the browser's day, another footprint's field");

        let part = |r: &str| state["parts"].as_array().unwrap().iter().find(|p| p["ref"] == r).unwrap().clone();
        let field = |p: &serde_json::Value, name: &str| p["fields"].as_array().unwrap().iter().find(|f| f["name"] == name).unwrap().clone();
        let u1 = part("U1");
        assert_eq!((field(&u1, "Value")["text"].as_str(), field(&u1, "Value")["shown"].as_str()), (Some("${REV}-10k"), Some("B-10k")));
        assert_eq!(field(&u1, "MPN")["shown"], "ERJ B F.Fab", "a field's LAYER is its own layer");
        assert!(field(&u1, "Reference").get("shown").is_none());
        let u2 = part("U2");
        assert_eq!(field(&u2, "Twin")["shown"], "B-10k");
        assert!(field(&u2, "Plain").get("shown").is_none());
        assert_eq!(state["title_block"]["title"], "Board ${REV}", "the Page Settings dialog edits the stored title");
        assert_eq!(state["title_block"]["shown"], serde_json::json!({ "title": "Board B", "date": "", "rev": "C", "company": "", "comments": [] }));
        assert_eq!(state["board_rules"]["text_variables"], serde_json::json!({ "Designer name": "Ada", "REV": "B" }));

        // The derived board keeps the stored texts: kicad-cli expands them from the project file.
        let (_, design, model) = load(&dir).unwrap();
        let pcb = eda_kicad::export_kicad_pcb(&design, &model, &eda_kicad::ExportMeta { date: "2026-10-10", title: "intent" }).expect("the board file");
        assert!(pcb.contains("Rev ${REV} by ${Designer name} on ${LAYER}"), "the board file holds the text as stored");
        assert!(pcb.contains("ERJ ${REV} ${LAYER}"));
    }

    /// The same on the schematic: a symbol's fields (and a field of its own), a free text and the title block, each seen from the sheet in view.
    #[test]
    fn the_schematic_shows_what_a_text_variable_stands_for_in_fields_texts_and_the_title_block() {
        let dir = scratch("text_variables_sch");
        setup_schematic(&dir);
        // The fixture stands for a sheet read from a KiCad file, whose symbols the state lists no fields of; this test is about a sheet the studio drew.
        let (_, mut design, _) = load(&dir).unwrap();
        design.schematic.as_mut().unwrap().imported_from_kicad = false;
        save(&dir, &design).unwrap();
        step(&dir, Cmd::SetTextVariables { variables: variables_of(&[("REV", "B")]) }, false, "ui").unwrap();
        step(&dir, Cmd::EditSymbolFields { id: "R1".into(), value: Some("10k ${REV}".into()), footprint: Some("Resistor_SMD:R_0603".into()), datasheet: None }, false, "ui").unwrap();
        step(&dir, Cmd::EditSymbolFields { id: "R2".into(), value: Some("${R1:Value} twin, ${Footprint} ${FOOTPRINT_NAME}".into()), footprint: None, datasheet: None }, false, "ui").unwrap();
        step(&dir, Cmd::AddSchText { content: "Sheet ${#}/${##} ${SHEETPATH} ${TITLE} ${REV}".into(), at: Point { x: mm(15.0), y: mm(5.0) }, angle_millideg: 0, size_nm: mm(1.27) }, false, "ui").unwrap();
        step(&dir, Cmd::SetSchematicPage { page: eda_model::page::PageSettings { paper: "A4".into(), portrait: false, user_size_nm: None }, title_block: eda_model::ir::TitleBlock { title: "Main ${REV}".into(), ..Default::default() }, export: Default::default() }, false, "ui").unwrap();

        let sch = crate::studio::schematic_json(&dir, "", crate::text_vars_json::clock_of("/api/schematic")).unwrap();
        let sym = |r: &str| sch["symbols"].as_array().unwrap().iter().find(|s| s["id"] == r).unwrap().clone();
        let field = |s: &serde_json::Value, name: &str| s["fields"].as_array().unwrap().iter().find(|f| f["name"] == name).unwrap_or_else(|| panic!("{name} in {}", s["fields"])).clone();
        assert_eq!((field(&sym("R1"), "Value")["text"].as_str(), field(&sym("R1"), "Value")["shown"].as_str()), (Some("10k ${REV}"), Some("10k B")));
        assert_eq!(field(&sym("R2"), "Value")["shown"], "10k B twin,  ", "a cross reference to another symbol's field, and R2's own empty Footprint field and FOOTPRINT_NAME");
        assert!(field(&sym("R1"), "Reference").get("shown").is_none(), "a Reference is written by the painter with its unit letter");
        let text = &sch["texts"][0];
        assert_eq!(text["shown"], "Sheet 1/1 / Main B B");
        assert_eq!(sch["title_block"]["shown"]["title"], "Main B");
        assert_eq!(sch["title_block"]["title"], "Main ${REV}");

        // A sheet read from a KiCad file lists no fields; the Value and Footprint its symbols are drawn with carry their shown form instead.
        let (_, mut design, _) = load(&dir).unwrap();
        design.schematic.as_mut().unwrap().imported_from_kicad = true;
        save(&dir, &design).unwrap();
        let sch = crate::studio::schematic_json(&dir, "", crate::text_vars_json::clock_of("/api/schematic")).unwrap();
        let r1 = sch["symbols"].as_array().unwrap().iter().find(|s| s["id"] == "R1").unwrap().clone();
        assert_eq!(r1["value"], "10k ${REV}");
        assert_eq!(r1["shown"], serde_json::json!({ "value": "10k B" }), "the footprint has no variable in it, so it has no shown form");
    }

    /// The texts of the proof below, as stored on the board with variables in them and as the studio shows them.
    #[derive(Clone)]
    struct VariableTexts {
        board_text: String,
        value: String,
        mpn: String,
        twin: String,
        title: String,
        company: String,
    }

    impl VariableTexts {
        fn with_variables() -> VariableTexts {
            VariableTexts {
                board_text: "Rev ${REV} of ${PROJECTNAME} on ${LAYER} ${U1:Value}".into(),
                value: "${REV}-10k".into(),
                mpn: "ERJ-${REV} ${NET_NAME(1)} ${FOOTPRINT_NAME} ${FOOTPRINT_LIBRARY} ${LAYER} \\${REV}".into(),
                twin: "${U1:Value} ${U1:MPN} ${REFERENCE} ${U1:NET_CLASS(2)}".into(),
                title: "Board ${REV}".into(),
                company: "${PROJECTNAME} Inc".into(),
            }
        }
    }

    /// The board of the proof below: the two footprints of `setup`, a board text, fields on both footprints and the title block, with `texts` as their text.
    /// `variables` is the project's variable list, none on the board that has what they stand for written out.
    fn board_with_text_variables(dir: &Path, texts: &VariableTexts, variables: &[(&str, &str)]) {
        use eda_model::fp_edit::{FieldLayout, UserField};
        setup(dir);
        if !variables.is_empty() {
            step(dir, Cmd::SetTextVariables { variables: variables_of(variables) }, false, "ui").unwrap();
        }
        let add = Cmd::AddText { text: Text { id: String::new(), content: texts.board_text.clone(), at: Point { x: mm(3.0), y: mm(12.0) }, angle: 0, layer: "F.SilkS".into(), size_nm: mm(1.0), stroke_width: mm(0.15), justify: Default::default(), mirror: false } };
        step(dir, add, false, "ui").unwrap();
        let mut value = FieldLayout::new(Point { x: Nm::ZERO, y: mm(2.5) }, "F.SilkS");
        value.text = Some(texts.value.clone());
        let user = |name: &str, text: &str, y: Nm| UserField { name: name.into(), text: text.into(), layout: FieldLayout::new(Point { x: Nm::ZERO, y }, "F.SilkS") };
        step(dir, Cmd::EditBoardFootprint { part: "U1".into(), reference: None, value: Some(value), fields: Some(vec![user("MPN", &texts.mpn, mm(-2.5))]), attrs: None }, false, "ui").unwrap();
        step(dir, Cmd::EditBoardFootprint { part: "U2".into(), reference: None, value: None, fields: Some(vec![user("Twin", &texts.twin, mm(-2.5))]), attrs: None }, false, "ui").unwrap();
        let title_block = eda_model::ir::TitleBlock { title: texts.title.clone(), rev: "C".into(), company: texts.company.clone(), ..Default::default() };
        step(dir, Cmd::SetBoardPage { page: eda_model::page::PageSettings { paper: "A4".into(), portrait: false, user_size_nm: None }, title_block }, false, "ui").unwrap();
    }

    /// kicad-cli's plot of a board with `${NAME}` in a board text, in footprint fields and in the title block is the plot of a board that has what the studio
    /// shows for them written out and no variable at all: the project file carries the variables (`text_variables`), the board file the stored text, and
    /// `shown` in the state is what kicad-cli draws -- LAYER, NET_NAME(n), FOOTPRINT_NAME, `U1:Value`, PROJECTNAME and a project variable alike (slow tier).
    #[test]
    fn kicad_clis_plot_expands_text_variables_as_the_studio_shows_them() {
        if std::env::var_os("EDA_SLOW_TESTS").is_none() {
            eprintln!("skipped: slow test; set EDA_SLOW_TESTS=1 to run it");
            return;
        }
        if eda_kicad_engine::find_cli().is_none() {
            eprintln!("kicad-cli not found; skipping");
            return;
        }
        let (with, without) = (scratch("text_vars_plot_a"), scratch("text_vars_plot_b"));
        let stored = VariableTexts::with_variables();
        board_with_text_variables(&with, &stored, &[("REV", "B7")]);

        // What the studio shows for each of them.
        let job: std::sync::Arc<std::sync::Mutex<String>> = Default::default();
        let state = crate::studio::state(&with, &job, crate::text_vars_json::clock_of("/api/state")).unwrap();
        let field = |part: &str, name: &str| -> String {
            let p = state["parts"].as_array().unwrap().iter().find(|p| p["ref"] == part).unwrap();
            let f = p["fields"].as_array().unwrap().iter().find(|f| f["name"] == name).unwrap();
            f["shown"].as_str().unwrap_or_else(|| f["text"].as_str().unwrap()).to_string()
        };
        let text = &state["drawings"]["texts"][0];
        let shown = VariableTexts {
            board_text: text["shown"].as_str().unwrap().to_string(),
            value: field("U1", "Value"),
            mpn: field("U1", "MPN"),
            twin: field("U2", "Twin"),
            title: state["title_block"]["shown"]["title"].as_str().unwrap().to_string(),
            company: state["title_block"]["shown"]["company"].as_str().unwrap().to_string(),
        };
        assert_eq!(shown.board_text, "Rev B7 of intent on F.Silkscreen B7-10k");
        // (`2PAD` is a footprint of no library: the file names it bare, and its library is empty)
        assert_eq!(shown.mpn, "ERJ-B7 GND 2PAD  F.Silkscreen ${REV}", "the studio's own reading of the variables it knows");
        // A literal `${REV}` that comes back from another field's shown text is a variable again to the text that asked for it (KiCad's ResolveTextVars passes).
        // U1's MPN ends in an escaped `\${REV}`, and it stays literal in a text that looks the field up: the lookup is `INTERNAL`, which keeps the
        // escape (`FinalizeTextVarExpansion`; KiCad 10.99 by build 5334 -- an older one expanded it again).
        assert_eq!(shown.twin, "B7-10k ERJ-B7 GND 2PAD  F.Silkscreen ${REV} U2 Default");
        board_with_text_variables(&without, &shown, &[]);

        let plot = |dir: &Path| -> String {
            let args: Vec<String> = ["--layers", "F.SilkS,F.Fab,Edge.Cuts"].iter().map(|s| s.to_string()).collect();
            let done = crate::kicad_engine::export(dir, "svg", &args).expect("kicad-cli plotted the board");
            let file = done["files"][0].as_str().expect("one svg").to_string();
            std::fs::read_to_string(dir.join(file)).unwrap()
        };
        let (a, b) = (plot(&with), plot(&without));
        // The same plot but for what names the file: the title and the generation comment.
        let body = |svg: &str| svg.lines().filter(|l| !l.contains("<title>") && !l.contains("<!--") && !l.contains("<desc>") && !l.contains("Created by") && !l.trim().is_empty()).collect::<Vec<_>>().join("\n");
        assert!(a.len() > 2_000, "a real plot, not an empty one: {} bytes", a.len());
        assert_eq!(body(&a), body(&b), "the plot of the board with variables is the plot of the board with what the studio shows written out");

        // The variable is read: another value is another plot, and the stored text is still what the board file holds.
        step(&with, Cmd::SetTextVariables { variables: variables_of(&[("REV", "ZZ")]) }, false, "ui").unwrap();
        assert_ne!(body(&plot(&with)), body(&b), "a different value is a different plot");
    }

    /// The schematic of the proof below: two symbols, a free text and the title block, with `texts` as their text (`value1`, `value2`, `text`, `title`).
    fn schematic_with_text_variables(dir: &Path, texts: &[&str; 4], variables: &[(&str, &str)]) {
        setup_schematic(dir);
        if !variables.is_empty() {
            step(dir, Cmd::SetTextVariables { variables: variables_of(variables) }, false, "ui").unwrap();
        }
        step(dir, Cmd::EditSymbolFields { id: "R1".into(), value: Some(texts[0].into()), footprint: Some("Resistor_SMD:R_0603".into()), datasheet: None }, false, "ui").unwrap();
        step(dir, Cmd::EditSymbolFields { id: "R2".into(), value: Some(texts[1].into()), footprint: None, datasheet: None }, false, "ui").unwrap();
        step(dir, Cmd::AddSchText { content: texts[2].into(), at: Point { x: mm(15.0), y: mm(30.0) }, angle_millideg: 0, size_nm: mm(1.27) }, false, "ui").unwrap();
        let title_block = eda_model::ir::TitleBlock { title: texts[3].into(), ..Default::default() };
        step(dir, Cmd::SetSchematicPage { page: eda_model::page::PageSettings { paper: "A4".into(), portrait: false, user_size_nm: None }, title_block, export: Default::default() }, false, "ui").unwrap();
    }

    /// The same proof on the schematic: kicad-cli's plot of a sheet whose symbols' values, free text and title block name variables is the plot of the sheet
    /// that has what the studio shows for them written out (slow tier).
    #[test]
    fn kicad_clis_schematic_plot_expands_text_variables_as_the_studio_shows_them() {
        if std::env::var_os("EDA_SLOW_TESTS").is_none() {
            eprintln!("skipped: slow test; set EDA_SLOW_TESTS=1 to run it");
            return;
        }
        if eda_kicad_engine::find_cli().is_none() {
            eprintln!("kicad-cli not found; skipping");
            return;
        }
        let (with, without) = (scratch("text_vars_sch_plot_a"), scratch("text_vars_sch_plot_b"));
        let stored = [
            "10k ${REV}",
            "${R1:Value} ${R1:Footprint} ${FOOTPRINT_NAME} ${SYMBOL_NAME} ${REFERENCE}",
            "Sheet ${#}/${##} ${SHEETPATH} ${TITLE} ${REV} ${PROJECTNAME} ${FILENAME} \\${REV}",
            "Main ${REV} ${SHEETNAME}",
        ];
        schematic_with_text_variables(&with, &stored, &[("REV", "B7")]);
        let sch = crate::studio::schematic_json(&with, "", crate::text_vars_json::clock_of("/api/schematic")).unwrap();
        let sym = |r: &str| sch["symbols"].as_array().unwrap().iter().find(|s| s["id"] == r).unwrap().clone();
        let shown_value = |r: &str, raw: &str| sym(r)["shown"]["value"].as_str().unwrap_or(raw).to_string();
        let (v1, v2) = (shown_value("R1", stored[0]), shown_value("R2", stored[1]));
        let text = sch["texts"][0]["shown"].as_str().unwrap().to_string();
        let title = sch["title_block"]["shown"]["title"].as_str().unwrap().to_string();
        assert_eq!(v1, "10k B7");
        assert_eq!(text, "Sheet 1/1 / Main B7 Root B7 intent intent.kicad_sch ${REV}", "the root sheet has no name of its own, and kicad-cli calls it Root");
        schematic_with_text_variables(&without, &[v1.as_str(), v2.as_str(), text.as_str(), title.as_str()], &[]);

        let plot = |dir: &Path| -> String {
            let done = crate::kicad_engine::export_sch(dir, "svg", &[]).expect("kicad-cli plotted the schematic");
            let file = done["files"][0].as_str().expect("one svg").to_string();
            std::fs::read_to_string(dir.join(file)).unwrap()
        };
        let (a, b) = (plot(&with), plot(&without));
        let body = |svg: &str| svg.lines().filter(|l| !l.contains("<title>") && !l.contains("<!--") && !l.contains("<desc>") && !l.contains("Created by") && !l.trim().is_empty()).collect::<Vec<_>>().join("\n");
        assert!(a.len() > 2_000, "a real plot: {} bytes", a.len());
        assert_eq!(body(&a), body(&b), "the plot of the sheet with variables is the plot of the sheet with what the studio shows written out");
    }

    fn track_ids(dir: &Path) -> Vec<(String, String, Vec<Point>)> {
        let (_, design, _) = load(dir).unwrap();
        design.routing.map(|r| r.tracks.iter().map(|t| (t.id.clone(), t.net.clone(), t.pts.clone())).collect()).unwrap_or_default()
    }

    /// Move, Rotate and Flip of any selection are one command and so one undo step: Undo puts every item back, and
    /// only that step goes -- the track and via added before it stay.
    #[test]
    fn moving_copper_is_one_undo_step_and_leaves_the_routing_alone() {
        let dir = scratch("move_items_undo");
        setup(&dir);
        step(&dir, Cmd::AddTrack { net: "GND".into(), layer: "F.Cu".into(), width: mm(0.2), pts: vec![Point { x: mm(2.0), y: mm(12.0) }, Point { x: mm(12.0), y: mm(12.0) }] }, false, "test").unwrap();
        step(&dir, Cmd::AddVia { net: "GND".into(), x: mm(12.0), y: mm(12.0), drill: mm(0.3), diameter: mm(0.6), from_layer: "F.Cu".into(), to_layer: "B.Cu".into() }, false, "test").unwrap();
        let (_, before, _) = load(&dir).unwrap();
        let (track, via) = (before.routing.as_ref().unwrap().tracks[0].id.clone(), before.routing.as_ref().unwrap().vias[0].id.clone());

        let msg = step(&dir, Cmd::MoveItems { ids: vec![track.clone(), via.clone()], dx: mm(1.5), dy: mm(-0.5) }, false, "test").unwrap();
        assert!(!msg.contains("routing cleared"), "copper alone leaves the routing be: {msg}");
        let (_, moved, _) = load(&dir).unwrap();
        let rt = moved.routing.as_ref().unwrap();
        assert_eq!((rt.tracks[0].id.as_str(), rt.tracks[0].pts[0], rt.vias[0].at), (track.as_str(), Point { x: mm(3.5), y: mm(11.5) }, Point { x: mm(13.5), y: mm(11.5) }));

        undo(&dir, "test", Some(Domain::Pcb)).unwrap();
        let (_, back, _) = load(&dir).unwrap();
        assert_eq!(back.routing.as_ref().unwrap().tracks[0].pts, before.routing.as_ref().unwrap().tracks[0].pts, "the whole move undone in one step");
        assert_eq!(back.routing.as_ref().unwrap().vias.len(), 1, "and no more than the move");
        assert_eq!(back.routing.as_ref().unwrap().vias[0].at, before.routing.as_ref().unwrap().vias[0].at);

        // A footprint nothing is routed to (U1 sits at (5000, 5000), the track is at y = 12000) takes no routing with it...
        let msg = step(&dir, Cmd::MoveItems { ids: vec![track.clone(), "U1".into()], dx: mm(0.1), dy: Nm::ZERO }, false, "test").unwrap();
        assert!(!msg.contains("routing cleared"), "{msg}");
        undo(&dir, "test", Some(Domain::Pcb)).unwrap();
        // ...and neither does one with a track on its pad: KiCad's Move leaves the copper where it was (it is no longer connected to the pad).
        step(&dir, Cmd::AddTrack { net: "GND".into(), layer: "F.Cu".into(), width: mm(0.2), pts: vec![Point { x: mm(4.0), y: mm(5.0) }, Point { x: mm(4.0), y: mm(9.0) }] }, false, "test").unwrap();
        let msg = step(&dir, Cmd::MoveItems { ids: vec![track, "U1".into()], dx: mm(0.1), dy: Nm::ZERO }, false, "test").unwrap();
        assert!(!msg.contains("routing cleared"), "{msg}");
        assert_eq!(load(&dir).unwrap().1.routing.as_ref().unwrap().tracks.len(), 2, "both tracks are still there");
        undo(&dir, "test", Some(Domain::Pcb)).unwrap();
        assert_eq!(load(&dir).unwrap().1.routing.as_ref().unwrap().tracks.len(), 2, "and Undo takes back the move alone");
    }

    /// The Properties panel sends one edit of a row as one `Batch` (`PCB_PROPERTIES_PANEL::valueChanged` pushes one
    /// `BOARD_COMMIT`): the net of a track, a via and a zone at once is one step, Undo puts all three back, and the end of a
    /// track, a shape's geometry and a zone's name go through the same way.
    #[test]
    fn a_properties_panel_edit_of_several_items_is_one_undo_step() {
        let dir = scratch("panel_edit_undo");
        setup(&dir);
        step(&dir, Cmd::AddTrack { net: "GND".into(), layer: "F.Cu".into(), width: mm(0.2), pts: vec![Point { x: mm(2.0), y: mm(12.0) }, Point { x: mm(12.0), y: mm(12.0) }] }, false, "test").unwrap();
        step(&dir, Cmd::AddVia { net: "GND".into(), x: mm(12.0), y: mm(12.0), drill: mm(0.3), diameter: mm(0.6), from_layer: "F.Cu".into(), to_layer: "B.Cu".into() }, false, "test").unwrap();
        step(&dir, Cmd::AddZone { net: "GND".into(), layer: "F.Cu".into(), outline: vec![Point { x: Nm::ZERO, y: mm(20.0) }, Point { x: mm(5.0), y: mm(20.0) }, Point { x: mm(5.0), y: mm(25.0) }] }, false, "test").unwrap();
        step(&dir, Cmd::AddShape { shape: eda_model::ir::Shape::Segment { id: String::new(), layer: "F.SilkS".into(), stroke_width: mm(0.15), filled: false, start: Point { x: Nm::ZERO, y: mm(30.0) }, end: Point { x: mm(4.0), y: mm(30.0) } } }, false, "test").unwrap();
        let (_, before, _) = load(&dir).unwrap();
        let rt = before.routing.as_ref().unwrap();
        let (track, via, zone) = (rt.tracks[0].id.clone(), rt.vias[0].id.clone(), rt.zones[0].id.clone());
        let shape = before.drawings.as_ref().unwrap().shapes[0].id().to_string();

        let net = Cmd::Batch { cmds: vec![Cmd::SetItemNet { ids: vec![track.clone()], net: "VCC".into() }, Cmd::SetItemNet { ids: vec![via.clone(), zone.clone()], net: "VCC".into() }] };
        step(&dir, net, false, "test").unwrap();
        let nets_of = |d: &eda_model::ir::Design| {
            let rt = d.routing.as_ref().unwrap();
            (rt.tracks[0].net.clone(), rt.vias[0].net.clone(), rt.zones[0].net.clone())
        };
        assert_eq!(nets_of(&load(&dir).unwrap().1), ("VCC".into(), "VCC".into(), "VCC".into()));
        undo(&dir, "test", Some(Domain::Pcb)).unwrap();
        assert_eq!(nets_of(&load(&dir).unwrap().1), ("GND".into(), "GND".into(), "GND".into()), "one Undo takes all three back");

        let edits = Cmd::Batch {
            cmds: vec![
                Cmd::EditTrack { id: track.clone(), start: None, end: Some(Point { x: mm(14.0), y: mm(12.0) }) },
                Cmd::SetZoneName { id: zone.clone(), name: "pour".into() },
                Cmd::ReplaceShape { id: shape.clone(), shape: eda_model::ir::Shape::Segment { id: String::new(), layer: "F.SilkS".into(), stroke_width: mm(0.15), filled: false, start: Point { x: Nm::ZERO, y: mm(30.0) }, end: Point { x: mm(9.0), y: mm(30.0) } } },
            ],
        };
        step(&dir, edits, false, "test").unwrap();
        let (_, after, _) = load(&dir).unwrap();
        assert_eq!(after.routing.as_ref().unwrap().tracks[0].pts.last(), Some(&Point { x: mm(14.0), y: mm(12.0) }));
        assert_eq!(after.routing.as_ref().unwrap().zones[0].name, "pour");
        assert_eq!(after.drawings.as_ref().unwrap().shapes[0].points()[1], Point { x: mm(9.0), y: mm(30.0) });
        undo(&dir, "test", Some(Domain::Pcb)).unwrap();
        let (_, back, _) = load(&dir).unwrap();
        assert_eq!(back.routing.as_ref().unwrap().tracks[0].pts, before.routing.as_ref().unwrap().tracks[0].pts);
        assert_eq!(back.routing.as_ref().unwrap().zones[0].name, "");
        assert_eq!(back.drawings.as_ref().unwrap().shapes[0].points(), before.drawings.as_ref().unwrap().shapes[0].points());
        assert_eq!(back.routing.as_ref().unwrap().vias.len(), 1, "no more than the one step went");
    }

    /// Duplicate a footprint on a routed board, place the copy and delete it again, then move the original, which has copper on its pad:
    /// none of it clears the routing (KiCad's edit tools never do).
    #[test]
    fn placing_and_deleting_a_copied_footprint_leaves_the_routing_alone() {
        let dir = scratch("copy_keeps_routing");
        setup(&dir);
        step(&dir, Cmd::AddTrack { net: "GND".into(), layer: "F.Cu".into(), width: mm(0.2), pts: vec![Point { x: mm(4.0), y: mm(5.0) }, Point { x: mm(4.0), y: mm(9.0) }] }, false, "test").unwrap();
        step(&dir, Cmd::Duplicate { ids: vec!["U1".into()] }, false, "test").unwrap();

        let msg = step(&dir, Cmd::MoveItems { ids: vec!["U3".into()], dx: Nm::ZERO, dy: mm(8.0) }, true, "test").expect("the copy moves under --strict");
        assert!(!msg.contains("routing cleared"), "{msg}");
        let msg = step(&dir, Cmd::RotateItems { ids: vec!["U3".into()], pivot: Point { x: mm(5.0), y: mm(13.0) }, angle_millideg: -90_000 }, true, "test").unwrap();
        assert!(!msg.contains("routing cleared"), "{msg}");
        let msg = step(&dir, Cmd::Rip { part: "U3".into() }, true, "test").expect("the copy goes again under --strict");
        assert!(!msg.contains("routing cleared"), "{msg}");
        let (_, design, model) = load(&dir).unwrap();
        assert_eq!(design.routing.as_ref().unwrap().tracks.len(), 1, "the routing is still there");
        assert!(model.part("U3").is_none(), "and the copy is gone");

        // The original has a track on its pad: moving it leaves the track where it was, as KiCad does.
        let msg = step(&dir, Cmd::MoveItems { ids: vec!["U1".into()], dx: Nm::ZERO, dy: mm(0.1) }, false, "test").unwrap();
        assert!(!msg.contains("routing cleared"), "{msg}");
        assert_eq!(load(&dir).unwrap().1.routing.as_ref().unwrap().tracks.len(), 1, "the routing is still there");
    }

    /// Turn a selection about a point and flip it: each is one step, each undoes, and the same two verbs reach the file kicad-cli reads.
    #[test]
    fn rotating_and_flipping_a_mix_of_items_each_undo_in_one_step() {
        let dir = scratch("transform_items_undo");
        setup(&dir);
        step(&dir, Cmd::AddTrack { net: "GND".into(), layer: "F.Cu".into(), width: mm(0.2), pts: vec![Point { x: mm(2.0), y: mm(12.0) }, Point { x: mm(12.0), y: mm(12.0) }] }, false, "test").unwrap();
        step(&dir, Cmd::AddText { text: eda_model::ir::Text { id: String::new(), content: "hi".into(), at: Point { x: mm(8.0), y: mm(16.0) }, angle: 0, layer: "F.SilkS".into(), size_nm: mm(1.0), stroke_width: mm(0.15), justify: eda_model::ir::TextJustify::Center, mirror: false } }, false, "test").unwrap();
        let (_, before, _) = load(&dir).unwrap();
        let (track, text) = (before.routing.as_ref().unwrap().tracks[0].id.clone(), before.drawings.as_ref().unwrap().texts[0].id.clone());
        let pivot = Point { x: mm(10.0), y: mm(10.0) };

        step(&dir, Cmd::RotateItems { ids: vec![track.clone(), text.clone()], pivot, angle_millideg: -90_000 }, false, "test").unwrap();
        let (_, turned, _) = load(&dir).unwrap();
        // Counter-clockwise on the screen: (dx, dy) -> (dy, -dx).
        assert_eq!(turned.routing.as_ref().unwrap().tracks[0].pts, vec![Point { x: mm(12.0), y: mm(18.0) }, Point { x: mm(12.0), y: mm(8.0) }]);
        assert_eq!((turned.drawings.as_ref().unwrap().texts[0].at, turned.drawings.as_ref().unwrap().texts[0].angle), (Point { x: mm(16.0), y: mm(12.0) }, 90_000));

        step(&dir, Cmd::FlipItems { ids: vec![track.clone(), text.clone()], pivot, direction: eda_ops::FlipDirection::LeftRight }, false, "test").unwrap();
        let (_, flipped, _) = load(&dir).unwrap();
        assert_eq!(flipped.routing.as_ref().unwrap().tracks[0].layer, "B.Cu");
        assert_eq!((flipped.drawings.as_ref().unwrap().texts[0].layer.as_str(), flipped.drawings.as_ref().unwrap().texts[0].mirror), ("B.SilkS", true));

        undo(&dir, "test", Some(Domain::Pcb)).unwrap();
        assert_eq!(load(&dir).unwrap().1.routing.as_ref().unwrap().tracks[0].layer, "F.Cu", "the flip is undone");
        assert_eq!(load(&dir).unwrap().1.routing.as_ref().unwrap().tracks[0].pts[0], Point { x: mm(12.0), y: mm(18.0) }, "and the turn before it is not");
        undo(&dir, "test", Some(Domain::Pcb)).unwrap();
        assert_eq!(load(&dir).unwrap().1.routing.as_ref().unwrap().tracks[0].pts, before.routing.as_ref().unwrap().tracks[0].pts);
    }

    /// A track moved with `MoveItems` is where kicad-cli finds it: the move reaches the derived `.kicad_pcb`. Two tracks of
    /// different nets 2 mm apart are clean; one moved onto the other shorts, and kicad-cli reports the moved track at its new
    /// place; Undo takes the move back and the board is clean again.
    #[test]
    fn a_moved_track_is_where_kicad_cli_finds_it() {
        if eda_kicad_engine::find_cli().is_none() {
            eprintln!("kicad-cli not found; skipping");
            return;
        }
        let dir = scratch("move_items_drc");
        setup(&dir);
        step(&dir, Cmd::AddTrack { net: "GND".into(), layer: "F.Cu".into(), width: mm(0.2), pts: vec![Point { x: mm(2.0), y: mm(12.0) }, Point { x: mm(12.0), y: mm(12.0) }] }, false, "test").unwrap();
        step(&dir, Cmd::AddTrack { net: "VCC".into(), layer: "F.Cu".into(), width: mm(0.2), pts: vec![Point { x: mm(2.0), y: mm(14.0) }, Point { x: mm(12.0), y: mm(14.0) }] }, false, "test").unwrap();
        let counts = |dir: &Path| drc_counts(dir);
        let clean = counts(&dir);
        assert_eq!(clean.get("shorting_items").copied().unwrap_or(0) + clean.get("clearance").copied().unwrap_or(0), 0, "2 mm apart is fine: {clean:?}");

        let mover = track_ids(&dir).into_iter().find(|(_, net, _)| net == "VCC").unwrap().0;
        step(&dir, Cmd::MoveItems { ids: vec![mover.clone()], dx: mm(0.5), dy: mm(-2.0) }, false, "test").unwrap();
        let report = crate::kicad_engine::drc(&dir, false).unwrap();
        let hits: Vec<(f64, f64)> = report["violations"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|v| v["items"].as_array().cloned().unwrap_or_default())
            .filter(|i| i["id"].as_str().is_some_and(|id| id.starts_with(&mover)))
            .map(|i| (i["pos"][0].as_f64().unwrap(), i["pos"][1].as_f64().unwrap()))
            .collect();
        assert!(!hits.is_empty(), "kicad-cli must report the moved track now that it sits on the other net's copper: {report}");
        assert!(hits.iter().all(|(_, y)| (y - 12_000_000.0).abs() <= 200_000.0), "reported at its new place (y 12000), not where it was (y 14000): {hits:?}");

        undo(&dir, "test", Some(Domain::Pcb)).unwrap();
        let after = counts(&dir);
        assert_eq!(after.get("shorting_items").copied().unwrap_or(0) + after.get("clearance").copied().unwrap_or(0), 0, "Undo puts the track back: {after:?}");
    }

    /// A footprint Duplicate makes is a part like the intent's: `load` gives it back after every command, the gates and the writer
    /// that kicad-cli reads see it, its pads are on the original's nets, and Undo takes the copy and its part away together.
    #[test]
    fn a_duplicated_footprint_is_a_part_of_the_board_until_undo() {
        let dir = scratch("duplicate_footprint");
        setup(&dir);
        let msg = step(&dir, Cmd::Duplicate { ids: vec!["U1".into()] }, true, "test").expect("a duplicate in place opens no in-process gate failure");
        assert!(msg.contains("3/3 placed"), "the copy is a part the board counts: {msg}");

        let (_, design, model) = load(&dir).unwrap();
        let u3 = model.part("U3").expect("board::load folds the copy in as a part");
        assert_eq!(u3.pins.len(), 2, "its pads are its pins");
        let on = |net: &str| model.nets.iter().find(|n| n.name == net).unwrap().pins.clone();
        assert!(on("GND").contains(&"U3.1".to_string()) && on("VCC").contains(&"U3.2".to_string()), "same nets as U1: {:?}", model.nets);
        let u1 = design.placement.as_ref().unwrap().footprints.iter().find(|f| f.id == "U1").unwrap().clone();
        let copy = design.placement.as_ref().unwrap().footprints.iter().find(|f| f.id == "U3").unwrap().clone();
        assert_eq!((copy.at, copy.rot, copy.side), (u1.at, u1.rot, u1.side));

        // The file kicad-cli reads has it.
        let pcb = eda_kicad::export_kicad_pcb(&design, &model, &eda_kicad::ExportMeta { date: "2026-01-01", title: "t" }).unwrap();
        assert!(pcb.contains("(property \"Reference\" \"U3\""), "{pcb}");

        // Move the copy away and its pads become U3's: a real part, on a real net.
        step(&dir, Cmd::MoveItems { ids: vec!["U3".into()], dx: Nm::ZERO, dy: mm(6.0) }, false, "test").unwrap();
        let (_, moved, _) = load(&dir).unwrap();
        assert_eq!(moved.placement.as_ref().unwrap().footprints.iter().find(|f| f.id == "U3").unwrap().at, Point { x: mm(5.0), y: mm(11.0) });

        undo(&dir, "test", Some(Domain::Pcb)).unwrap();
        undo(&dir, "test", Some(Domain::Pcb)).unwrap();
        let (_, back, model) = load(&dir).unwrap();
        assert!(model.part("U3").is_none() && back.drawings.as_ref().map_or(true, |d| d.board_parts.is_empty()), "Undo takes the copy and its part away together");
        assert!(back.placement.as_ref().unwrap().footprints.iter().all(|f| f.id != "U3"));
    }

    /// Copy on one board, Paste on another, through the same text KiCad itself would put on the clipboard: the copper arrives where
    /// the paste point is, on the nets of the same name, as one undo step.
    #[test]
    fn a_copy_pastes_on_another_board_through_kicads_text() {
        let a = scratch("copy_from");
        setup(&a);
        step(&a, Cmd::AddTrack { net: "GND".into(), layer: "F.Cu".into(), width: mm(0.2), pts: vec![Point { x: mm(2.0), y: mm(12.0) }, Point { x: mm(12.0), y: mm(12.0) }] }, false, "test").unwrap();
        step(&a, Cmd::AddVia { net: "VCC".into(), x: mm(12.0), y: mm(12.0), drill: mm(0.3), diameter: mm(0.6), from_layer: "F.Cu".into(), to_layer: "B.Cu".into() }, false, "test").unwrap();
        let (track, via) = {
            let (_, d, _) = load(&a).unwrap();
            let rt = d.routing.unwrap();
            (rt.tracks[0].id.clone(), rt.vias[0].id.clone())
        };
        let body = serde_json::json!({ "ids": [track, via, "U1"], "reference": { "x": 2_000_000, "y": 12_000_000 } }).to_string();
        let reply = crate::clipboard_api::copy(&a, body.as_bytes());
        assert_eq!(reply["ok"], true, "{reply}");
        let text = reply["text"].as_str().unwrap().to_string();
        assert!(text.starts_with("(kicad_pcb"), "{text}");

        let b = scratch("paste_into");
        setup(&b);
        step(&b, Cmd::PasteClipboard { text: text.clone(), at: Point { x: mm(8.0), y: mm(16.0) } }, false, "test").unwrap();
        let (_, d, model) = load(&b).unwrap();
        let rt = d.routing.as_ref().unwrap();
        assert_eq!((rt.tracks.len(), rt.tracks[0].net.as_str(), rt.tracks[0].pts.clone()), (1, "GND", vec![Point { x: mm(8.0), y: mm(16.0) }, Point { x: mm(18.0), y: mm(16.0) }]));
        assert_eq!((rt.vias[0].net.as_str(), rt.vias[0].at), ("VCC", Point { x: mm(18.0), y: mm(16.0) }));
        // U1 was copied along with the copper, and U1 is already on this board: the paste made a part of its own.
        assert!(model.part("U3").is_some(), "{:?}", model.parts.iter().map(|p| p.reference.clone()).collect::<Vec<_>>());
        undo(&b, "test", Some(Domain::Pcb)).unwrap();
        let (_, back, model) = load(&b).unwrap();
        assert!(back.routing.is_none() && model.part("U3").is_none(), "one undo step takes the whole paste back");

        // The other direction: text that is not KiCad's is refused, and the board is as it was.
        assert!(step(&b, Cmd::PasteClipboard { text: "not kicad".into(), at: Point { x: Nm::ZERO, y: Nm::ZERO } }, false, "test").is_err());
    }

    /// Import Graphics is one command whatever the file holds: one undo step takes every item it made, and the group, away together.
    #[test]
    fn an_import_of_graphics_is_one_undo_step() {
        let dir = scratch("import_graphics_undo");
        setup(&dir);
        let dxf = std::fs::read_to_string(format!("{}/../kicad/tests/fixtures/board_outline_lines_arcs.dxf", env!("CARGO_MANIFEST_DIR"))).unwrap();
        let req = eda_ops::ImportGraphics {
            format: eda_ops::GraphicsFormat::Dxf,
            text: dxf,
            layer: "Dwgs.User".into(),
            dxf_units: String::new(),
            scale: 1.0,
            offset_x_nm: Nm::ZERO,
            offset_y_nm: Nm::ZERO,
            line_width_nm: mm(0.2),
            group: true,
            fix_tolerance_nm: None,
            replace_outline: false,
        };
        step(&dir, Cmd::ImportGraphics(req), false, "test").unwrap();
        let (_, d, _) = load(&dir).unwrap();
        let dr = d.drawings.as_ref().unwrap();
        assert_eq!((dr.shapes.len(), dr.groups.len(), dr.groups[0].member_ids.len()), (8, 1, 8));
        undo(&dir, "test", Some(Domain::Pcb)).unwrap();
        let (_, back, _) = load(&dir).unwrap();
        assert!(back.drawings.as_ref().map_or(true, |d| d.shapes.is_empty() && d.groups.is_empty()), "one undo takes the whole import back");
        redo(&dir, "test", Some(Domain::Pcb)).unwrap();
        assert_eq!(load(&dir).unwrap().1.drawings.as_ref().unwrap().shapes.len(), 8);
    }

    /// Import Graphics in the schematic editor and in the Symbol Editor is one command each, in its own editor's undo stack: one undo takes the whole
    /// import back, and the other editors' histories are not touched.
    #[test]
    fn an_import_of_graphics_in_the_schematic_and_the_symbol_editor_is_one_undo_step() {
        let dir = scratch("import_graphics_sch_undo");
        setup_both(&dir);
        let dxf = std::fs::read_to_string(format!("{}/../kicad/tests/fixtures/board_outline_lines_arcs.dxf", env!("CARGO_MANIFEST_DIR"))).unwrap();
        let sch_req = eda_ops::ImportSchGraphics { format: eda_ops::GraphicsFormat::Dxf, text: dxf.clone(), dxf_units: String::new(), scale: 1.0, offset_x_nm: Nm::ZERO, offset_y_nm: Nm::ZERO, line_width_nm: Nm::ZERO };
        let counts = |dir: &Path| {
            let (_, d, _) = load(dir).unwrap();
            let s = d.schematic.as_ref().unwrap();
            (s.lines.len(), s.extras.graphics.len())
        };
        let before = counts(&dir);
        step(&dir, Cmd::ImportSchGraphics(sch_req), false, "test").unwrap();
        assert_eq!(counts(&dir), (before.0 + 4, before.1 + 4));
        undo(&dir, "test", Some(Domain::Schematic)).unwrap();
        assert_eq!(counts(&dir), before, "one undo takes the whole import back");
        redo(&dir, "test", Some(Domain::Schematic)).unwrap();
        assert_eq!(counts(&dir), (before.0 + 4, before.1 + 4));

        step(&dir, Cmd::OpenSymbolForEdit { lib_id: "TEST:R".into() }, false, "test").unwrap();
        let sym_req = eda_ops::ImportSymbolGraphics { lib_id: "TEST:R".into(), unit: 1, body_style: 1, format: eda_ops::GraphicsFormat::Dxf, text: dxf, dxf_units: String::new(), scale: 1.0, offset_x_nm: Nm::ZERO, offset_y_nm: Nm::ZERO, line_width_nm: Nm::ZERO };
        let drawn = |dir: &Path| load(dir).unwrap().1.symbol_library.as_ref().and_then(|l| l.by_lib_id("TEST:R")).map(|s| s.graphics.len());
        let had = drawn(&dir).unwrap();
        step(&dir, Cmd::ImportSymbolGraphics(sym_req), false, "test").unwrap();
        assert_eq!(drawn(&dir), Some(had + 8));
        undo(&dir, "test", Some(Domain::SymbolEditor)).unwrap();
        assert_eq!(drawn(&dir), Some(had), "one undo in the Symbol Editor takes the whole import back");
        assert_eq!(counts(&dir), (before.0 + 4, before.1 + 4), "and the sheet's import stands");
    }

    /// Import Graphics in the schematic is carried like a Paste (`carry.rs` holds a whole-design step, whichever editor made it): the import and the drop that ends the carry are one undo
    /// step of the schematic's history, and a cancelled carry leaves nothing behind.
    #[test]
    fn a_carried_import_in_the_schematic_is_one_undo_step_with_its_drop_and_a_cancelled_one_leaves_nothing() {
        let dir = scratch("import_carry_sch");
        setup_both(&dir);
        let dxf = std::fs::read_to_string(format!("{}/../kicad/tests/fixtures/board_outline_lines_arcs.dxf", env!("CARGO_MANIFEST_DIR"))).unwrap();
        let req = eda_ops::ImportSchGraphics { format: eda_ops::GraphicsFormat::Dxf, text: dxf, dxf_units: String::new(), scale: 1.0, offset_x_nm: Nm::ZERO, offset_y_nm: Nm::ZERO, line_width_nm: Nm::ZERO };
        let counts = |dir: &Path| {
            let (_, d, _) = load(dir).unwrap();
            let s = d.schematic.as_ref().unwrap();
            (s.lines.len(), s.extras.graphics.len())
        };
        let before = counts(&dir);

        // Begin, then a drop that is a command of its own (the held selection's move): one step.
        step_carrying(&dir, Cmd::ImportSchGraphics(req.clone()), Strictness::Off, "test", Some(carry::Carry::Begin)).unwrap();
        assert!(carry::is_carrying(&dir));
        assert_eq!(counts(&dir), (before.0 + 4, before.1 + 4), "the items are on the sheet while they are carried");
        let drop = Cmd::AddSchLine { pts: vec![Point { x: Nm::ZERO, y: Nm::ZERO }, Point { x: mm(5.0), y: Nm::ZERO }], width_nm: Nm::ZERO };
        step_carrying(&dir, drop, Strictness::Off, "test", Some(carry::Carry::Commit)).unwrap();
        assert!(!carry::is_carrying(&dir));
        assert_eq!(counts(&dir), (before.0 + 5, before.1 + 4));
        undo(&dir, "test", Some(Domain::Schematic)).unwrap();
        assert_eq!(counts(&dir), before, "one undo takes the import and its drop away together");

        // Begin, then Escape: the sheet is as it was and the undo and redo stacks are as they were (the redo of the step above is still there).
        step_carrying(&dir, Cmd::ImportSchGraphics(req), Strictness::Off, "test", Some(carry::Carry::Begin)).unwrap();
        carry::cancel(&dir, "test").unwrap();
        assert_eq!(counts(&dir), before, "`commit.Revert()`: the carried items are gone");
        assert!(undo(&dir, "test", Some(Domain::Schematic)).is_err(), "and the carry left no undo entry");
        redo(&dir, "test", Some(Domain::Schematic)).unwrap();
        assert_eq!(counts(&dir), (before.0 + 5, before.1 + 4), "the earlier redo is still there");
    }

    /// `SetDefaultZoneSettings` and `savePresetsToSchematic` are `OnModify()` with no commit: the zone defaults and the Symbol Fields Table's view are kept
    /// through an undo of the edit before them and are no step of their own.
    #[test]
    fn the_zone_defaults_and_the_fields_tables_view_are_no_undo_step_and_survive_undo() {
        let dir = scratch("zone_bom_undo");
        setup_both(&dir);
        let r1 = |dir: &Path| load(dir).unwrap().1.placement.unwrap().footprints[0].at;
        let zone = |dir: &Path| load(dir).unwrap().1.drawings.and_then(|d| d.zone_defaults).map(|z| z.clearance);
        let view = |dir: &Path| load(dir).unwrap().1.schematic.and_then(|s| s.extras.project_schematic).and_then(|p| p.get("bom_settings").cloned());
        let was = r1(&dir);
        step(&dir, Cmd::MoveTo { part: "R1".into(), x: mm(12.0), y: mm(10.0) }, false, "test").unwrap();
        let defaults: Cmd = serde_json::from_value(serde_json::json!({ "op": "set_zone_defaults", "zone": { "net": "", "layer": "F.Cu", "outline": [], "clearance": 200000 } })).unwrap();
        step(&dir, defaults, false, "test").unwrap();
        let shown = serde_json::json!({ "name": "", "fields_ordered": [] });
        let close: Cmd = serde_json::from_value(serde_json::json!({ "op": "set_bom_view", "view": shown })).unwrap();
        // as the studio sends it: on the sheet in view
        step(&dir, Cmd::OnSheet { sheet: String::new(), cmd: Box::new(close) }, false, "test").unwrap();
        let kept = zone(&dir);
        assert!(kept.is_some());
        undo(&dir, "test", Some(Domain::Pcb)).unwrap();
        assert_eq!(r1(&dir), was, "the undo takes back the move, the last edit");
        assert_eq!(zone(&dir), kept, "the defaults stay");
        assert_eq!(view(&dir), Some(shown.clone()), "and the table's view");
        assert!(undo(&dir, "test", Some(Domain::Pcb)).is_err(), "and there was no step of their own");
    }

    /// PARITY-sch §82: the reference-designator tracker is the project's (KiCad 25ec2335 `SCHEMATIC_SETTINGS::m_refDesTracker`), outside every commit. A
    /// placement that numbered is undone, but its number stays given: redo puts the symbol back, and with "Allow reference reuse" off the next placement
    /// skips the undone number. A cancelled carried placement (`commit.Revert()`) leaves the tracker as it is too.
    #[test]
    fn the_reference_tracker_is_not_undone() {
        let dir = scratch("refdes_tracker_undo");
        setup_schematic(&dir);
        let opts = eda_ops::AnnotateOptions { algo: eda_model::annotate::Algo::FirstFree, ..Default::default() };
        let used = |dir: &Path| load(dir).unwrap().1.schematic.unwrap().extras.used_designators.into_iter().collect::<Vec<_>>();
        let placed = |dir: &Path, id: &str| load(dir).unwrap().1.schematic.unwrap().symbols.iter().any(|s| s.id == id);
        let next = |dir: &Path| {
            let (meta, design, model) = load(dir).unwrap();
            Board::new(design, &model, meta.snap_nm, meta.spacing_nm).placement_reference("", "R", "TEST:R", "10k", 1, 1, &opts).unwrap()
        };
        let place = |id: &str, x: f64| Cmd::AddSymbol { annotate: Some(opts.clone()), id: id.into(), lib_id: "TEST:R".into(), at: Point { x: mm(x), y: mm(30.0) }, rot_millideg: 0, value: "10k".into(), footprint: String::new(), unit: 1 };
        assert_eq!(next(&dir), "R3");
        step(&dir, place("R3", 30.0), false, "test").unwrap();
        assert_eq!(used(&dir), vec!["R3"]);
        undo(&dir, "test", Some(Domain::Schematic)).unwrap();
        assert!(!placed(&dir, "R3"), "the undo takes the symbol back");
        assert_eq!(used(&dir), vec!["R3"], "but not its number");
        assert_eq!(next(&dir), "R3", "reuse on (KiCad's default): R3 may be given again");
        redo(&dir, "test", Some(Domain::Schematic)).unwrap();
        assert!(placed(&dir, "R3"));
        assert_eq!(used(&dir), vec!["R3"]);
        undo(&dir, "test", None).unwrap();
        assert_eq!(used(&dir), vec!["R3"], "an unscoped undo (the CLI's) keeps it too");
        let off = Cmd::SetAnnotationSettings { settings: eda_model::sch_setup::AnnotationSettings { reuse_designators: false, ..Default::default() }, subpart_first_id: 'A' as u32, subpart_id_separator: 0 };
        step(&dir, off, false, "test").unwrap();
        assert_eq!(next(&dir), "R4", "reuse off: the undone R3 was given, so R4");
        step(&dir, place("R4", 40.0), false, "test").unwrap();
        undo(&dir, "test", Some(Domain::Schematic)).unwrap();
        undo(&dir, "test", Some(Domain::Schematic)).unwrap();
        assert_eq!(used(&dir), vec!["R3", "R4"], "undoing past the setting and both placements still leaves both numbers");
        redo(&dir, "test", Some(Domain::Schematic)).unwrap();
        redo(&dir, "test", Some(Domain::Schematic)).unwrap();
        assert!(placed(&dir, "R4"));
        // a carried placement that numbered and was cancelled
        step_carrying(&dir, place("R5", 50.0), Strictness::Off, "test", Some(carry::Carry::Begin)).unwrap();
        carry::cancel(&dir, "test").unwrap();
        assert!(!placed(&dir, "R5"), "`commit.Revert()`: the symbol is gone");
        assert_eq!(used(&dir), vec!["R3", "R4", "R5"], "its number stays given");
        assert_eq!(next(&dir), "R6");
    }

    /// Round 4's X4-3: the Plot and Generate Drill Files dialogs store their choices as KiCad's do (`DIALOG_PLOT::applyPlotSettings`,
    /// `DIALOG_GENDRILL::updateConfig`: `SetPlotSettings` and `OnModify()`, no commit): in `design.json`, but as no undo step. So Ctrl+Z
    /// after a plot takes back the edit before it (the footprint's move), and the plot settings stay as the dialog left them, through the
    /// undo and the redo.
    #[test]
    fn the_plot_dialogs_settings_are_no_undo_step_and_survive_undo() {
        let dir = scratch("plot_settings_undo");
        setup_both(&dir);
        let r1 = |dir: &Path| load(dir).unwrap().1.placement.unwrap().footprints[0].at;
        let aux = |dir: &Path| eda_model::plot_params::PlotParams::of_design(&load(dir).unwrap().1).item("useauxorigin").map(str::to_string);
        let was = r1(&dir);
        step(&dir, Cmd::MoveTo { part: "R1".into(), x: mm(12.0), y: mm(10.0) }, false, "test").unwrap();
        let moved = r1(&dir);
        assert_ne!(moved, was);
        step(&dir, Cmd::SetPlotSettings { layers: None, use_aux_origin: Some(true), plot_on_all_layers: None, options: None }, false, "test").unwrap();
        assert_eq!(aux(&dir).as_deref(), Some("(useauxorigin yes)"), "the choice is kept in design.json");

        undo(&dir, "test", Some(Domain::Pcb)).unwrap();
        assert_eq!(r1(&dir), was, "the undo takes back the move, the last edit");
        assert_eq!(aux(&dir).as_deref(), Some("(useauxorigin yes)"), "and the plot settings stay");
        redo(&dir, "test", Some(Domain::Pcb)).unwrap();
        assert_eq!(r1(&dir), moved);
        assert_eq!(aux(&dir).as_deref(), Some("(useauxorigin yes)"));
        undo(&dir, "test", None).unwrap();
        assert_eq!(aux(&dir).as_deref(), Some("(useauxorigin yes)"), "an unscoped undo (the CLI's) keeps them too");
        assert!(undo(&dir, "test", Some(Domain::Pcb)).is_err(), "and there was no step of their own");

        // Page Settings' drawing sheet (a project setting, `SavePageSettings`) and the sheet it embedded are no step either (CC8)
        let data = eda_kicad::embedded::base64_encode(b"(kicad_wks (version 20231118))");
        let embed = eda_ops::drawing_sheet::EmbeddedSheet { name: "frame.kicad_wks".into(), data };
        redo(&dir, "test", Some(Domain::Pcb)).unwrap();
        step(&dir, Cmd::SetDrawingSheet { schematic: false, path: Some("kicad-embed://frame.kicad_wks".into()), embed: Some(embed), remove_embedded: Vec::new() }, false, "test").unwrap();
        undo(&dir, "test", Some(Domain::Pcb)).unwrap();
        assert_eq!(r1(&dir), was, "the undo takes back the move");
        let d = load(&dir).unwrap().1.drawings.unwrap();
        assert_eq!(d.drawing_sheet.as_deref(), Some("kicad-embed://frame.kicad_wks"), "the sheet stays through the undo");
        assert!(d.embedded.get("frame.kicad_wks").is_some(), "and so does the file it names");

        // Export IPC-2581's BOM columns, kept in the project by KiCad (`TransferDataFromWindow`), are no step either.
        let bom = eda_model::plot_params::Ipc2581Bom { dist_pn: "LCSC".into(), dist: "LCSC".into(), ..Default::default() };
        step(&dir, Cmd::SetIpc2581Bom { bom: bom.clone() }, false, "test").unwrap();
        assert!(step(&dir, Cmd::SetIpc2581Bom { bom: bom.clone() }, false, "test").is_err(), "nothing changed is refused");
        redo(&dir, "test", Some(Domain::Pcb)).unwrap();
        assert_eq!(r1(&dir), moved, "the redo stack was left as it was");
        undo(&dir, "test", Some(Domain::Pcb)).unwrap();
        assert_eq!(load(&dir).unwrap().1.drawings.unwrap().ipc2581_bom, Some(bom), "the columns stay through the undo");
    }

    /// The other Board Setup pages reach kicad-cli the same way (slow tier: a dozen kicad-cli runs): a class assigned by a
    /// pattern, a minimum track width, a violation severity and a custom rule each change the report, and each Undo
    /// takes its edit back.
    #[test]
    fn the_other_board_setup_pages_reach_kicad_cli_and_undo_takes_each_back() {
        if std::env::var_os("EDA_SLOW_TESTS").is_none() {
            eprintln!("skipped: slow test; set EDA_SLOW_TESTS=1 to run it");
            return;
        }
        if eda_kicad_engine::find_cli().is_none() {
            eprintln!("kicad-cli not found; skipping");
            return;
        }
        let dir = scratch("board_setup_pages");
        setup(&dir);
        two_close_tracks(&dir);
        let count = |dir: &Path, kind: &str| drc_counts(dir).get(kind).copied().unwrap_or(0);
        let (_, _, model) = load(&dir).unwrap();
        let defaults = eda_model::rules::net_class_settings_of(&model.board);

        // A class on VCC, assigned by a pattern, asks for 400 um (the larger of the two nets' clearances applies).
        let power = eda_model::NetClass { name: "power".into(), nets: vec!["V??".into()], track_width: Some(mm(0.2)), clearance: Some(mm(0.4)), via_diameter: None, via_drill: None, microvia_diameter: None, microvia_drill: None, diff_pair_width: None, diff_pair_gap: None, diff_pair_via_gap: None, priority: 0 };
        step(&dir, Cmd::SetNetClasses { settings: eda_model::rules::NetClassSettings { classes: vec![power], ..defaults.clone() } }, false, "ui").unwrap();
        assert!(count(&dir, "clearance") >= 1, "a net class assigned by a pattern reaches kicad-cli");
        undo(&dir, "test", Some(Domain::Pcb)).unwrap();
        assert_eq!(count(&dir, "clearance"), 0);

        // Constraints: a minimum track width above the tracks' 200 um.
        assert_eq!(count(&dir, "track_width"), 0);
        let constraints = eda_model::rules::Constraints { min_track_width_nm: mm(0.25), ..eda_model::rules::Constraints::of(&model.board) };
        step(&dir, Cmd::SetConstraints { constraints }, false, "ui").unwrap();
        assert_eq!(count(&dir, "track_width"), 2, "both tracks are under the new minimum");
        undo(&dir, "test", Some(Domain::Pcb)).unwrap();
        assert_eq!(count(&dir, "track_width"), 0);

        // Violation Severity: the clearance check turned off reports nothing, whatever the rules.
        let tight = eda_model::rules::NetClassSettings { default: eda_model::NetClass { clearance: Some(mm(0.3)), ..defaults.default.clone() }, classes: vec![], schematic: Default::default(), pcb_colors: None };
        step(&dir, Cmd::SetNetClasses { settings: tight }, false, "ui").unwrap();
        assert!(count(&dir, "clearance") >= 1);
        step(&dir, Cmd::SetRuleSeverities { severities: [("clearance".to_string(), "ignore".to_string())].into() }, false, "ui").unwrap();
        assert_eq!(count(&dir, "clearance"), 0, "an ignored check is not run");
        undo(&dir, "test", Some(Domain::Pcb)).unwrap();
        undo(&dir, "test", Some(Domain::Pcb)).unwrap();

        // Custom Rules: the text goes to the derived .kicad_dru.
        let rule = "(version 1)\n(rule \"wide\"\n  (constraint clearance (min 0.6mm)))\n";
        step(&dir, Cmd::SetCustomRules { text: rule.into() }, false, "ui").unwrap();
        assert!(count(&dir, "clearance") >= 1, "a custom clearance rule applies");
        assert_eq!(std::fs::read_to_string(dir.join(".kicad").join("board.kicad_dru")).unwrap(), rule);
        undo(&dir, "test", Some(Domain::Pcb)).unwrap();
        assert_eq!(count(&dir, "clearance"), 0);
    }

    /// A net class with a colour in the Appearance panel (`appearance.json`) reaches the derived project (slow tier): the classes move into the project file --
    /// KiCad reads the project's classes only when the board has none of its own -- and kicad-cli judges the board by the same numbers as before.
    #[test]
    fn a_net_class_colour_moves_the_classes_into_the_project_and_kicad_cli_judges_the_board_the_same() {
        if std::env::var_os("EDA_SLOW_TESTS").is_none() {
            eprintln!("skipped: slow test; set EDA_SLOW_TESTS=1 to run it");
            return;
        }
        if eda_kicad_engine::find_cli().is_none() {
            eprintln!("kicad-cli not found; skipping");
            return;
        }
        let dir = scratch("class_colour");
        setup(&dir);
        two_close_tracks(&dir);
        let count = |dir: &Path, kind: &str| drc_counts(dir).get(kind).copied().unwrap_or(0);
        let (_, _, model) = load(&dir).unwrap();
        let defaults = eda_model::rules::net_class_settings_of(&model.board);
        let power = eda_model::NetClass { name: "power".into(), nets: vec!["V??".into()], track_width: Some(mm(0.2)), clearance: Some(mm(0.4)), via_diameter: None, via_drill: None, microvia_diameter: None, microvia_drill: None, diff_pair_width: None, diff_pair_gap: None, diff_pair_via_gap: None, priority: 0 };
        step(&dir, Cmd::SetNetClasses { settings: eda_model::rules::NetClassSettings { classes: vec![power], ..defaults.clone() } }, false, "ui").unwrap();
        let plain = count(&dir, "clearance");
        assert!(plain >= 1, "the class asks for 400 um, the tracks are closer");
        let board_text = |dir: &Path| std::fs::read_to_string(dir.join(".kicad").join("board.kicad_pcb")).unwrap();
        assert!(board_text(&dir).contains("(net_class \"power\""), "without a colour the classes stay in the board file, as before");

        // The class gets a colour: the board file has no classes of its own any more, the project has them -- and kicad-cli finds the same clearance violations.
        std::fs::write(dir.join("appearance.json"), r#"{"version":1,"local":{},"project":{"netclass_colors":{"power":"rgb(255, 160, 0)"}}}"#).unwrap();
        assert_eq!(count(&dir, "clearance"), plain, "the project's classes say what the board's did");
        assert!(!board_text(&dir).contains("(net_class"), "KiCad would take the board's classes over the project's, colours and all");
        let project: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.join(".kicad").join("board.kicad_pro")).unwrap()).unwrap();
        let classes = project["net_settings"]["classes"].as_array().expect("the classes are in the project");
        let power = classes.iter().find(|c| c["name"] == "power").expect("power");
        assert_eq!(power["pcb_color"], "rgb(255, 160, 0)");
        assert_eq!(power["clearance"], 0.4);
        assert!(project["net_settings"]["netclass_patterns"].as_array().unwrap().iter().any(|p| p["pattern"] == "VCC" && p["netclass"] == "power"));

        // The colour taken away: the classes are back in the board file.
        std::fs::write(dir.join("appearance.json"), r#"{"version":1,"local":{},"project":{}}"#).unwrap();
        assert_eq!(count(&dir, "clearance"), plain);
        assert!(board_text(&dir).contains("(net_class \"power\""));
        let project: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.join(".kicad").join("board.kicad_pro")).unwrap()).unwrap();
        assert!(project.get("net_settings").is_none());

        // The colour as a cell of the Net Classes table (`pcb_colors`, UI-LEFT-2 BB8): the design's, in the project as before, and one undo takes it back.
        let (_, _, model) = load(&dir).unwrap();
        let mut settings = eda_model::rules::net_class_settings_of(&model.board);
        settings.pcb_colors = Some([("power".to_string(), "rgb(0, 128, 255)".to_string())].into());
        step(&dir, Cmd::SetNetClasses { settings }, false, "ui").unwrap();
        assert_eq!(count(&dir, "clearance"), plain);
        let project: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.join(".kicad").join("board.kicad_pro")).unwrap()).unwrap();
        let power = project["net_settings"]["classes"].as_array().unwrap().iter().find(|c| c["name"] == "power").cloned().expect("power");
        assert_eq!(power["pcb_color"], "rgb(0, 128, 255)", "the design's colour reaches the project");
        undo(&dir, "test", Some(Domain::Pcb)).unwrap();
        assert_eq!(count(&dir, "clearance"), plain);
        assert!(board_text(&dir).contains("(net_class \"power\""), "one undo takes the colour back");
    }

    /// The PCB Color column is part of the table (`NETCLASS::SetPcbColor` in `PANEL_SETUP_NETCLASSES::TransferDataFromWindow`): `set_net_classes` with
    /// `pcb_colors` holds it in the design, and one undo takes it back with the rest of the page (UI-LEFT-2 BB8).
    #[test]
    fn a_net_class_pcb_colour_is_in_the_tables_undo_step() {
        let dir = scratch("class_colour_undo");
        setup(&dir);
        let (_, _, model) = load(&dir).unwrap();
        let defaults = eda_model::rules::net_class_settings_of(&model.board);
        let power = eda_model::NetClass { name: "power".into(), nets: vec!["V??".into()], track_width: Some(mm(0.2)), clearance: None, via_diameter: None, via_drill: None, microvia_diameter: None, microvia_drill: None, diff_pair_width: None, diff_pair_gap: None, diff_pair_via_gap: None, priority: 0 };
        step(&dir, Cmd::SetNetClasses { settings: eda_model::rules::NetClassSettings { classes: vec![power.clone()], ..defaults.clone() } }, false, "ui").unwrap();
        assert_eq!(load(&dir).unwrap().2.board.net_class_pcb_colors, None, "a page sent without colours leaves appearance.json's in force");
        let colored = eda_model::rules::NetClassSettings { classes: vec![power], pcb_colors: Some([("power".to_string(), "rgb(1, 2, 3)".to_string()), ("Default".to_string(), "rgb(9, 9, 9)".to_string())].into()), ..defaults };
        step(&dir, Cmd::SetNetClasses { settings: colored }, false, "ui").unwrap();
        let colors = load(&dir).unwrap().2.board.net_class_pcb_colors.expect("the design holds the colours");
        assert_eq!(colors.get("power").map(String::as_str), Some("rgb(1, 2, 3)"));
        assert!(!colors.contains_key("Default"), "the Default class has no colour of its own");
        undo(&dir, "test", Some(Domain::Pcb)).unwrap();
        assert_eq!(load(&dir).unwrap().2.board.net_class_pcb_colors, None, "one undo takes the colour back");
    }

    /// Bug C: placing, moving, turning, flipping or swapping one part used to delete the board's whole routing -- every track, via and zone
    /// (`design.routing.take()` after `Cmd::clears_routing`): on dog_power_supply, placing 14 net ties with `place_region`, `rotate` and `move_to` took 37
    /// zones and 88 stitching vias with it. KiCad never deletes copper for these (`EDIT_TOOL::Move` / `Rotate` / `Flip` / `Swap`,
    /// `BOARD_EDITOR_CONTROL::PlaceFootprint`, `BOARD_NETLIST_UPDATER::addNewFootprint`): what the move disconnects is left for the ratsnest and DRC.
    #[test]
    fn placing_moving_turning_flipping_and_swapping_a_part_keep_every_track_via_and_zone() {
        let dir = scratch("copper_persists");
        setup(&dir);
        // A track on U1's pad 1 (at (4, 5)), a via, and a zone: the routing a part edit must leave alone.
        step(&dir, Cmd::AddTrack { net: "GND".into(), layer: "F.Cu".into(), width: mm(0.2), pts: vec![Point { x: mm(4.0), y: mm(5.0) }, Point { x: mm(4.0), y: mm(9.0) }] }, false, "test").unwrap();
        step(&dir, Cmd::AddVia { net: "GND".into(), x: mm(4.0), y: mm(9.0), drill: mm(0.3), diameter: mm(0.6), from_layer: "F.Cu".into(), to_layer: "B.Cu".into() }, false, "test").unwrap();
        step(&dir, Cmd::AddZone { net: "GND".into(), layer: "B.Cu".into(), outline: vec![Point { x: Nm::ZERO, y: Nm::ZERO }, Point { x: mm(20.0), y: Nm::ZERO }, Point { x: mm(20.0), y: mm(20.0) }, Point { x: Nm::ZERO, y: mm(20.0) }] }, false, "test").unwrap();
        let copper = |dir: &Path| {
            let (_, design, _) = load(dir).unwrap();
            let rt = design.routing.expect("the routing is still there");
            (rt.tracks.iter().map(|t| (t.id.clone(), t.pts.clone())).collect::<Vec<_>>(), rt.vias.iter().map(|v| (v.id.clone(), v.at)).collect::<Vec<_>>(), rt.zones.iter().map(|z| (z.id.clone(), z.outline.clone())).collect::<Vec<_>>())
        };
        let before = copper(&dir);
        assert_eq!((before.0.len(), before.1.len(), before.2.len()), (1, 1, 1));

        let verbs = [
            Cmd::MoveTo { part: "U1".into(), x: mm(10.0), y: mm(5.0) },
            Cmd::Nudge { part: "U1".into(), dir: eda_ops::Dir::East, steps: 1 },
            Cmd::Rotate { part: "U1".into(), quarter_turns: 1 },
            Cmd::Flip { part: "U1".into() },
            Cmd::Swap { a: "U1".into(), b: "U2".into() },
            Cmd::Rip { part: "U2".into() },
            // a part put on the board from the unplaced list, at a point and in a region
            Cmd::PlaceAt { part: "U2".into(), x: mm(14.0), y: mm(14.0) },
            Cmd::Rip { part: "U2".into() },
            Cmd::PlaceRegion { part: "U2".into(), region: eda_ops::Region::Centre },
        ];
        for cmd in verbs {
            let msg = step(&dir, cmd.clone(), false, "test").unwrap_or_else(|e| panic!("{cmd:?}: {e:?}"));
            assert!(!msg.contains("routing cleared"), "{cmd:?}: {msg}");
            assert_eq!(copper(&dir), before, "{cmd:?} left every track, via and zone where it was");
        }
    }

    /// Round 6 C6-9: the activity log's line for a Draw Via via is a command `eda board` reads back.
    #[test]
    fn the_logged_draw_via_line_runs_as_a_cli_command() {
        let dir = scratch("via_place_line");
        setup(&dir);
        let cmd = Cmd::PlaceVia { net: String::new(), x: mm(10.0), y: mm(15.0), drill: mm(0.3), diameter: mm(0.6), from_layer: "F.Cu".into(), to_layer: "B.Cu".into(), split_track: None, allow_drc_violations: true, hidden_layers: vec!["B.Cu".into()], barcode_shapes: Default::default(), free: false };
        step(&dir, cmd, false, "ui").unwrap();
        let log = std::fs::read_to_string(dir.join("activity.jsonl")).unwrap();
        let line = serde_json::from_str::<serde_json::Value>(log.lines().last().unwrap()).unwrap()["cmd"].as_str().unwrap().to_string();
        // The line split as a shell would: quoted words kept whole.
        let mut args: Vec<String> = Vec::new();
        let (mut cur, mut quoted, mut any) = (String::new(), false, false);
        for ch in line.chars() {
            match ch {
                '"' => (quoted, any) = (!quoted, true),
                ' ' if !quoted => {
                    if any || !cur.is_empty() {
                        args.push(std::mem::take(&mut cur));
                    }
                    any = false;
                }
                c => cur.push(c),
            }
        }
        if any || !cur.is_empty() {
            args.push(cur);
        }
        args.extend(["-C".to_string(), dir.display().to_string()]);
        run(&args, |_| unreachable!()).unwrap_or_else(|e| panic!("{line}: {e:?}"));
        let vias = load(&dir).unwrap().1.routing.unwrap().vias;
        assert_eq!(vias.len(), 2, "{line}");
        assert!(vias.iter().all(|v| v.at == Point { x: mm(10.0), y: mm(15.0) } && v.net.is_empty()));
    }

    /// Round 6 E6-1: the studio's Swap (`swap_chain`, `EDIT_TOOL::Swap`), Move Exactly (`move_exact`, `EDIT_TOOL::MoveExact`) and the placing of a part from
    /// the unplaced list (`place_at` of a part not on the board) change only the footprints they act on, as KiCad's do: every track, via and zone stays,
    /// the ones routed to a moved pad left dangling where they were. They used to take the whole routing with them.
    #[test]
    fn swap_move_exact_and_placing_an_unplaced_part_leave_the_routing_as_it_was() {
        let dir = scratch("studio_keeps_routing");
        setup(&dir);
        // U2 off the board first (`rip` keeps the routing), so `place_at` has an unplaced part to put down.
        step(&dir, Cmd::Rip { part: "U2".into() }, false, "test").unwrap();
        // A GND track ending on U1's pad 1 (4000, 5000), a via, and a GND zone.
        step(&dir, Cmd::AddTrack { net: "GND".into(), layer: "F.Cu".into(), width: mm(0.2), pts: vec![Point { x: mm(2.0), y: mm(5.0) }, Point { x: mm(4.0), y: mm(5.0) }] }, false, "test").unwrap();
        step(&dir, Cmd::AddVia { net: "GND".into(), x: mm(2.0), y: mm(5.0), drill: mm(0.3), diameter: mm(0.6), from_layer: "F.Cu".into(), to_layer: "B.Cu".into() }, false, "test").unwrap();
        let sq = |x0: f64, y0: f64, x1: f64, y1: f64| vec![Point { x: mm(x0), y: mm(y0) }, Point { x: mm(x1), y: mm(y0) }, Point { x: mm(x1), y: mm(y1) }, Point { x: mm(x0), y: mm(y1) }];
        step(&dir, Cmd::AddZone { net: "GND".into(), layer: "B.Cu".into(), outline: sq(1.0, 12.0, 19.0, 19.0) }, false, "test").unwrap();
        let routing = |dir: &Path| load(dir).unwrap().1.routing.expect("the routing is still there");
        let was = routing(&dir);
        assert_eq!((was.tracks.len(), was.vias.len(), was.zones.len()), (1, 1, 1));
        let same = |dir: &Path, what: &str| {
            let now = routing(dir);
            assert_eq!(serde_json::to_value(&now.tracks).unwrap(), serde_json::to_value(&was.tracks).unwrap(), "{what}: the tracks stay where they were");
            assert_eq!(serde_json::to_value(&now.vias).unwrap(), serde_json::to_value(&was.vias).unwrap(), "{what}: the vias stay");
            assert_eq!(serde_json::to_value(&now.zones).unwrap(), serde_json::to_value(&was.zones).unwrap(), "{what}: the zones stay");
        };
        // Placing U2 from the unplaced list.
        step(&dir, Cmd::PlaceAt { part: "U2".into(), x: mm(15.0), y: mm(5.0) }, false, "ui").unwrap();
        same(&dir, "place_at of an unplaced part");
        // Swap U1 (with the track on its pad) and U2: the track stays, dangling.
        step(&dir, Cmd::SwapChain { parts: vec!["U1".into(), "U2".into()] }, false, "ui").unwrap();
        assert_eq!(load(&dir).unwrap().1.placement.unwrap().footprints.iter().find(|f| f.id == "U1").unwrap().at, Point { x: mm(15.0), y: mm(5.0) });
        same(&dir, "swap_chain");
        // Move Exactly.
        step(&dir, Cmd::MoveExact { parts: vec!["U1".into()], dx: mm(-1.0), dy: mm(1.0), rotate_millideg: 0, pivot: None }, false, "ui").unwrap();
        same(&dir, "move_exact");
    }

    /// A `design.json` written before tracks/vias carried ids -- no `id`
    /// key on either -- must still load, and `board::load` must back-fill
    /// ids the same deterministic way `RoutingSection::assign_missing_ids`
    /// does anywhere else, so a board created before this change becomes
    /// addressable the moment it is next opened. Re-saving must not move
    /// the id a second load already saw.
    #[test]
    fn an_old_design_without_ids_loads_gets_ids_and_resaves_stably() {
        let dir = scratch("old_design_ids");
        setup(&dir);
        let old_design_json = serde_json::json!({
            "schema": 1,
            "provenance": {"engine_version": "t", "intent_hash": "x", "seed": 0},
            "placement": {
                "outline": [{"x": 0, "y": 0}, {"x": 20_000_000, "y": 0}, {"x": 20_000_000, "y": 20_000_000}, {"x": 0, "y": 20_000_000}],
                "footprints": [
                    {"id": "U1", "at": {"x": 5_000_000, "y": 5_000_000}, "rot": 0, "side": "top"},
                    {"id": "U2", "at": {"x": 15_000_000, "y": 5_000_000}, "rot": 0, "side": "top"}
                ]
            },
            "routing": {
                "tracks": [{"net": "GND", "layer": "F.Cu", "width": 200_000, "pts": [{"x": 4_000_000, "y": 5_000_000}, {"x": 14_000_000, "y": 5_000_000}]}],
                "vias": [{"net": "GND", "at": {"x": 9_000_000, "y": 5_000_000}, "drill": 300_000, "diameter": 600_000, "from_layer": "F.Cu", "to_layer": "B.Cu"}]
            }
        });
        std::fs::write(design_path(&dir), serde_json::to_string_pretty(&old_design_json).unwrap()).unwrap();

        let (_, design, _) = load(&dir).unwrap();
        let rt = design.routing.as_ref().unwrap();
        assert!(!rt.tracks[0].id.is_empty(), "load() must back-fill a missing track id");
        assert!(!rt.vias[0].id.is_empty(), "load() must back-fill a missing via id");
        let (track_id, via_id) = (rt.tracks[0].id.clone(), rt.vias[0].id.clone());

        save(&dir, &design).unwrap();
        let (_, reloaded, _) = load(&dir).unwrap();
        assert_eq!(reloaded.routing.as_ref().unwrap().tracks[0].id, track_id, "re-saving and reloading must not move the id");
        assert_eq!(reloaded.routing.as_ref().unwrap().vias[0].id, via_id);
    }

    // ---------------------------------------------------------- eeschema

    /// A single-pin `LibSymbol` whose one pin sits at local (0,0) -- so a
    /// placed instance's pin lands at *exactly* the instance's own `at`,
    /// with no rotation/pitch arithmetic for a test to get right
    /// independently of `reconcile_schematic`'s own. Two references, R1
    /// and R2, each starting on their own singleton net (so a later merge
    /// is unambiguous), no placement/routing section.
    pub(super) fn setup_schematic(dir: &Path) {
        let part = |r: &str| Part {
            reference: r.into(),
            mpn: None,
            lcsc: None,
            value: None,
            package: None,
            footprint: None,
            symbol: Some("TEST:R".into()),
            pins: vec![Pin { number: "1".into(), name: None, kind: PinKind::Passive }],
            body_nm: None,
            datasheet: None,
            edge: None,
        };
        let lib = eda_model::LibSymbol { connectivity: Default::default(),
            lib_id: "TEST:R".into(),
            graphics: vec![],
            pins: vec![eda_model::LibPin { number: "1".into(), name: String::new(), electrical_type: "passive".into(), shape: "line".into(), at: eda_model::symbol::SPoint::new(0.0, 0.0), angle_deg: 0.0, length_mm: 2.54, unit: 1, hidden: false }],
            power: false,
            in_bom: true,
            on_board: true,
            datasheet: String::new(),
            description: String::new(),
            reference_prefix: "R".into(),
            unit_count: 1,
            pin_names_hidden: false,
            pin_numbers_hidden: false,
            pin_name_offset_mm: 0.508,
            alternate: None,
        };
        let model = ConstraintModel {
            parts: vec![part("R1"), part("R2")],
            nets: vec![Net { name: "N1".into(), pins: vec!["R1.1".into()] }, Net { name: "N2".into(), pins: vec!["R2.1".into()] }],
            symbols: vec![lib],
            ..Default::default()
        };
        let intent_path = dir.join("intent.yaml");
        std::fs::write(&intent_path, serde_yaml::to_string(&model).unwrap()).unwrap();

        let sym = |id: &str, x: Nm, y: Nm| eda_model::ir::SymbolInstance { id: id.into(), at: Point { x, y }, rot: 0, mirrored: false, mirror_y: false, lib_id: "TEST:R".into(), unit: 1, value: String::new(), footprint: String::new(), datasheet: String::new(), dnp: false, exclude_from_bom: false, exclude_from_board: false, exclude_from_sim: false, no_footprint: false };
        let design = Design {
            footprint_library: None, sheet_contents: None, bus_aliases: vec![], symbol_library: None,
            schema: eda_model::ir::SCHEMA_VERSION,
            provenance: Provenance { engine_version: "t".into(), intent_hash: "x".into(), seed: 0, stage_hashes: vec![] },
            schematic: Some(eda_model::ir::SchematicSection {
                symbols: vec![sym("R1", mm(10.0), mm(10.0)), sym("R2", mm(20.0), mm(10.0))],
                wires: vec![],
                labels: vec![],
                texts: vec![],
                power_symbols: vec![],
                no_connects: vec![], bus_entries: vec![],
                erc_exclusions: vec![], erc_pin_map: None, user_fields: Default::default(), field_layout: Default::default(), imported_from_kicad: true,
                title_block: None,
                sheets: vec![],
                instance_overrides: vec![], junctions: vec![], lines: vec![], extras: Default::default(),
            }),
            nets: None,
            // `Board` (crates/ops) always expects a placement section to
            // exist, even an empty one -- the same intermediate state a
            // real `eda board new` leaves a board in before anything is
            // placed -- so a schematic-only `Cmd` through `step()` (which
            // always builds a `Board`, PCB-only or not) does not panic in
            // `Board::placement()`.
            placement: Some(PlacementSection { outline: vec![], footprints: vec![], modules: vec![] }),
            routing: None,
            drawings: None,
        };
        save(dir, &design).unwrap();
        let meta = Meta { intent: intent_path.display().to_string(), snap_nm: mm(0.1), spacing_nm: mm(0.3) };
        std::fs::write(meta_path(dir), serde_json::to_string_pretty(&meta).unwrap()).unwrap();
    }

    /// Same two symbols as `setup_schematic`, plus a placement section
    /// that puts R1 on the PCB too -- for the undo/redo domain-scoping
    /// test, which needs one real edit of each kind.
    fn setup_both(dir: &Path) {
        setup_schematic(dir);
        let (_, mut design, _) = load(dir).unwrap();
        design.placement = Some(PlacementSection {
            outline: vec![Point { x: Nm::ZERO, y: Nm::ZERO }, Point { x: mm(20.0), y: Nm::ZERO }, Point { x: mm(20.0), y: mm(20.0) }, Point { x: Nm::ZERO, y: mm(20.0) }],
            footprints: vec![FootprintInstance { id: "R1".into(), at: Point { x: mm(10.0), y: mm(10.0) }, rot: 0, side: Side::Top, label: Default::default() }],
            modules: vec![],
        });
        save(dir, &design).unwrap();
    }

    fn net_of<'a>(nets: &'a [Net], pin: &str) -> Option<&'a Net> {
        nets.iter().find(|n| n.pins.iter().any(|p| p == pin))
    }

    /// The hard rule this task was built around: "there must be one
    /// netlist." Drawing a wire between two previously-unconnected pins
    /// must merge them into the same net *in the model the ERC export/the PCB
    /// ratsnest read* -- not just in the schematic's own drawing -- and
    /// deleting that wire must split them back apart. Exercises `AddWire`
    /// and `DeleteWire` end to end: `step` -> `reconcile_schematic` (fired
    /// because both are `Domain::Schematic`) -> `design.nets` -> `load`'s
    /// override into `model.nets`.
    #[test]
    fn schematic_wire_connects_and_disconnects_pins_on_one_netlist() {
        let dir = scratch("sch_wire_nets");
        setup_schematic(&dir);

        let (_, _, model) = load(&dir).unwrap();
        assert_ne!(net_of(&model.nets, "R1.1").unwrap().name, net_of(&model.nets, "R2.1").unwrap().name, "sanity: R1 and R2 start on separate nets");

        step(&dir, Cmd::AddWire { pts: vec![Point { x: mm(10.0), y: mm(10.0) }, Point { x: mm(20.0), y: mm(10.0) }], bus: false }, false, "test").expect("R1.1 and R2.1 both sit exactly on this wire's endpoints");

        let (_, design, model) = load(&dir).unwrap();
        assert!(design.nets.is_some(), "a schematic Cmd must persist the reconciled net list onto the design, not just compute it in-memory for this one request");
        let merged = net_of(&model.nets, "R1.1").expect("R1.1 must still be on a net");
        assert_eq!(merged.name, net_of(&model.nets, "R2.1").unwrap().name, "the wire must merge R1 and R2 onto the same net -- this is what 'the PCB ratsnest then follows' depends on");
        assert!(merged.pins.contains(&"R1.1".to_string()) && merged.pins.contains(&"R2.1".to_string()));

        let sch = design.schematic.as_ref().unwrap();
        assert_eq!(sch.wires.len(), 1);
        let wire = &sch.wires[0];
        assert!(!wire.id.is_empty(), "AddWire's id must be backfilled, same as every other addressable item");
        assert_eq!(wire.net, merged.name, "the wire's own `net` field must be filled in by reconciliation, not left blank");
        assert!(wire.pins.contains(&"R1.1".to_string()) && wire.pins.contains(&"R2.1".to_string()));

        // Deleting the wire must split the net back apart -- the "delete
        // splits" half of the same hard rule.
        let wire_id = wire.id.clone();
        step(&dir, Cmd::DeleteWire { id: wire_id }, false, "test").unwrap();
        let (_, design, model) = load(&dir).unwrap();
        assert!(design.schematic.as_ref().unwrap().wires.is_empty());
        assert_ne!(net_of(&model.nets, "R1.1").unwrap().name, net_of(&model.nets, "R2.1").unwrap().name, "deleting the connecting wire must split R1 and R2 back onto separate nets");
    }

    /// GAPS.md #20: `AddWire { bus: true }` and `AddBusEntry` both survive
    /// `reconcile_schematic`'s own in-place mutation of `sch.wires`
    /// (`Wire::bus`/`SchematicSection::bus_entries` are never touched by
    /// `eda_kicad::reconcile` -- it only ever writes `.net`/`.pins`), and
    /// `DeleteBusEntry` removes exactly the one entry by id, the same shape
    /// `DeleteWire`'s own test above already covers for plain wires.
    #[test]
    fn schematic_bus_wire_and_entry_persist_through_reconcile() {
        let dir = scratch("sch_bus_entry");
        setup_schematic(&dir);

        step(&dir, Cmd::AddWire { pts: vec![Point { x: Nm::ZERO, y: mm(30.0) }, Point { x: mm(30.0), y: mm(30.0) }], bus: true }, false, "test").unwrap();
        step(&dir, Cmd::AddBusEntry { at: Point { x: mm(10.0), y: mm(30.0) }, size: Point { x: mm(2.54), y: mm(2.54) } }, false, "test").unwrap();

        let (_, design, _model) = load(&dir).unwrap();
        let sch = design.schematic.as_ref().unwrap();
        assert_eq!(sch.wires.len(), 1);
        assert!(sch.wires[0].bus, "the wire's own bus flag must survive reconcile_schematic's in-place mutation");
        assert_eq!(sch.bus_entries.len(), 1);
        assert_eq!(sch.bus_entries[0].at, Point { x: mm(10.0), y: mm(30.0) });
        assert_eq!(sch.bus_entries[0].size, Point { x: mm(2.54), y: mm(2.54) });
        let entry_id = sch.bus_entries[0].id.clone();
        assert!(!entry_id.is_empty(), "AddBusEntry's id must be backfilled, same as every other addressable item");

        step(&dir, Cmd::DeleteBusEntry { id: entry_id }, false, "test").unwrap();
        let (_, design, _model) = load(&dir).unwrap();
        assert!(design.schematic.as_ref().unwrap().bus_entries.is_empty());
    }

    /// The other half of the "one netlist" hard rule `schematic_wire_
    /// connects_and_disconnects_pins_on_one_netlist` doesn't cover: two
    /// same-named labels merge their nets with *no wire at all* between
    /// them (`eda_kicad::sch_import::reconcile`'s own doc: "two same-
    /// named local labels anywhere on the sheet are the same net"),
    /// exactly how a real, spread-out schematic usually ties a rail
    /// together. Deleting one label must not merely remove that one net
    /// name -- once neither label exists, R1 and R2 have no shared
    /// identity left at all and must split back onto two independent
    /// (synthesized) nets, same as the wire-delete case.
    #[test]
    fn schematic_label_merges_nets_with_no_wire_between_them() {
        let dir = scratch("sch_label_nets");
        setup_schematic(&dir);

        let (_, _, model) = load(&dir).unwrap();
        assert_ne!(net_of(&model.nets, "R1.1").unwrap().name, net_of(&model.nets, "R2.1").unwrap().name, "sanity: starts on separate nets");

        // One label, exactly on each pin (no wire needed -- see reconcile's own doc).
        step(&dir, Cmd::AddLabel { net: "SIG".into(), at: Point { x: mm(10.0), y: mm(10.0) }, kind: eda_model::ir::LabelKind::Local }, false, "test").unwrap();
        step(&dir, Cmd::AddLabel { net: "SIG".into(), at: Point { x: mm(20.0), y: mm(10.0) }, kind: eda_model::ir::LabelKind::Local }, false, "test").unwrap();

        let (_, design, model) = load(&dir).unwrap();
        let merged = net_of(&model.nets, "R1.1").expect("R1.1 must still be on a net");
        assert_eq!(merged.name, "/SIG", "the merged net must take the label's own name (with the root's path, as KiCad names it), not a synthesized one");
        assert_eq!(merged.name, net_of(&model.nets, "R2.1").unwrap().name, "two same-named labels must merge R1 and R2 onto one net with no wire drawn at all");

        let sch = design.schematic.as_ref().unwrap();
        assert_eq!(sch.labels.len(), 2);
        assert!(sch.labels.iter().all(|l| !l.id.is_empty()), "AddLabel's id must be backfilled");

        // Delete one label: the two pins no longer share any identity, so
        // the net must split back apart (not just rename itself).
        let first_label_id = sch.labels[0].id.clone();
        step(&dir, Cmd::DeleteLabel { id: first_label_id }, false, "test").unwrap();
        let (_, design, model) = load(&dir).unwrap();
        assert_eq!(design.schematic.as_ref().unwrap().labels.len(), 1);
        assert_ne!(net_of(&model.nets, "R1.1").unwrap().name, net_of(&model.nets, "R2.1").unwrap().name, "removing one of the two labels must split R1 and R2 back onto separate nets");
    }

    /// `T`: free-standing text is purely cosmetic -- unlike `AddLabel`
    /// above, it must have *no* effect on connectivity at all (it names no
    /// net), while still getting the same id-backfill/undo treatment every
    /// other schematic item gets.
    #[test]
    fn schematic_text_is_added_and_deleted_without_touching_connectivity() {
        let dir = scratch("sch_text");
        setup_schematic(&dir);

        let (_, _, before) = load(&dir).unwrap();
        assert_ne!(net_of(&before.nets, "R1.1").unwrap().name, net_of(&before.nets, "R2.1").unwrap().name, "sanity: starts on separate nets");

        step(&dir, Cmd::AddSchText { content: "Power supply section".into(), at: Point { x: mm(15.0), y: mm(5.0) }, angle_millideg: 0, size_nm: mm(1.27) }, false, "test").unwrap();

        // Reconciling at all (triggered by *any* Domain::Schematic Cmd, not
        // just this one) is free to rename an unlabeled net to its own
        // synthesized `NET_<n>` -- same as `schematic_wire_connects_and_
        // disconnects_pins_on_one_netlist` above only ever asserts the two
        // pins' nets differ, never a specific name. What free text must
        // never do is *merge* them onto the same net.
        let (_, design, model) = load(&dir).unwrap();
        assert_ne!(net_of(&model.nets, "R1.1").unwrap().name, net_of(&model.nets, "R2.1").unwrap().name, "free text must not merge R1 and R2 onto the same net");

        let sch = design.schematic.as_ref().unwrap();
        assert_eq!(sch.texts.len(), 1);
        let text = &sch.texts[0];
        assert!(!text.id.is_empty(), "AddSchText's id must be backfilled, same as every other addressable schematic item");
        assert_eq!(text.content, "Power supply section");
        assert_eq!(text.at, Point { x: mm(15.0), y: mm(5.0) });

        let text_id = text.id.clone();
        step(&dir, Cmd::DeleteSchText { id: text_id }, false, "test").unwrap();
        let (_, design, _) = load(&dir).unwrap();
        assert!(design.schematic.as_ref().unwrap().texts.is_empty());
    }

    /// `U`: a rename must not silently strand a power-symbol/no-connect
    /// that named the old reference -- every `"REF.PIN"` string anywhere
    /// on the sheet has to follow it. (The wire case is covered
    /// separately, below, with real connected geometry -- a power symbol
    /// or no-connect placed at the exact position of a *wired* pin would
    /// make reconcile's own, unrelated "a no-connect point never
    /// contributes a pin" rule suppress it regardless of what this method
    /// does, so this fixture deliberately uses its own unconnected point
    /// for each, to isolate the rename cascade itself from reconcile's
    /// separate geometric re-derivation.)
    #[test]
    fn rename_symbol_cascades_through_power_symbol_and_no_connect_pin_references() {
        let dir = scratch("sch_rename_cascade");
        setup_schematic(&dir);

        let (_, mut design, _) = load(&dir).unwrap();
        {
            let sch = design.schematic.as_mut().unwrap();
            sch.power_symbols.push(eda_model::ir::PowerSymbol { id: "#PWR01".into(), lib_id: "power:GND".into(), at: Point { x: mm(50.0), y: mm(50.0) }, rot: 0, net: "GND".into(), pin: "R1.1".into() });
            sch.no_connects.push(eda_model::ir::NoConnect { id: String::new(), at: Point { x: mm(60.0), y: mm(60.0) }, pin: "R1.1".into() });
        }
        save(&dir, &design).unwrap();

        step(&dir, Cmd::RenameSymbol { id: "R1".into(), new_id: "R9".into() }, false, "test").unwrap();

        let (_, design, _) = load(&dir).unwrap();
        let sch = design.schematic.as_ref().unwrap();
        assert_eq!(sch.symbols.iter().find(|s| s.id == "R9").unwrap().id, "R9");
        assert!(sch.symbols.iter().all(|s| s.id != "R1"), "the old reference must not linger as a second symbol");
        assert_eq!(sch.power_symbols[0].pin, "R9.1");
        assert_eq!(sch.no_connects[0].pin, "R9.1");
    }

    /// The wire half of the same rule, through real connected geometry
    /// instead of a hand-set `pins` string: renaming a symbol one end of
    /// an existing wire lands on must not break that connection.
    #[test]
    fn rename_symbol_keeps_a_connected_wire_connected() {
        let dir = scratch("sch_rename_wire");
        setup_schematic(&dir);
        step(&dir, Cmd::AddWire { pts: vec![Point { x: mm(10.0), y: mm(10.0) }, Point { x: mm(20.0), y: mm(10.0) }], bus: false }, false, "test").unwrap();

        let (_, design, model) = load(&dir).unwrap();
        let before_net = net_of(&model.nets, "R2.1").unwrap().name.clone();
        assert_eq!(design.schematic.as_ref().unwrap().wires[0].pins.len(), 2, "sanity: the wire starts connected to both pins");

        step(&dir, Cmd::RenameSymbol { id: "R1".into(), new_id: "R9".into() }, false, "test").unwrap();

        let (_, design, model) = load(&dir).unwrap();
        let sch = design.schematic.as_ref().unwrap();
        assert!(sch.wires[0].pins.contains(&"R9.1".to_string()), "reconcile re-derives the wire's own pins from geometry using the renamed id -- the connection must survive the rename, not just the string");
        assert!(sch.wires[0].pins.contains(&"R2.1".to_string()));
        assert_eq!(net_of(&model.nets, "R9.1").unwrap().name, net_of(&model.nets, "R2.1").unwrap().name, "still the same merged net");
        // the net nothing drives is named as KiCad names the drawing, from its best pin, after the rename too (r3 A3-H3)
        assert_eq!(before_net, "Net-(R1-Pad1)");
        assert_eq!(net_of(&model.nets, "R2.1").unwrap().name, "Net-(R2-Pad1)", "KiCad's name for R9.1 and R2.1");
    }

    #[test]
    fn rename_symbol_refuses_a_duplicate_id_and_an_unknown_source() {
        let dir = scratch("sch_rename_refuse");
        setup_schematic(&dir);
        assert!(step(&dir, Cmd::RenameSymbol { id: "R1".into(), new_id: "R2".into() }, false, "test").is_err(), "R2 already names another symbol on the sheet");
        assert!(step(&dir, Cmd::RenameSymbol { id: "R1".into(), new_id: "".into() }, false, "test").is_err(), "a blank reference is refused");
        assert!(step(&dir, Cmd::RenameSymbol { id: "R404".into(), new_id: "R9".into() }, false, "test").is_err(), "no symbol named R404 exists");
        // Renaming to its own current id is a harmless no-op, not an error.
        step(&dir, Cmd::RenameSymbol { id: "R1".into(), new_id: "R1".into() }, false, "test").unwrap();
    }

    /// `X`/`Y`: KiCad's own symbols never carry both mirror flags at once
    /// (only 3 states: none, X, Y) -- turning one axis on must turn the
    /// other off, the same way a real `SetOrientation` call replaces the
    /// whole orientation rather than adding a flag.
    #[test]
    fn mirror_x_and_mirror_y_are_mutually_exclusive() {
        let dir = scratch("sch_mirror_exclusive");
        setup_schematic(&dir);

        step(&dir, Cmd::MirrorSymbol { id: "R1".into(), unit: None }, false, "test").unwrap();
        let (_, design, _) = load(&dir).unwrap();
        let r1 = |d: &eda_model::ir::Design| d.schematic.as_ref().unwrap().symbols.iter().find(|s| s.id == "R1").unwrap().clone();
        assert!(r1(&design).mirrored && !r1(&design).mirror_y, "X alone sets mirrored");

        step(&dir, Cmd::MirrorSymbolVertical { id: "R1".into(), unit: None }, false, "test").unwrap();
        let (_, design, _) = load(&dir).unwrap();
        assert!(!r1(&design).mirrored && r1(&design).mirror_y, "Y must clear the X flag it replaces, not add to it");

        step(&dir, Cmd::MirrorSymbol { id: "R1".into(), unit: None }, false, "test").unwrap();
        let (_, design, _) = load(&dir).unwrap();
        assert!(r1(&design).mirrored && !r1(&design).mirror_y, "and X must clear Y back, symmetrically");

        // Each hotkey is still its own toggle: pressing the same one twice
        // returns to "no mirror", not a stuck state.
        step(&dir, Cmd::MirrorSymbol { id: "R1".into(), unit: None }, false, "test").unwrap();
        let (_, design, _) = load(&dir).unwrap();
        assert!(!r1(&design).mirrored && !r1(&design).mirror_y);
    }

    /// `dialog_erc.cpp`'s "Exclude this violation"/un-exclude: refuses a
    /// blank location (nothing to key on, same limitation `Exclusions`
    /// itself has), is idempotent (excluding the same finding twice does
    /// not duplicate it), refuses un-excluding something never excluded,
    /// and persists in `design.schematic.erc_exclusions` sorted by
    /// (check, location).
    #[test]
    fn erc_exclusion_add_and_delete() {
        let dir = scratch("sch_erc_exclusion");
        setup_schematic(&dir);

        assert!(
            step(&dir, Cmd::AddErcExclusion { check: "pin_not_connected".into(), location: "".into(), comment: String::new(), marker: None }, false, "test").is_err(),
            "a blank location is refused -- nothing to key an exclusion on"
        );

        step(&dir, Cmd::AddErcExclusion { check: "pin_not_connected".into(), location: "R2.1".into(), comment: String::new(), marker: None }, false, "test").unwrap();
        step(&dir, Cmd::AddErcExclusion { check: "pin_not_connected".into(), location: "R1.1".into(), comment: String::new(), marker: None }, false, "test").unwrap();
        // Adding the same one again is a harmless no-op, not a duplicate.
        step(&dir, Cmd::AddErcExclusion { check: "pin_not_connected".into(), location: "R1.1".into(), comment: String::new(), marker: None }, false, "test").unwrap();

        let (_, design, _) = load(&dir).unwrap();
        let exclusions = &design.schematic.as_ref().unwrap().erc_exclusions;
        assert_eq!(exclusions.len(), 2, "the repeated add must not duplicate");
        assert_eq!(
            exclusions,
            &vec![
                eda_model::ir::ErcExclusion { check: "pin_not_connected".into(), location: "R1.1".into(), ..Default::default() },
                eda_model::ir::ErcExclusion { check: "pin_not_connected".into(), location: "R2.1".into(), ..Default::default() },
            ],
            "sorted by (check, location), not insertion order"
        );

        assert!(
            step(&dir, Cmd::DeleteErcExclusion { check: "pin_not_connected".into(), location: "R404.1".into(), sheet: None }, false, "test").is_err(),
            "nothing excluded under this key"
        );
        step(&dir, Cmd::DeleteErcExclusion { check: "pin_not_connected".into(), location: "R1.1".into(), sheet: None }, false, "test").unwrap();
        let (_, design, _) = load(&dir).unwrap();
        let exclusions = &design.schematic.as_ref().unwrap().erc_exclusions;
        assert_eq!(exclusions, &vec![eda_model::ir::ErcExclusion { check: "pin_not_connected".into(), location: "R2.1".into(), ..Default::default() }]);
    }

    /// A DRC exclusion from the report's own violation: what the studio sends when the user excludes it.
    fn exclusion_of(v: &serde_json::Value, comment: &str) -> eda_model::ir::DrcExclusion {
        let strings = |key: &str| -> Vec<String> { v["items"].as_array().unwrap().iter().map(|i| i[key].as_str().unwrap_or("").to_string()).collect() };
        eda_model::ir::DrcExclusion {
            check: v["type"].as_str().unwrap().to_string(),
            items: strings("uuid"),
            ids: strings("id"),
            positions_nm: v["marker_nm"].as_array().unwrap().iter().map(|p| [Nm::new(p[0].as_i64().unwrap()), Nm::new(p[1].as_i64().unwrap())]).collect(),
            comment: comment.to_string(),
        }
    }

    /// `kicad-cli pcb drc` on the board the studio derived in `dir`, asked for `severities` and nothing else: the violations of `kind` it lists as
    /// `(excluded, severity)`. The derived project is the one the studio's last run wrote.
    fn kicad_cli_lists(dir: &Path, severities: &[&str], kind: &str) -> Vec<(bool, String)> {
        let cli = eda_kicad_engine::find_cli().expect("checked by the caller");
        let board = dir.join(".kicad").join("board.kicad_pcb");
        let out = dir.join(".kicad").join("direct.json");
        let ran = eda_kicad_engine::cli_command(&cli, None).args(["pcb", "drc", "--format", "json", "--units", "mm"]).args(severities).arg("-o").arg(&out).arg(&board).output().expect("kicad-cli runs");
        assert!(out.exists(), "kicad-cli wrote no report: {}{}", String::from_utf8_lossy(&ran.stdout), String::from_utf8_lossy(&ran.stderr));
        let report: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&out).unwrap()).unwrap();
        report["violations"].as_array().unwrap().iter().filter(|v| v["type"] == kind).map(|v| (v["excluded"].as_bool().unwrap_or(false), v["severity"].as_str().unwrap().to_string())).collect()
    }

    /// A violation waived in the studio reaches kicad-cli through the derived `.kicad_pro` (slow tier: a dozen kicad-cli runs): it is
    /// listed as excluded when asked for exclusions and left out of a report that is not, and Remove (or Undo) puts it back. That holds where the report
    /// says enough to guess the marker's position (a via, the middle of a track), and for a clearance between a via and a track, whose marker sits at
    /// the contact point of the two -- a position kicad-cli's report does not give, which the studio computes as KiCad's collision does
    /// (`eda_kicad::drc_exclusions::contact_point`).
    #[test]
    fn a_waived_violation_reaches_kicad_cli_through_the_derived_project_and_kicad_cli_stops_reporting_it() {
        if std::env::var_os("EDA_SLOW_TESTS").is_none() {
            eprintln!("skipped: slow test; set EDA_SLOW_TESTS=1 to run it");
            return;
        }
        if eda_kicad_engine::find_cli().is_none() {
            eprintln!("kicad-cli not found; skipping");
            return;
        }
        let dir = scratch("drc_exclusions");
        setup(&dir);
        // A via with a 25 um ring (minimum 100), a 100 um track (minimum 200), and a via 100 um from the side of a track (clearance 200):
        // the marker of that one sits on the track beside the via, at a point no position in the report is (the track's nearest point to the via's centre).
        step(&dir, Cmd::AddVia { net: "GND".into(), x: mm(10.0), y: mm(15.0), drill: mm(0.3), diameter: mm(0.35), from_layer: "F.Cu".into(), to_layer: "B.Cu".into() }, false, "test").unwrap();
        step(&dir, Cmd::AddTrack { net: "VCC".into(), layer: "F.Cu".into(), width: mm(0.1), pts: vec![Point { x: mm(2.0), y: mm(8.0) }, Point { x: Nm::new(6_001_000), y: mm(8.0) }] }, false, "test").unwrap();
        step(&dir, Cmd::AddTrack { net: "GND".into(), layer: "F.Cu".into(), width: mm(0.2), pts: vec![Point { x: mm(2.0), y: mm(12.0) }, Point { x: mm(12.0), y: mm(12.0) }] }, false, "test").unwrap();
        step(&dir, Cmd::AddVia { net: "VCC".into(), x: mm(6.1), y: mm(12.5), drill: mm(0.3), diameter: mm(0.6), from_layer: "F.Cu".into(), to_layer: "B.Cu".into() }, false, "test").unwrap();

        let find = |report: &serde_json::Value, kind: &str| -> serde_json::Value { report["violations"].as_array().unwrap().iter().find(|v| v["type"] == kind).cloned().unwrap_or_else(|| panic!("no {kind} in {report:#}")) };
        let first = crate::kicad_engine::drc_with(&dir, false, false).expect("kicad-cli ran");
        let (via, track, clearance) = (find(&first, "annular_width"), find(&first, "track_width"), find(&first, "clearance"));
        assert!([&via, &track, &clearance].iter().all(|v| v["excluded"] == false), "nothing is waived yet");
        let counts = |r: &serde_json::Value, kind: &str| r["counts"][kind].as_u64().unwrap_or(0);
        assert_eq!((counts(&first, "annular_width"), counts(&first, "track_width"), counts(&first, "clearance")), (1, 1, 1));

        // Exclude the three together, as "Exclude all of this type" would: one step.
        step(&dir, Cmd::AddDrcExclusions { exclusions: vec![exclusion_of(&via, ""), exclusion_of(&track, "thin on purpose"), exclusion_of(&clearance, "")] }, false, "ui").unwrap();
        let after = crate::kicad_engine::drc_with(&dir, false, false).expect("kicad-cli ran");
        for kind in ["annular_width", "track_width", "clearance"] {
            let v = find(&after, kind);
            assert_eq!(v["excluded"], true, "{kind} is waived in the studio's report");
            assert_eq!(v["kicad_matched"], true, "{kind}: kicad-cli matches the exclusion itself");
            assert_eq!(counts(&after, kind), 0, "a waived violation is not counted");
        }
        assert_eq!(find(&after, "track_width")["comment"], "thin on purpose", "the comment goes to kicad-cli and comes back");
        let project: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.join(".kicad").join("board.kicad_pro")).unwrap()).unwrap();
        assert!(project["board"]["design_settings"]["drc_exclusions"].as_array().is_some_and(|l| l.len() >= 2), "the derived project lists the waived violations: {project}");

        // kicad-cli itself, on the derived files: a report that does not ask for exclusions no longer has them; one that does has them flagged.
        let plain = ["--severity-error", "--severity-warning"];
        assert!(kicad_cli_lists(&dir, &plain, "annular_width").is_empty(), "kicad-cli stops reporting the via");
        assert!(kicad_cli_lists(&dir, &plain, "track_width").is_empty(), "and the track");
        assert!(kicad_cli_lists(&dir, &plain, "clearance").is_empty(), "and the clearance, at the contact point the studio computed");
        assert_eq!(kicad_cli_lists(&dir, &["--severity-exclusions"], "clearance"), vec![(true, "error".to_string())], "one excluded marker, no stray one of a guess");
        assert_eq!(kicad_cli_lists(&dir, &["--severity-exclusions"], "annular_width"), vec![(true, "error".to_string())], "asked for exclusions it lists the via, flagged");
        assert_eq!(kicad_cli_lists(&dir, &["--severity-all"], "track_width"), vec![(true, "error".to_string())]);

        // Remove one: back in the report, and kicad-cli finds it again.
        step(&dir, Cmd::DeleteDrcExclusions { exclusions: vec![eda_model::ir::DrcExclusionKey { check: "annular_width".into(), items: exclusion_of(&via, "").items, positions_nm: vec![] }] }, false, "ui").unwrap();
        let removed = crate::kicad_engine::drc_with(&dir, false, false).expect("kicad-cli ran");
        assert_eq!(find(&removed, "annular_width")["excluded"], false);
        assert_eq!(counts(&removed, "annular_width"), 1);
        assert_eq!(kicad_cli_lists(&dir, &plain, "annular_width").len(), 1, "kicad-cli reports it again");
        assert!(kicad_cli_lists(&dir, &plain, "track_width").is_empty(), "the others stay waived");

        // Delete All Markers with "Errors, Warnings and Exclusions": KiCad's next run records the markers that are left, and none is, so no violation is
        // waived any more and kicad-cli reports the track again.
        step(&dir, Cmd::ClearDrcExclusions, false, "ui").unwrap();
        assert!(load(&dir).unwrap().1.drawings.map_or(true, |d| d.drc_exclusions.is_empty()));
        // (a run of the studio's engine writes the derived files kicad-cli is then run on directly)
        let cleared = crate::kicad_engine::drc_with(&dir, false, false).expect("kicad-cli ran");
        assert_eq!((find(&cleared, "track_width")["excluded"].clone(), counts(&cleared, "track_width")), (serde_json::json!(false), 1), "the studio's report has the track again");
        assert_eq!(kicad_cli_lists(&dir, &plain, "track_width").len(), 1, "kicad-cli reports the track again");
        assert!(kicad_cli_lists(&dir, &["--severity-exclusions"], "track_width").is_empty(), "and has no excluded marker for it");
        undo(&dir, "test", Some(Domain::Pcb)).unwrap();
        assert_eq!(load(&dir).unwrap().1.drawings.unwrap().drc_exclusions.len(), 2, "Undo brings the two that were left back");
        crate::kicad_engine::drc_with(&dir, false, false).expect("kicad-cli ran");
        assert!(kicad_cli_lists(&dir, &plain, "track_width").is_empty(), "and the track is waived for kicad-cli again");

        // Undo takes the removal back (the via is waived again), and another Undo the exclusions.
        undo(&dir, "test", Some(Domain::Pcb)).unwrap();
        assert_eq!(load(&dir).unwrap().1.drawings.unwrap().drc_exclusions.len(), 3);
        undo(&dir, "test", Some(Domain::Pcb)).unwrap();
        assert!(load(&dir).unwrap().1.drawings.map_or(true, |d| d.drc_exclusions.is_empty()));
    }

    /// Schematic Setup > Violation Severity reaches kicad-cli's ERC through the derived project (slow tier): a check set to Error is
    /// reported as one, one set to Ignore is not run and shows up in the report's ignored checks. Undo takes the table back.
    #[test]
    fn a_changed_erc_severity_changes_what_kicad_cli_reports_and_undo_takes_it_back() {
        if std::env::var_os("EDA_SLOW_TESTS").is_none() {
            eprintln!("skipped: slow test; set EDA_SLOW_TESTS=1 to run it");
            return;
        }
        if eda_kicad_engine::find_cli().is_none() {
            eprintln!("kicad-cli not found; skipping");
            return;
        }
        let dir = scratch("erc_severities");
        setup(&dir);
        // The derived schematic of this board has symbols with no footprint library (a bare `2PAD`): `footprint_link_issues`, which the derived project
        // ignores as it ignores every library check (`effective_erc_severities`) until Schematic Setup turns it on.
        let check = "footprint_link_issues";
        let of = |report: &serde_json::Value, severity: &str| report["violations"].as_array().unwrap().iter().filter(|v| v["check"] == check && v["severity"] == severity).count();
        let ignored = |report: &serde_json::Value| report["ignored_checks"].as_array().unwrap().iter().any(|c| c["key"] == check);
        let before = crate::kicad_engine::erc(&dir).expect("kicad-cli ran");
        assert!(of(&before, "warning") + of(&before, "error") == 0 && ignored(&before), "{before:#}");

        let table = |pairs: &[(&str, &str)]| -> std::collections::BTreeMap<String, String> { pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect() };
        step(&dir, Cmd::SetErcSeverities { severities: table(&[(check, "warning")]) }, false, "ui").unwrap();
        let warnings = crate::kicad_engine::erc(&dir).expect("kicad-cli ran");
        let n = of(&warnings, "warning");
        assert!(n > 0 && of(&warnings, "error") == 0 && !ignored(&warnings), "turned on, the check reports the bare footprints: {warnings:#}");

        step(&dir, Cmd::SetErcSeverities { severities: table(&[(check, "error")]) }, false, "ui").unwrap();
        let errors = crate::kicad_engine::erc(&dir).expect("kicad-cli ran");
        assert_eq!((of(&errors, "error"), of(&errors, "warning")), (n, 0), "the check is reported as an error now");

        undo(&dir, "test", Some(Domain::Schematic)).unwrap();
        undo(&dir, "test", Some(Domain::Schematic)).unwrap();
        let back = crate::kicad_engine::erc(&dir).expect("kicad-cli ran");
        assert_eq!((of(&back, "warning") + of(&back, "error"), ignored(&back)), (0, true), "Undo takes both back");
    }

    /// `E`/`V`/`F`: each field is independently settable -- editing just
    /// the footprint must not reset a value set by an earlier, separate
    /// edit back to blank.
    #[test]
    fn edit_symbol_fields_updates_only_the_fields_given() {
        let dir = scratch("sch_edit_fields");
        setup_schematic(&dir);

        step(&dir, Cmd::EditSymbolFields { id: "R1".into(), value: Some("10k".into()), footprint: None, datasheet: None }, false, "test").unwrap();
        step(&dir, Cmd::EditSymbolFields { id: "R1".into(), value: None, footprint: Some("Resistor_SMD:R_0603".into()), datasheet: None }, false, "test").unwrap();

        let (_, design, _) = load(&dir).unwrap();
        let r1 = design.schematic.as_ref().unwrap().symbols.iter().find(|s| s.id == "R1").unwrap();
        assert_eq!(r1.value, "10k", "the second edit (footprint only) must not have reset the first edit's value");
        assert_eq!(r1.footprint, "Resistor_SMD:R_0603");
        assert_eq!(r1.datasheet, "", "never touched, stays at its default");
    }

    /// Symbol Fields Table Apply: the whole batch (cell edits + column
    /// add/rename) is ONE verb, so a single undo reverts all of it, and a
    /// batch with one bad edit applies none of it.
    #[test]
    fn set_symbol_fields_is_one_atomic_undo_step() {
        use eda_ops::fields_table::{FieldEdit, FieldRename};
        let dir = scratch("sch_fields_table");
        setup_schematic(&dir);

        let cmd = Cmd::SetSymbolFields {
            edits: vec![
                FieldEdit { id: "R1".into(), field: "Value".into(), value: "10k".into() },
                FieldEdit { id: "R2".into(), field: "Value".into(), value: "10k".into() },
                FieldEdit { id: "R1".into(), field: "MPN".into(), value: "ERJ-3".into() },
            ],
            add_fields: vec!["MPN".into()],
            rename_fields: vec![],
            remove_fields: vec![],
        };
        step(&dir, cmd, false, "test").unwrap();
        let (_, design, _) = load(&dir).unwrap();
        let sch = design.schematic.as_ref().unwrap();
        assert!(sch.symbols.iter().all(|s| s.value == "10k"));
        assert_eq!(sch.user_fields["R1"]["MPN"], "ERJ-3");
        assert_eq!(sch.user_fields["R2"]["MPN"], "", "added column exists (empty) on every symbol");

        // Atomic refusal: a bad edit anywhere in the batch applies nothing.
        let bad = Cmd::SetSymbolFields {
            edits: vec![FieldEdit { id: "R1".into(), field: "Value".into(), value: "99".into() }, FieldEdit { id: "R1".into(), field: "Reference".into(), value: "X1".into() }],
            add_fields: vec![],
            rename_fields: vec![],
            remove_fields: vec![],
        };
        assert!(step(&dir, bad, false, "test").is_err());
        let (_, design, _) = load(&dir).unwrap();
        assert_eq!(design.schematic.as_ref().unwrap().symbols[0].value, "10k");

        // A rename in a second Apply...
        step(&dir, Cmd::SetSymbolFields { edits: vec![], add_fields: vec![], rename_fields: vec![FieldRename { from: "MPN".into(), to: "Part Number".into() }], remove_fields: vec![] }, false, "test").unwrap();
        let (_, design, _) = load(&dir).unwrap();
        assert_eq!(design.schematic.as_ref().unwrap().user_fields["R1"]["Part Number"], "ERJ-3");

        // ...undoes alone; one more undo reverts the entire first Apply.
        undo(&dir, "test", Some(Domain::Schematic)).unwrap();
        let (_, design, _) = load(&dir).unwrap();
        assert_eq!(design.schematic.as_ref().unwrap().user_fields["R1"]["MPN"], "ERJ-3");
        undo(&dir, "test", Some(Domain::Schematic)).unwrap();
        let (_, design, _) = load(&dir).unwrap();
        let sch = design.schematic.as_ref().unwrap();
        assert!(sch.symbols.iter().all(|s| s.value.is_empty()), "one undo reverted every cell edit of the batch");
        assert!(sch.user_fields.is_empty(), "and the added column");
    }

    /// The Symbol Fields Table's attribute columns: the table shows them, a staged edit regroups the table without taking its row away, Apply sets the flags on the
    /// symbol as one undo step, and "Include 'DNP' Symbols" off leaves a Do not populate symbol out of the table, an export and kicad-cli's job.
    #[test]
    fn the_fields_table_shows_and_edits_the_attribute_columns_and_filters_dnp() {
        let dir = scratch("sch_fields_table_attrs");
        setup_schematic(&dir);
        let table = |req: serde_json::Value| crate::sch_api::fields_table(&dir, req.to_string().as_bytes());
        let refs = |v: &serde_json::Value| v["rows"].as_array().unwrap().iter().map(|r| r["cells"][0].as_str().unwrap().to_string()).collect::<Vec<_>>();
        let col = |v: &serde_json::Value, name: &str| v["spec"]["columns"].as_array().unwrap().iter().position(|c| c["name"] == name).unwrap_or_else(|| panic!("no column {name}"));

        // the dialog's own view has the attribute columns, grouped on, and every symbol listed
        let v = table(serde_json::json!({}));
        assert_eq!(v["ok"], serde_json::json!(true), "{v}");
        let (dnp, bom) = (col(&v, "${DNP}"), col(&v, "${EXCLUDE_FROM_BOM}"));
        assert_eq!(v["spec"]["columns"][dnp]["group_by"], serde_json::json!(true));
        assert_eq!(v["presets"], serde_json::json!(["Default Editing", "Grouped By Value", "Grouped By Value and Footprint", "Attributes"]));
        assert_eq!(v["spec"]["columns"][bom]["group_by"], serde_json::json!(true));
        // both symbols have the same value, footprint and attributes: one row
        assert_eq!(refs(&v), vec!["R1, R2"]);

        // Apply: R2 is marked Do not populate, one undo step
        use eda_ops::fields_table::FieldEdit;
        let edit = |id: &str, field: &str, value: &str| Cmd::SetSymbolFields { edits: vec![FieldEdit { id: id.into(), field: field.into(), value: value.into() }], add_fields: vec![], rename_fields: vec![], remove_fields: vec![] };
        step(&dir, edit("R2", "${DNP}", "1"), false, "test").unwrap();
        let flags = |dir: &Path| -> Vec<(String, bool, bool)> { load(dir).unwrap().1.schematic.as_ref().unwrap().symbols.iter().map(|s| (s.id.clone(), s.dnp, s.exclude_from_bom)).collect() };
        assert_eq!(flags(&dir), vec![("R1".to_string(), false, false), ("R2".to_string(), true, false)]);
        // the two now differ in a Group By column, so they are rows of their own
        let v = table(serde_json::json!({}));
        assert_eq!(refs(&v), vec!["R1", "R2"]);
        assert_eq!(v["rows"][1]["cells"][dnp], serde_json::json!("1"));

        // "Include 'DNP' Symbols" off: R2 is gone from the table and from the export text
        let mut spec = v["spec"].clone();
        spec["exclude_dnp"] = serde_json::json!(true);
        let v = table(serde_json::json!({ "spec": spec }));
        assert_eq!(refs(&v), vec!["R1"]);
        let exported = crate::sch_api::bom_export(&dir, serde_json::json!({ "spec": spec }).to_string().as_bytes());
        assert!(exported["text"].as_str().unwrap().contains("R1") && !exported["text"].as_str().unwrap().contains("R2"), "{exported}");
        // an edit that is staged and not applied changes the cell but not the rows (the filter reads the sheet): R1 ticked DNP is still listed, as a row of its own
        let staged = serde_json::json!({ "edits": [{ "id": "R1", "field": "${DNP}", "value": "1" }], "add_fields": [], "rename_fields": [], "remove_fields": [] });
        let v = table(serde_json::json!({ "spec": spec, "changes": staged }));
        assert_eq!(refs(&v), vec!["R1"]);
        assert_eq!(v["rows"][0]["cells"][dnp], serde_json::json!("1"));
        // kicad-cli is told too
        let (preset, _) = crate::sch_export_api::bom_presets(&serde_json::json!({ "spec": spec })).unwrap();
        assert_eq!(preset["exclude_dnp"], serde_json::json!(true));

        // a built-in preset: the Attributes view shows the four attribute columns
        let v = table(serde_json::json!({ "preset": "Attributes" }));
        assert_eq!(v["spec"]["columns"][col(&v, "${EXCLUDE_FROM_SIM}")]["show"], serde_json::json!(true));
        assert_eq!(v["spec"]["include_excluded_from_bom"], serde_json::json!(true));
        let bad = table(serde_json::json!({ "preset": "Nope" }));
        assert_eq!(bad["ok"], serde_json::json!(false));

        // one undo puts the flag back
        undo(&dir, "test", Some(Domain::Schematic)).unwrap();
        assert_eq!(flags(&dir), vec![("R1".to_string(), false, false), ("R2".to_string(), false, false)]);
        // a generated field that is no attribute stays read-only
        assert!(step(&dir, edit("R1", "${QUANTITY}", "5"), false, "test").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Find and Replace's Replace / Replace All: one undo step each; Replace
    /// can be restricted to one match key; references are only touched with
    /// `replace_references`; nothing matched is refused.
    #[test]
    fn replace_text_replace_all_and_single_with_undo() {
        use eda_ops::search::{MatchMode, SearchData};
        let dir = scratch("sch_replace_text");
        setup_schematic(&dir);
        step(&dir, Cmd::EditSymbolFields { id: "R1".into(), value: Some("10k".into()), footprint: None, datasheet: None }, false, "test").unwrap();
        step(&dir, Cmd::EditSymbolFields { id: "R2".into(), value: Some("22K".into()), footprint: None, datasheet: None }, false, "test").unwrap();
        step(&dir, Cmd::AddSchText { content: "set to 10k".into(), at: Point { x: Nm::ZERO, y: Nm::ZERO }, angle_millideg: 0, size_nm: mm(1.27) }, false, "test").unwrap();

        let values = |dir: &Path| -> Vec<String> {
            let (_, design, _) = load(dir).unwrap();
            design.schematic.as_ref().unwrap().symbols.iter().map(|s| s.value.clone()).collect()
        };

        // Replace All, case-insensitive: "K" also hits "22K" and the note text.
        let search = SearchData { find: "k".into(), replace: "kR".into(), ..Default::default() };
        step(&dir, Cmd::ReplaceText { search: search.clone(), items: None, all_sheets: false }, false, "test").unwrap();
        assert_eq!(values(&dir), vec!["10kR".to_string(), "22kR".to_string()]);
        let (_, design, _) = load(&dir).unwrap();
        assert_eq!(design.schematic.as_ref().unwrap().texts[0].content, "set to 10kR");

        undo(&dir, "test", Some(Domain::Schematic)).unwrap();
        assert_eq!(values(&dir), vec!["10k".to_string(), "22K".to_string()], "one undo reverts the whole Replace All");
        let (_, design, _) = load(&dir).unwrap();
        assert_eq!(design.schematic.as_ref().unwrap().texts[0].content, "set to 10k");

        // Single "Replace": only the keyed match changes.
        step(&dir, Cmd::ReplaceText { search: search.clone(), items: Some(vec!["field:R2:Value".into()]), all_sheets: false }, false, "test").unwrap();
        assert_eq!(values(&dir), vec!["10k".to_string(), "22kR".to_string()]);

        // Whole-word + match-case: "10K" does not match "10k"; nothing to replace is refused.
        let strict = SearchData { find: "10K".into(), replace: "x".into(), match_case: true, mode: MatchMode::WholeWord, ..Default::default() };
        assert!(step(&dir, Cmd::ReplaceText { search: strict, items: None, all_sheets: false }, false, "test").is_err());

        // Reference replacement needs replace_references, then renames like `RenameSymbol`.
        let refs_off = SearchData { find: "R1".into(), replace: "R7".into(), mode: MatchMode::WholeWord, ..Default::default() };
        assert!(step(&dir, Cmd::ReplaceText { search: refs_off.clone(), items: None, all_sheets: false }, false, "test").is_err(), "references are not replaced by default");
        let refs_on = SearchData { replace_references: true, ..refs_off };
        step(&dir, Cmd::ReplaceText { search: refs_on, items: None, all_sheets: false }, false, "test").unwrap();
        let (_, design, _) = load(&dir).unwrap();
        let ids: Vec<&str> = design.schematic.as_ref().unwrap().symbols.iter().map(|s| s.id.as_str()).collect();
        assert!(ids.contains(&"R7") && !ids.contains(&"R1"), "{ids:?}");
    }

    /// Pin-map cell edits are symmetric (`changeErrorLevel` writes both
    /// triangles), persist additively, undo as one step each, and Reset
    /// restores the absent/default form.
    #[test]
    fn erc_pin_map_cell_is_symmetric_undoable_and_resettable() {
        let dir = scratch("sch_erc_pin_map");
        setup_schematic(&dir);
        let pin_map = |dir: &Path| load(dir).unwrap().1.schematic.unwrap().erc_pin_map;
        assert!(pin_map(&dir).is_none(), "absent = KiCad default");

        step(&dir, Cmd::SetErcPinMapCell { a: 1, b: 1, level: 0 }, false, "test").unwrap(); // output<->output -> OK
        step(&dir, Cmd::SetErcPinMapCell { a: 1, b: 6, level: 2 }, false, "test").unwrap(); // output<->unspecified -> error
        let m = pin_map(&dir).unwrap().matrix;
        assert_eq!(m[1][1], 0);
        assert_eq!((m[1][6], m[6][1]), (2, 2), "the mirror cell follows");
        assert_eq!(m[0][0], 0, "everything else is still the default");
        assert_eq!(m[1][8], 2, "output<->power_out stays an error");

        assert!(step(&dir, Cmd::SetErcPinMapCell { a: 12, b: 0, level: 1 }, false, "test").is_err());
        assert!(step(&dir, Cmd::SetErcPinMapCell { a: 0, b: 0, level: 3 }, false, "test").is_err());

        undo(&dir, "test", Some(Domain::Schematic)).unwrap();
        assert_eq!(pin_map(&dir).unwrap().matrix[1][6], 1, "undo restores the previous cell (default: warning)");

        step(&dir, Cmd::ResetErcPinMap, false, "test").unwrap();
        assert!(pin_map(&dir).is_none());
        assert!(step(&dir, Cmd::ResetErcPinMap, false, "test").is_err(), "already default");
        undo(&dir, "test", Some(Domain::Schematic)).unwrap();
        assert!(pin_map(&dir).is_some(), "undo of Reset brings the custom map back");
    }

    /// The `/api/sch/*` queries over a real board directory: the fields
    /// table regroups on *staged* (unapplied) changes, the BOM export writes
    /// inside the board directory only, Find returns ordered match keys, and
    /// the pin-map query reports custom vs default.
    #[test]
    fn sch_api_fields_table_bom_export_find_and_pin_map() {
        use serde_json::{json, Value};
        let dir = scratch("sch_api");
        setup_schematic(&dir);
        step(&dir, Cmd::EditSymbolFields { id: "R1".into(), value: Some("10k".into()), footprint: Some("R_0603".into()), datasheet: None }, false, "test").unwrap();
        step(&dir, Cmd::EditSymbolFields { id: "R2".into(), value: Some("22k".into()), footprint: Some("R_0603".into()), datasheet: None }, false, "test").unwrap();
        let call = |f: fn(&Path, &[u8]) -> Value, v: Value| f(&dir, v.to_string().as_bytes());

        // Default view: one row per distinct value+footprint.
        let t = call(crate::sch_api::fields_table, json!({}));
        assert_eq!(t["ok"], true, "{t}");
        assert_eq!(t["rows"].as_array().unwrap().len(), 2);

        // Staged (unapplied) edit making both values equal regroups them into one "R1-R2"-style row...
        let t = call(
            crate::sch_api::fields_table,
            json!({ "changes": { "edits": [{ "id": "R2", "field": "Value", "value": "10k" }] } }),
        );
        let rows = t["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 1, "{t}");
        assert_eq!(rows[0]["cells"][0], "R1, R2", "two consecutive refs are listed, not ranged");
        // ...without having touched the design on disk.
        let (_, design, _) = load(&dir).unwrap();
        assert_eq!(design.schematic.as_ref().unwrap().symbols[1].value, "22k");

        // BOM export: preview, then write; escaping the board dir is refused.
        let p = call(crate::sch_api::bom_export, json!({ "path": "export/bom.csv", "preview": true }));
        // the dialog's own view is KiCad's "Default Editing" (`BOM_PRESET::DefaultEditing`): the attribute columns that decide whether a part is on the BOM and the board sit
        // after the value; an export writes them in words, nothing for a flag that is off (KiCad 25ec2335 `getAttributeResolvedValue`)
        assert!(p["text"].as_str().unwrap().starts_with("\"Reference\",\"Qty\",\"Value\",\"DNP\",\"Exclude from BOM\",\"Exclude from Board\",\"Footprint\",\"Datasheet\"\n"), "{p}");
        assert!(!dir.join("export/bom.csv").exists(), "preview writes nothing");
        let w = call(crate::sch_api::bom_export, json!({ "path": "export/bom.csv" }));
        assert_eq!(w["ok"], true, "{w}");
        assert!(std::fs::read_to_string(dir.join("export/bom.csv")).unwrap().contains("\"R1\",\"1\",\"10k\",\"\",\"\",\"\",\"R_0603\""));
        assert_eq!(call(crate::sch_api::bom_export, json!({ "path": "../evil.csv" }))["ok"], false);

        // Find: Value fields are visible, Footprint is hidden until asked for.
        let f = call(crate::sch_api::find, json!({ "search": { "find": "r_0603" } }));
        assert_eq!(f["matches"].as_array().unwrap().len(), 0, "hidden Footprint fields need 'search all fields'");
        let f = call(crate::sch_api::find, json!({ "search": { "find": "r_0603", "search_hidden_fields": true } }));
        let keys: Vec<&str> = f["matches"].as_array().unwrap().iter().map(|m| m["key"].as_str().unwrap()).collect();
        assert!(keys.contains(&"field:R1:Footprint") && keys.contains(&"field:R2:Footprint"), "{keys:?}");
        // x-ordered: R1 (x=10000) before R2 (x=20000).
        assert!(keys.iter().position(|k| *k == "field:R1:Footprint") < keys.iter().position(|k| *k == "field:R2:Footprint"));

        // Pin map: default, then custom.
        let m = crate::sch_api::erc_pin_map(&dir);
        assert_eq!(m["custom"], false);
        step(&dir, Cmd::SetErcPinMapCell { a: 1, b: 1, level: 0 }, false, "test").unwrap();
        let m = crate::sch_api::erc_pin_map(&dir);
        assert_eq!((m["custom"].clone(), m["matrix"][1][1].clone()), (json!(true), json!(0)));
    }

    /// Find across the sheets (`POST /api/sch/find` with `all_sheets`): every sheet's matches, in page order, each with the sheet it is on, and the
    /// rank of the sheet in view where a Find with no cursor starts.
    #[test]
    fn find_walks_every_sheet_in_page_order() {
        use serde_json::{json, Value};
        let dir = scratch("sch_find_sheets");
        setup_schematic(&dir);
        step(&dir, Cmd::EditSymbolFields { id: "R1".into(), value: Some("10k".into()), footprint: None, datasheet: None }, false, "test").unwrap();
        step(&dir, Cmd::EditSymbolFields { id: "R2".into(), value: Some("10k".into()), footprint: None, datasheet: None }, false, "test").unwrap();
        // R2 moves to a sheet of its own
        let (_, mut design, _) = load(&dir).unwrap();
        let root = design.schematic.as_mut().unwrap();
        let r2 = root.symbols.iter().position(|s| s.id == "R2").map(|i| root.symbols.remove(i)).unwrap();
        root.sheets.push(eda_model::ir::SheetInstance { id: "s1".into(), name: "Sub".into(), file: "sub.kicad_sch".into(), at: Point { x: Nm::ZERO, y: Nm::ZERO }, size: (mm(10.0), mm(10.0)), pins: vec![], page: "7".into() });
        let mut sub = eda_model::ir::SchematicSection::default();
        sub.symbols.push(r2);
        design.sheet_contents = Some([("sub.kicad_sch".to_string(), sub)].into_iter().collect());
        save(&dir, &design).unwrap();

        let call = |v: Value| crate::sch_api::find(&dir, v.to_string().as_bytes());
        let one = call(json!({ "search": { "find": "10k" } }));
        let keys: Vec<&str> = one["matches"].as_array().unwrap().iter().map(|m| m["key"].as_str().unwrap()).collect();
        // the symbol's Reference field matches when the symbol does (`SCH_FIELD::Matches`)
        assert_eq!(keys, vec!["field:R1:Reference", "field:R1:Value"], "the sheet in view only");

        let all = call(json!({ "search": { "find": "10k" }, "all_sheets": true }));
        let hits = all["matches"].as_array().unwrap();
        assert_eq!(hits.iter().map(|m| m["key"].as_str().unwrap()).collect::<Vec<_>>(), vec!["field:R1:Reference", "field:R1:Value", "field:R2:Reference", "field:R2:Value"]);
        assert_eq!(hits[3]["sheet"], json!(["s1"]));
        assert_eq!((hits[0]["sheet_rank"].clone(), hits[3]["sheet_rank"].clone(), hits[3]["page"].clone(), hits[3]["sheet_name"].clone()), (json!(0), json!(1), json!("7"), json!("Sub")));
        assert_eq!(hits[3]["uid"], json!("s1#field:R2:Value"));
        assert_eq!(all["current_rank"], json!(0));
        assert_eq!(call(json!({ "search": { "find": "10k" }, "all_sheets": true, "sheet": "s1" }))["current_rank"], json!(1), "a Find with no cursor starts on the sheet in view");

        // every sheet's ERC markers, each found on its own sheet; a marker that names no sheet is of the sheet in view (UI-LEFT-3 S3-34)
        let markers = json!([
            { "key": "erc:0", "text": "Pin not connected", "at": [1000, 2000], "sheet": "" },
            { "key": "erc:1", "text": "Pin not connected", "at": [3000, 4000], "sheet": "s1" },
            { "key": "erc:2", "text": "Pin not connected", "at": [5000, 6000] },
        ]);
        let found = call(json!({ "search": { "find": "not connected" }, "all_sheets": true, "markers": markers, "sheet": "s1" }));
        let sheet_of = |key: &str| found["matches"].as_array().unwrap().iter().find(|m| m["key"].as_str().is_some_and(|k| k.contains(key))).map(|m| m["sheet"].clone());
        assert_eq!((sheet_of("erc:0"), sheet_of("erc:1"), sheet_of("erc:2")), (Some(json!([])), Some(json!(["s1"])), Some(json!(["s1"]))), "{found}");
        let here = call(json!({ "search": { "find": "not connected" }, "markers": markers }));
        let keys: Vec<&str> = here["matches"].as_array().unwrap().iter().map(|m| m["id"].as_str().unwrap()).collect();
        assert_eq!(keys, vec!["erc:0", "erc:2"], "the sheet in view's alone: the root's and the one naming none, not the sub-sheet's");

        // a search restricted to the selection stays on the sheet in view
        let selected = call(json!({ "search": { "find": "10k" }, "all_sheets": true, "scope": ["R1"] }));
        assert_eq!(selected["matches"].as_array().unwrap().len(), 2, "R1's Reference and Value");

        // Replace All over the sheets, and one Undo puts both back
        step(&dir, Cmd::ReplaceText { search: eda_ops::search::SearchData { find: "10k".into(), replace: "22k".into(), ..Default::default() }, items: None, all_sheets: true }, false, "test").unwrap();
        let (_, design, _) = load(&dir).unwrap();
        assert_eq!(design.schematic.as_ref().unwrap().symbols[0].value, "22k");
        assert_eq!(design.sheet_contents.as_ref().unwrap()["sub.kicad_sch"].symbols[0].value, "22k");
        undo(&dir, "test", Some(Domain::Schematic)).unwrap();
        let (_, design, _) = load(&dir).unwrap();
        assert_eq!((design.schematic.as_ref().unwrap().symbols[0].value.as_str(), design.sheet_contents.as_ref().unwrap()["sub.kicad_sch"].symbols[0].value.as_str()), ("10k", "10k"));
    }

    /// `dialog_annotate.cpp`'s "Order Options": Y-then-X is the default
    /// (top to bottom, left to right as the tiebreak) -- same numbering
    /// this project always did before `AnnotateOrder` existed, confirmed
    /// with two points chosen so the two orders actually disagree (A is
    /// left-of and below B: Y-then-X puts B first, X-then-Y puts A
    /// first).
    #[test]
    fn annotate_order_default_is_y_then_x_and_x_then_y_is_the_opposite_here() {
        let dir = scratch("sch_annotate_order");
        setup_schematic(&dir);
        let (_, mut design, _) = load(&dir).unwrap();
        {
            let sch = design.schematic.as_mut().unwrap();
            // Neither point may collide with setup_schematic's own R1
            // (10_000,10_000)/R2 (20_000,10_000) -- `.find(|s| s.at == ...)`
            // below would silently match the wrong symbol otherwise.
            sch.symbols.push(eda_model::ir::SymbolInstance { id: "C?".into(), at: Point { x: mm(5.0), y: mm(50.0) }, rot: 0, mirrored: false, mirror_y: false, lib_id: "TEST:R".into(), unit: 1, value: String::new(), footprint: String::new(), datasheet: String::new(), dnp: false, exclude_from_bom: false, exclude_from_board: false, exclude_from_sim: false, no_footprint: false }); // "A": further left, further down
            sch.symbols.push(eda_model::ir::SymbolInstance { id: "C?".into(), at: Point { x: mm(60.0), y: mm(40.0) }, rot: 0, mirrored: false, mirror_y: false, lib_id: "TEST:R".into(), unit: 1, value: String::new(), footprint: String::new(), datasheet: String::new(), dnp: false, exclude_from_bom: false, exclude_from_board: false, exclude_from_sim: false, no_footprint: false }); // "B": further right, further up
        }
        save(&dir, &design).unwrap();

        step(&dir, Cmd::Annotate { reset_existing: false, order: eda_ops::AnnotateOrder::YThenX, ids: None, options: Default::default() }, false, "test").unwrap();
        let (_, design, _) = load(&dir).unwrap();
        let sch = design.schematic.as_ref().unwrap();
        let a = sch.symbols.iter().find(|s| s.at == Point { x: mm(5.0), y: mm(50.0) }).unwrap();
        let b = sch.symbols.iter().find(|s| s.at == Point { x: mm(60.0), y: mm(40.0) }).unwrap();
        assert_eq!(b.id, "C1", "Y-then-X: B (lower Y) is numbered first");
        assert_eq!(a.id, "C2");

        // Reset and redo with X-then-Y -- the order must flip.
        step(&dir, Cmd::Annotate { reset_existing: true, order: eda_ops::AnnotateOrder::XThenY, ids: None, options: Default::default() }, false, "test").unwrap();
        let (_, design, _) = load(&dir).unwrap();
        let sch = design.schematic.as_ref().unwrap();
        let a = sch.symbols.iter().find(|s| s.at == Point { x: mm(5.0), y: mm(50.0) }).unwrap();
        let b = sch.symbols.iter().find(|s| s.at == Point { x: mm(60.0), y: mm(40.0) }).unwrap();
        assert_eq!(a.id, "C1", "X-then-Y: A (lower X) is numbered first -- the opposite of the Y-then-X result above");
        assert_eq!(b.id, "C2");
    }

    /// A symbol placed with `AddSymbol` has no part in the intent file, and `load` rebuilds the model from that file: it has to give the symbol its
    /// part back, or everything that exports the schematic for kicad-cli (ERC, BOM, netlist, plots) refuses the board ("symbol id has no matching part").
    #[test]
    fn load_gives_a_placed_symbol_its_part_back() {
        let dir = scratch("sch_placed_symbol_part");
        setup_schematic(&dir);
        assert!(load(&dir).unwrap().2.part("R3").is_none(), "the intent has no R3");
        step(&dir, Cmd::AddSymbol { annotate: None, id: "R3".into(), lib_id: "TEST:R".into(), at: Point { x: mm(30.0), y: mm(10.0) }, rot_millideg: 0, value: "10k".into(), footprint: String::new(), unit: 1 }, false, "test").unwrap();
        let (_, design, model) = load(&dir).unwrap();
        let part = model.part("R3").expect("the placed symbol has a part again after a fresh load");
        assert_eq!((part.symbol.as_deref(), part.value.as_deref(), part.pins.len()), (Some("TEST:R"), Some("10k"), 1));
        assert_eq!(model.parts.iter().filter(|p| p.reference == "R3").count(), 1);
        // the schematic the engine exports now has a part for every symbol
        assert!(design.schematic.as_ref().unwrap().symbols.iter().all(|s| model.part(&s.id).is_some()));
    }

    /// The installed libraries in the Symbol Chooser: placing `Amplifier_Operational:LM358` keeps its definition with the schematic
    /// (`Cmd::EmbedLibSymbol`, in the same command as the `AddSymbol`), the model draws it with its 8 pins, the part has the library's Value
    /// and default Footprint, and one undo takes the instance AND the definition back (redo brings both). Needs KiCad.app's libraries.
    #[test]
    fn placing_an_installed_symbol_keeps_its_definition_and_undo_takes_it_back() {
        if eda_kicad::find_symbol_library_file(&eda_kicad::default_symbol_library_root(), "Amplifier_Operational").is_none() {
            eprintln!("no KiCad symbol libraries installed; skipping");
            return;
        }
        let dir = scratch("sch_installed_symbol");
        setup_mcu30_flat(&dir);
        let before = load(&dir).unwrap().1;
        assert!(before.symbol_library.is_none());
        let place = |id: &str, x: Nm| Cmd::AddSymbol { annotate: None, id: id.into(), lib_id: "Amplifier_Operational:LM358".into(), at: Point { x, y: mm(20.0) }, rot_millideg: 0, value: String::new(), footprint: String::new(), unit: 1 };

        step(&dir, place("U90", mm(200.0)), false, "test").unwrap();
        let (_, design, model) = load(&dir).unwrap();
        let kept = design.symbol_library.as_ref().and_then(|l| l.by_lib_id("Amplifier_Operational:LM358")).expect("the definition is kept with the schematic");
        assert!(kept.published, "published: the model resolves the instance from it");
        assert_eq!((kept.unit_count, kept.pins.len(), kept.keywords.as_str()), (3, 8, "dual opamp"), "units and the library's own fields come from the definition");
        let lib = model.symbol_of("Amplifier_Operational:LM358").expect("the model draws it");
        assert_eq!((lib.pins.len(), lib.unit_count), (8, 3));
        let part = model.part("U90").expect("the placed symbol has a part");
        // The library's LM358 has no default footprint (it has `ki_fp_filters` for the Footprint Chooser instead); its datasheet and value come across.
        assert_eq!((part.value.as_deref(), part.footprint.as_deref(), part.pins.len()), (Some("LM358"), None, 8), "a new instance starts with its library symbol's Value");
        assert!(part.datasheet.as_deref().is_some_and(|d| d.contains("lm2904")), "and its Datasheet: {:?}", part.datasheet);
        // A symbol with a default footprint brings it: the part names it, and it resolves from the footprint library so the PCB can place the part.
        if eda_kicad::find_symbol_library_file(&eda_kicad::default_symbol_library_root(), "Regulator_Linear").is_some() && eda_kicad::default_footprint_library_root().join("Package_TO_SOT_SMD.pretty").is_dir() {
            step(&dir, Cmd::AddSymbol { annotate: None, id: "U95".into(), lib_id: "Regulator_Linear:AMS1117-3.3".into(), at: Point { x: mm(240.0), y: mm(20.0) }, rot_millideg: 0, value: String::new(), footprint: String::new(), unit: 1 }, false, "test").unwrap();
            let (_, _, model) = load(&dir).unwrap();
            let reg = model.part("U95").unwrap();
            assert_eq!((reg.value.as_deref(), reg.footprint.as_deref(), reg.pins.len()), (Some("AMS1117-3.3"), Some("Package_TO_SOT_SMD:SOT-223-3_TabPin2"), 3));
            assert!(model.footprint_of(reg).is_some_and(|f| f.pads.len() >= 3), "the default footprint resolves");
            undo(&dir, "test", Some(Domain::Schematic)).unwrap();
            assert!(load(&dir).unwrap().2.part("U95").is_none());
        }
        // what the studio draws: the library symbol with its pins
        let sheet = crate::studio::schematic_json_of(&design, &model, "");
        assert_eq!(sheet["lib_symbols"]["Amplifier_Operational:LM358"]["pins"].as_array().map(|p| p.len()), Some(8), "{}", sheet["lib_symbols"]);

        // a second one needs no second copy
        step(&dir, place("U91", mm(220.0)), false, "test").unwrap();
        let (_, design, _) = load(&dir).unwrap();
        assert_eq!(design.symbol_library.as_ref().unwrap().symbols.iter().filter(|s| s.lib_id == "Amplifier_Operational:LM358").count(), 1);
        assert!(design.schematic.as_ref().unwrap().symbols.iter().any(|s| s.id == "U91"));

        // undo: the second instance goes, the definition stays for the first
        undo(&dir, "test", Some(Domain::Schematic)).unwrap();
        let (_, design, _) = load(&dir).unwrap();
        assert!(!design.schematic.as_ref().unwrap().symbols.iter().any(|s| s.id == "U91"));
        assert!(design.schematic.as_ref().unwrap().symbols.iter().any(|s| s.id == "U90"));
        assert!(design.symbol_library.as_ref().is_some_and(|l| l.by_lib_id("Amplifier_Operational:LM358").is_some()), "U90 still draws from it");
        // undo again: the first goes with its definition
        undo(&dir, "test", Some(Domain::Schematic)).unwrap();
        let (_, design, model) = load(&dir).unwrap();
        assert!(!design.schematic.as_ref().unwrap().symbols.iter().any(|s| s.id == "U90"));
        assert!(design.symbol_library.is_none(), "one undo step takes the instance and its kept definition back: {:?}", design.symbol_library.as_ref().map(|l| l.symbols.iter().map(|s| s.lib_id.clone()).collect::<Vec<_>>()));
        assert!(model.part("U90").is_none());
        // redo puts both back
        redo(&dir, "test", Some(Domain::Schematic)).unwrap();
        let (_, design, model) = load(&dir).unwrap();
        assert!(design.schematic.as_ref().unwrap().symbols.iter().any(|s| s.id == "U90"));
        assert!(design.symbol_library.as_ref().is_some_and(|l| l.by_lib_id("Amplifier_Operational:LM358").is_some_and(|s| s.published)));
        assert_eq!(model.symbol_of("Amplifier_Operational:LM358").map(|s| s.pins.len()), Some(8));
    }

    /// The same placement judged by kicad-cli (slow tier): the symbol's definition is in the exported schematic's `lib_symbols`, so ERC raises
    /// nothing about the library, the footprint link, the annotation or the geometry of the new part -- only what a part with nothing wired to it
    /// always raises (unconnected pins, units not placed).
    #[test]
    fn a_placed_installed_symbol_passes_kicad_clis_erc_without_library_findings() {
        if std::env::var_os("EDA_SLOW_TESTS").is_none() {
            eprintln!("skipped: slow test; set EDA_SLOW_TESTS=1 to run it");
            return;
        }
        if eda_kicad_engine::find_cli().is_none() || eda_kicad::find_symbol_library_file(&eda_kicad::default_symbol_library_root(), "Amplifier_Operational").is_none() {
            eprintln!("no kicad-cli or no KiCad symbol libraries; skipping");
            return;
        }
        let dir = scratch("sch_installed_symbol_erc");
        setup_mcu30_flat(&dir);
        let counts = |dir: &Path| -> std::collections::BTreeMap<String, u64> {
            let erc = crate::kicad_engine::erc(dir).expect("kicad-cli runs ERC");
            erc["counts"].as_object().map(|m| m.iter().map(|(k, v)| (k.clone(), v.as_u64().unwrap_or(0))).collect()).unwrap_or_default()
        };
        let base = counts(&dir);
        // On the schematic grid (50 mil, as the studio snaps a click): a pin off it is `endpoint_off_grid`, and rightly.
        step(&dir, Cmd::AddSymbol { annotate: None, id: "U90".into(), lib_id: "Amplifier_Operational:LM358".into(), at: Point { x: mm(1.27) * 157, y: mm(1.27) * 16 }, rot_millideg: 0, value: String::new(), footprint: String::new(), unit: 1 }, false, "test").unwrap();
        let after = counts(&dir);
        let grew = |kind: &str| after.get(kind).copied().unwrap_or(0).saturating_sub(base.get(kind).copied().unwrap_or(0));
        for kind in ["lib_symbol_issues", "lib_symbol_mismatch", "footprint_link_issues", "unannotated", "endpoint_off_grid", "duplicate_reference", "unresolved_variable", "different_unit_footprint", "different_unit_net", "pin_to_pin", "bus_to_net_conflict"] {
            assert_eq!(grew(kind), 0, "placing the symbol added {kind} findings: before {base:?}, after {after:?}");
        }
        // what an unwired part raises: its 8 pins, nothing else new
        let new: Vec<(&String, u64)> = after.iter().map(|(k, v)| (k, v.saturating_sub(base.get(k).copied().unwrap_or(0)))).filter(|(_, n)| *n > 0).collect();
        for (kind, n) in &new {
            assert!(["pin_not_connected", "power_pin_not_driven", "missing_unit", "pin_not_driven", "missing_input_pin", "missing_power_pin"].contains(&kind.as_str()), "unexpected new ERC finding {kind} x{n}: before {base:?}, after {after:?}");
        }
        eprintln!("ERC after placing LM358: new findings {new:?}");
    }

    /// Place Footprint: a footprint of the installed libraries (a mounting hole) becomes a part of its own on the board, with its pads; the
    /// derived `.kicad_pcb` has it, and one undo takes it away. Needs KiCad.app's libraries.
    #[test]
    fn placing_an_installed_footprint_makes_a_board_part_that_undo_removes() {
        let name = "MountingHole:MountingHole_3.2mm_M3";
        if eda_kicad::find_footprint_file(&eda_kicad::default_footprint_library_root(), name).is_none() {
            eprintln!("no KiCad footprint libraries installed; skipping");
            return;
        }
        let dir = scratch("pcb_installed_footprint");
        setup_mcu30_flat(&dir);
        let place = |x: Nm| Cmd::PlaceFootprint { footprint: name.into(), at: Point { x, y: mm(30.0) }, reference: String::new(), value: String::new(), definition: None };
        step(&dir, place(mm(40.0)), false, "test").unwrap();
        step(&dir, place(mm(60.0)), false, "test").unwrap();
        let (_, design, model) = load(&dir).unwrap();
        let parts: Vec<&str> = design.drawings.as_ref().unwrap().board_parts.iter().map(|p| p.reference.as_str()).collect();
        assert_eq!(parts, ["H1", "H2"]);
        let hole = model.part("H1").expect("the model has the placed footprint as a part");
        let fp = model.footprint_of(hole).expect("with its pads");
        assert_eq!(fp.pads.len(), 1, "a mounting hole is one pad");
        assert_eq!(fp.pads[0].kind, PadKind::NonPlatedHole);
        let pose = design.placement.as_ref().unwrap().footprints.iter().find(|f| f.id == "H2").unwrap();
        assert_eq!((pose.at, pose.rot, pose.side), (Point { x: mm(60.0), y: mm(30.0) }, 0, Side::Top));
        let pcb = kicad_pcb_text_of(&dir);
        assert!(pcb.contains("MountingHole_3.2mm_M3") && pcb.contains("\"H1\"") && pcb.contains("\"H2\""), "the derived board has both holes");

        undo(&dir, "test", Some(Domain::Pcb)).unwrap();
        let (_, design, model) = load(&dir).unwrap();
        assert_eq!(design.drawings.as_ref().unwrap().board_parts.iter().map(|p| p.reference.as_str()).collect::<Vec<_>>(), ["H1"]);
        assert!(model.part("H2").is_none());
        // a name no library has is refused with a reason, and changes nothing
        let e = step(&dir, Cmd::PlaceFootprint { footprint: "MountingHole:NoSuchHole".into(), at: Point { x: Nm::ZERO, y: Nm::ZERO }, reference: String::new(), value: String::new(), definition: None }, false, "test").unwrap_err();
        assert_eq!(e[0].check, "ops_unknown_footprint");
    }

    /// The same hole judged by kicad-cli (slow tier): placed inside a 20 mm board with two parts, it adds no violation of any kind -- no hole
    /// clearance, no courtyard overlap, no copper to the edge -- so the pads the library gave it reach the derived `.kicad_pcb` as KiCad reads them.
    #[test]
    fn a_placed_installed_footprint_passes_kicad_clis_drc() {
        let name = "MountingHole:MountingHole_3.2mm_M3";
        if std::env::var_os("EDA_SLOW_TESTS").is_none() {
            eprintln!("skipped: slow test; set EDA_SLOW_TESTS=1 to run it");
            return;
        }
        if eda_kicad_engine::find_cli().is_none() || eda_kicad::find_footprint_file(&eda_kicad::default_footprint_library_root(), name).is_none() {
            eprintln!("no kicad-cli or no KiCad footprint libraries; skipping");
            return;
        }
        let dir = scratch("pcb_installed_footprint_drc");
        setup(&dir);
        let base = drc_counts(&dir);
        step(&dir, Cmd::PlaceFootprint { footprint: name.into(), at: Point { x: mm(10.0), y: mm(14.0) }, reference: String::new(), value: String::new(), definition: None }, false, "test").unwrap();
        let after = drc_counts(&dir);
        let new: Vec<(&String, u64)> = after.iter().map(|(k, v)| (k, v.saturating_sub(base.get(k).copied().unwrap_or(0)))).filter(|(_, n)| *n > 0).collect();
        assert!(new.is_empty(), "placing the hole added DRC findings {new:?}: before {base:?}, after {after:?}");
    }

    /// Library tables reach kicad-cli (slow tier): a symbol of a library only the board's own `sym-lib-table` names passes ERC's library check
    /// (`lib_symbol_issues` is switched on here; the derived project ignores it otherwise), and the same board without the table does not -- so the
    /// derived project carries the table, and `${KIPRJMOD}` in it names the board's folder and not the derived project's own.
    #[test]
    fn kicad_cli_erc_resolves_a_symbol_of_a_project_table_library() {
        if std::env::var_os("EDA_SLOW_TESTS").is_none() {
            eprintln!("skipped: slow test; set EDA_SLOW_TESTS=1 to run it");
            return;
        }
        let Some(device) = eda_kicad::find_symbol_library_file(&eda_kicad::default_symbol_library_root(), "Device").filter(|_| eda_kicad_engine::find_cli().is_some()) else {
            eprintln!("no kicad-cli or no KiCad symbol libraries; skipping");
            return;
        };
        let dir = scratch("tables_erc");
        setup_schematic(&dir);
        // MyParts: one symbol, KiCad's Device:R under another library's name
        let text = eda_kicad::read_symbol_library_text(&device).unwrap();
        let summaries = eda_kicad::scan_symbols(&text);
        let r = summaries.iter().find(|s| s.name == "R").expect("Device has R");
        std::fs::create_dir_all(dir.join("libs")).unwrap();
        std::fs::write(dir.join("libs").join("MyParts.kicad_sym"), format!("(kicad_symbol_lib (version 20251024) (generator \"eda\")\n{}\n)\n", eda_kicad::symbol_text(&text, r))).unwrap();
        let added = crate::library_tables::add_library(&dir, br#"{"kind":"symbol","path":"${KIPRJMOD}/libs/MyParts.kicad_sym","descr":"mine"}"#);
        assert_eq!(added["ok"], true, "{added}");
        step(&dir, Cmd::SetErcSeverities { severities: [("lib_symbol_issues".to_string(), "warning".to_string())].into() }, false, "test").unwrap();
        step(&dir, Cmd::AddSymbol { annotate: None, id: "U90".into(), lib_id: "MyParts:R".into(), at: Point { x: mm(63.5), y: mm(25.4) }, rot_millideg: 0, value: String::new(), footprint: String::new(), unit: 1 }, false, "test").unwrap();
        let (_, design, _) = load(&dir).unwrap();
        assert!(design.symbol_library.as_ref().is_some_and(|l| l.by_lib_id("MyParts:R").is_some()), "the placed symbol kept its definition with the schematic");

        let library_findings = |dir: &Path| -> Vec<String> {
            let erc = crate::kicad_engine::erc(dir).expect("kicad-cli runs ERC");
            erc["violations"].as_array().unwrap().iter().map(|v| v.to_string()).filter(|v| v.contains("lib_symbol_issues")).collect()
        };
        assert!(dir.join(".kicad").join("sym-lib-table").is_file() || { library_findings(&dir); dir.join(".kicad").join("sym-lib-table").is_file() }, "the derived project carries the table");
        let with_table = library_findings(&dir);
        assert!(!with_table.iter().any(|f| f.contains("MyParts")), "kicad-cli finds MyParts in the project's table: {with_table:?}");
        std::fs::remove_file(dir.join("sym-lib-table")).unwrap();
        let without = library_findings(&dir);
        assert!(without.iter().any(|f| f.contains("MyParts")), "without the table kicad-cli does not know the library: {without:?}");
        assert!(!dir.join(".kicad").join("sym-lib-table").exists(), "and the derived project has none either");
    }

    /// The footprint half (slow tier): a footprint of a library only the board's `fp-lib-table` names passes DRC's `lib_footprint_issues` check (switched
    /// on here), a path variable of the board's own is what the table's path is written with, and without the table kicad-cli reports the library.
    #[test]
    fn kicad_cli_drc_resolves_a_footprint_of_a_project_table_library() {
        if std::env::var_os("EDA_SLOW_TESTS").is_none() {
            eprintln!("skipped: slow test; set EDA_SLOW_TESTS=1 to run it");
            return;
        }
        let source = eda_kicad::default_footprint_library_root().join("Resistor_SMD.pretty").join("R_0603_1608Metric.kicad_mod");
        if eda_kicad_engine::find_cli().is_none() || !source.is_file() {
            eprintln!("no kicad-cli or no KiCad footprint libraries; skipping");
            return;
        }
        let dir = scratch("tables_drc");
        setup(&dir);
        // the library is in a folder of its own, reached through a variable the board defines
        let shared = dir.join("shared_libs");
        std::fs::create_dir_all(shared.join("MyFoot.pretty")).unwrap();
        std::fs::copy(&source, shared.join("MyFoot.pretty").join("R_0603_1608Metric.kicad_mod")).unwrap();
        let vars = crate::library_tables::set_variables(&dir, br#"{"variables":[{"name":"TEAM_LIBS","value":"${KIPRJMOD}/shared_libs"}]}"#);
        assert_eq!(vars["ok"], true, "{vars}");
        let table = br#"{"kind":"footprint","rows":[{"nickname":"MyFoot","uri":"${TEAM_LIBS}/MyFoot.pretty","type":"KiCad","options":"","descr":"","enabled":true,"visible":true}]}"#;
        let set = crate::library_tables::set_table(&dir, table);
        assert_eq!(set["ok"], true, "{set}");
        step(&dir, Cmd::SetRuleSeverities { severities: [("lib_footprint_issues".to_string(), "warning".to_string())].into() }, false, "test").unwrap();
        step(&dir, Cmd::PlaceFootprint { footprint: "MyFoot:R_0603_1608Metric".into(), at: Point { x: mm(10.0), y: mm(14.0) }, reference: String::new(), value: String::new(), definition: None }, false, "test").unwrap();
        let (_, _, model) = load(&dir).unwrap();
        assert!(model.part("R1").is_some_and(|p| model.footprint_of(p).is_some_and(|f| f.pads.len() == 2)), "placed from the table library as R1, with its two pads");

        let library_findings = |dir: &Path| -> Vec<String> {
            let drc = crate::kicad_engine::drc_with(dir, false, false).expect("kicad-cli runs DRC");
            drc["violations"].as_array().unwrap().iter().map(|v| v.to_string()).filter(|v| v.contains("lib_footprint_issues")).collect()
        };
        let with_table = library_findings(&dir);
        assert!(!with_table.iter().any(|f| f.contains("MyFoot")), "kicad-cli finds MyFoot through the board's table and its variable: {with_table:?}");
        assert!(dir.join(".kicad").join("fp-lib-table").is_file());
        let pro: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.join(".kicad").join("board.kicad_pro")).unwrap()).unwrap();
        assert_eq!(pro["text_variables"]["TEAM_LIBS"], format!("{}/shared_libs", dir.display()), "the board's variable is a text variable of the derived project, its ${{KIPRJMOD}} the real folder");
        std::fs::remove_file(dir.join("fp-lib-table")).unwrap();
        let without = library_findings(&dir);
        assert!(without.iter().any(|f| f.contains("MyFoot")), "without the table kicad-cli does not know the library: {without:?}");
    }

    /// 3D models through a table library's path (slow tier): a footprint of the board's own library whose model is addressed with one of the board's path variables
    /// (`${TEAM}/R_0603.step`) gets its model in the 3D export, and loses it when the variable is not defined -- the export is told the board's variables.
    #[test]
    fn the_3d_export_finds_a_models_of_a_table_library_through_the_boards_variable() {
        if std::env::var_os("EDA_SLOW_TESTS").is_none() {
            eprintln!("skipped: slow test; set EDA_SLOW_TESTS=1 to run it");
            return;
        }
        let share = eda_kicad::default_footprint_library_root();
        let footprint = share.join("Resistor_SMD.pretty").join("R_0603_1608Metric.kicad_mod");
        let step = share.parent().map(|p| p.join("3dmodels").join("Resistor_SMD.3dshapes").join("R_0603_1608Metric.step"));
        let Some(step) = step.filter(|s| s.is_file() && footprint.is_file() && eda_kicad_engine::find_cli().is_some()) else {
            eprintln!("no kicad-cli or no KiCad footprint and 3D model libraries; skipping");
            return;
        };
        let dir = scratch("tables_glb");
        setup(&dir);
        std::fs::create_dir_all(dir.join("libs").join("Res.pretty")).unwrap();
        std::fs::create_dir_all(dir.join("models")).unwrap();
        std::fs::copy(&step, dir.join("models").join("R_0603_1608Metric.step")).unwrap();
        let text = std::fs::read_to_string(&footprint).unwrap().replace("${KICAD10_3DMODEL_DIR}/Resistor_SMD.3dshapes/R_0603_1608Metric.step", "${TEAM}/R_0603_1608Metric.step");
        assert!(text.contains("${TEAM}/R_0603_1608Metric.step"), "the footprint names its model through the variable");
        std::fs::write(dir.join("libs").join("Res.pretty").join("R_0603_1608Metric.kicad_mod"), text).unwrap();
        assert_eq!(crate::library_tables::add_library(&dir, br#"{"kind":"footprint","path":"${KIPRJMOD}/libs/Res.pretty"}"#)["ok"], true);
        step_ok(&dir, Cmd::PlaceFootprint { footprint: "Res:R_0603_1608Metric".into(), at: Point { x: mm(10.0), y: mm(14.0) }, reference: String::new(), value: String::new(), definition: None });

        let meshes = |glb: &[u8]| -> usize {
            let json_len = u32::from_le_bytes(glb[12..16].try_into().unwrap()) as usize;
            let json: serde_json::Value = serde_json::from_slice(&glb[20..20 + json_len]).unwrap();
            json["meshes"].as_array().map_or(0, Vec::len)
        };
        let set_team = |on: bool| {
            let body = if on { br#"{"variables":[{"name":"TEAM","value":"${KIPRJMOD}/models"}]}"#.to_vec() } else { br#"{"variables":[]}"#.to_vec() };
            assert_eq!(crate::library_tables::set_variables(&dir, &body)["ok"], true);
        };
        set_team(true);
        let with = crate::studio::build_glb(&dir).expect("kicad-cli exports the board");
        set_team(false);
        let without = crate::studio::build_glb(&dir).expect("kicad-cli exports the board");
        assert!(meshes(&with) > meshes(&without), "the resistor's model is in the export when the board defines the variable: {} meshes with it, {} without", meshes(&with), meshes(&without));
    }

    /// `step` for a command that must pass, with the failure told.
    fn step_ok(dir: &Path, cmd: Cmd) {
        step(dir, cmd, false, "test").unwrap_or_else(|e| panic!("{e:?}"));
    }

    fn kicad_pcb_text_of(dir: &Path) -> String {
        let (_, design, model) = load(dir).unwrap();
        eda_kicad::export_kicad_pcb(&design, &model, &eda_kicad::ExportMeta { date: "2026-10-08", title: "t" }).unwrap()
    }

    /// `dialog_annotate.cpp`'s "Selection" scope: only the named symbols
    /// are reset/renumbered, everything else on the sheet is left alone
    /// even if `reset_existing` is set.
    #[test]
    fn annotate_with_an_explicit_id_list_only_touches_those_symbols() {
        let dir = scratch("sch_annotate_selection");
        setup_schematic(&dir);
        step(&dir, Cmd::AddSymbol { annotate: None, id: "R3".into(), lib_id: "TEST:R".into(), at: Point { x: mm(30.0), y: mm(10.0) }, rot_millideg: 0, value: String::new(), footprint: String::new(), unit: 1 }, false, "test").unwrap();
        step(&dir, Cmd::AddSymbol { annotate: None, id: "R4".into(), lib_id: "TEST:R".into(), at: Point { x: mm(40.0), y: mm(10.0) }, rot_millideg: 0, value: String::new(), footprint: String::new(), unit: 1 }, false, "test").unwrap();

        step(&dir, Cmd::Annotate { reset_existing: true, order: eda_ops::AnnotateOrder::default(), ids: Some(vec!["R3".into()]), options: Default::default() }, false, "test").unwrap();

        let (_, design, _) = load(&dir).unwrap();
        let sch = design.schematic.as_ref().unwrap();
        assert!(sch.symbols.iter().any(|s| s.id == "R1") && sch.symbols.iter().any(|s| s.id == "R2"), "R1/R2 were never in scope -- must be untouched");
        assert!(sch.symbols.iter().any(|s| s.id == "R4"), "R4 was never in scope either, even though it's the same prefix as the one being reset");
        // R3 was in scope: reset to "R?", then renumbered to the first free
        // "R" number (`FindFirstUnusedReference`): R1, R2 and R4 are held by
        // the symbols out of scope, so the gap is R3 again.
        assert_eq!(sch.symbols.iter().find(|s| s.at == Point { x: mm(30.0), y: mm(10.0) }).unwrap().id, "R3");
        assert!(!sch.symbols.iter().any(|s| s.id.ends_with('?')), "nothing should be left unannotated after the pass");
    }

    /// GAPS.md #15: "pressing Ctrl+Z while viewing the Schematic tab
    /// silently undoes the last PCB edit instead of being a no-op." Proves
    /// the fix -- `board::undo`/`redo`'s `Domain` scope -- the long way:
    /// one real edit of each kind, then check every combination of which
    /// scope's undo/redo touches which edit.
    #[test]
    fn undo_redo_are_scoped_to_the_tab_that_asked() {
        let dir = scratch("domain_scoped_undo");
        setup_both(&dir);

        step(&dir, Cmd::MoveTo { part: "R1".into(), x: mm(11.0), y: mm(10.0) }, false, "test").unwrap();
        step(&dir, Cmd::MoveSymbol { id: "R2".into(), x: mm(25.0), y: mm(10.0), unit: None }, false, "test").unwrap();

        let pcb_at = |d: &eda_model::ir::Design| d.placement.as_ref().unwrap().footprints[0].at;
        let sch_at = |d: &eda_model::ir::Design| d.schematic.as_ref().unwrap().symbols.iter().find(|s| s.id == "R2").unwrap().at;

        let (_, design, _) = load(&dir).unwrap();
        assert_eq!(pcb_at(&design), Point { x: mm(11.0), y: mm(10.0) });
        assert_eq!(sch_at(&design), Point { x: mm(25.0), y: mm(10.0) });

        // The schematic edit is the most recent on the *shared* timeline --
        // before this fix, an unscoped undo (what every call site used)
        // would have reverted it correctly here, but there would be no way
        // to *also* reach the PCB edit without first undoing the
        // schematic one, and no way to undo "nothing more on this tab"
        // without silently reverting the other tab instead. Scoped: a
        // Schematic undo touches only the schematic symbol.
        undo(&dir, "test", Some(Domain::Schematic)).unwrap();
        let (_, design, _) = load(&dir).unwrap();
        assert_eq!(pcb_at(&design), Point { x: mm(11.0), y: mm(10.0) }, "a Schematic-tab undo must never touch the PCB tab's edit");
        assert_eq!(sch_at(&design), Point { x: mm(20.0), y: mm(10.0) }, "a Schematic-tab undo must revert the schematic move");

        // Nothing left to undo on the Schematic tab: a clean no-op/error,
        // *not* a silent fallback to the PCB tab's edit -- the literal bug
        // this gap describes.
        let err = undo(&dir, "test", Some(Domain::Schematic)).unwrap_err();
        assert_eq!(err[0].check, "board_no_undo");
        let (_, design, _) = load(&dir).unwrap();
        assert_eq!(pcb_at(&design), Point { x: mm(11.0), y: mm(10.0) }, "a failed Schematic undo must still never reach the PCB tab's edit");

        // The PCB tab's own undo/redo still works, scoped the same way.
        undo(&dir, "test", Some(Domain::Pcb)).unwrap();
        assert_eq!(pcb_at(&load(&dir).unwrap().1), Point { x: mm(10.0), y: mm(10.0) });
        redo(&dir, "test", Some(Domain::Pcb)).unwrap();
        assert_eq!(pcb_at(&load(&dir).unwrap().1), Point { x: mm(11.0), y: mm(10.0) });

        // And the Schematic tab's own redo brings its move back, still
        // without disturbing the PCB tab.
        redo(&dir, "test", Some(Domain::Schematic)).unwrap();
        let (_, design, _) = load(&dir).unwrap();
        assert_eq!(sch_at(&design), Point { x: mm(25.0), y: mm(10.0) });
        assert_eq!(pcb_at(&design), Point { x: mm(11.0), y: mm(10.0) });
    }

    /// Fewer copper layers with the items of the removed layers deleted (`set_stackup` with `delete_items_on_removed_layers`): KiCad clears the board editor's undo
    /// and redo lists after it (`PANEL_SETUP_LAYERS::TransferDataFromWindow`: `ClearUndoRedoList`), so no Undo brings the items back; the schematic's history
    /// stays. A stackup change that deletes nothing is one step like any other.
    #[test]
    fn deleting_the_items_of_removed_layers_clears_the_boards_undo_history() {
        let dir = scratch("stackup_clears_history");
        setup_both(&dir);
        step_ok(&dir, Cmd::SetStackup { settings: eda_model::rules::StackupSettings::new(4, mm(1.6)), delete_items_on_removed_layers: false });
        let text = Text { id: String::new(), content: "IN1".into(), at: Point { x: mm(3.0), y: mm(12.0) }, angle: 0, layer: "In1.Cu".into(), size_nm: mm(1.5), stroke_width: mm(0.3), justify: Default::default(), mirror: false };
        step_ok(&dir, Cmd::AddText { text });
        step_ok(&dir, Cmd::MoveSymbol { id: "R2".into(), x: mm(25.0), y: mm(10.0), unit: None });
        step_ok(&dir, Cmd::MoveTo { part: "R1".into(), x: mm(11.0), y: mm(10.0) });
        // an undone board step waits on the redo stack
        undo(&dir, "test", Some(Domain::Pcb)).unwrap();
        let texts = |dir: &Path| load(dir).unwrap().1.drawings.map_or(0, |d| d.texts.len());
        assert_eq!(texts(&dir), 1);

        let two = eda_model::rules::StackupSettings::new(2, mm(1.6));
        step_ok(&dir, Cmd::SetStackup { settings: two, delete_items_on_removed_layers: true });
        assert_eq!(texts(&dir), 0, "the text on In1.Cu is deleted");
        assert_eq!(undo(&dir, "test", Some(Domain::Pcb)).unwrap_err()[0].check, "board_no_undo", "no Undo brings the deleted items back");
        assert!(undo(&dir, "test", Some(Domain::Schematic)).is_ok(), "the schematic's step is still there");
        assert_eq!(texts(&dir), 0, "and undoing it leaves the board as it is");
        assert_eq!(redo(&dir, "test", Some(Domain::Pcb)).unwrap_err()[0].check, "board_no_redo");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---------------------------------------------------- footprint editor

    /// GAPS.md #8's `Domain::FootprintEditor` gets the exact same
    /// per-tab-undo treatment `undo_redo_are_scoped_to_the_tab_that_asked`
    /// already proves for Pcb/Schematic: a footprint-library edit and a
    /// PCB edit land in the same session, and each tab's undo must touch
    /// only its own.
    #[test]
    fn footprint_editor_undo_is_scoped_independently_of_pcb_and_schematic() {
        let dir = scratch("footprint_editor_domain_scoped_undo");
        setup(&dir);

        step(&dir, Cmd::OpenFootprintForEdit { name: "Test:FP".into() }, false, "test").unwrap();
        step(&dir, Cmd::MoveTo { part: "U1".into(), x: mm(6.0), y: mm(5.0) }, false, "test").unwrap();

        let pcb_at = |d: &eda_model::ir::Design| d.placement.as_ref().unwrap().footprints.iter().find(|f| f.id == "U1").unwrap().at;
        let lib_has_fp = |d: &eda_model::ir::Design| d.footprint_library.as_ref().is_some_and(|l| l.by_name("Test:FP").is_some());

        let (_, design, _) = load(&dir).unwrap();
        assert_eq!(pcb_at(&design), Point { x: mm(6.0), y: mm(5.0) });
        assert!(lib_has_fp(&design));

        // A Pcb-scoped undo must never touch the footprint library.
        undo(&dir, "test", Some(Domain::Pcb)).unwrap();
        let (_, design, _) = load(&dir).unwrap();
        assert_eq!(pcb_at(&design), Point { x: mm(5.0), y: mm(5.0) }, "the PCB move must revert");
        assert!(lib_has_fp(&design), "a Pcb-tab undo must never touch the Footprint Editor tab's edit");

        step(&dir, Cmd::MoveTo { part: "U1".into(), x: mm(6.0), y: mm(5.0) }, false, "test").unwrap();

        // A FootprintEditor-scoped undo must never touch the PCB tab.
        undo(&dir, "test", Some(Domain::FootprintEditor)).unwrap();
        let (_, design, _) = load(&dir).unwrap();
        assert!(!lib_has_fp(&design), "the OpenFootprintForEdit must revert");
        assert_eq!(pcb_at(&design), Point { x: mm(6.0), y: mm(5.0) }, "a FootprintEditor-tab undo must never touch the PCB tab's edit");

        // Nothing left to undo on this tab: a clean error, not a silent
        // fallback onto the PCB tab's stack -- the exact GAPS.md #15 bug
        // this scoping exists to prevent, now also for the third tab.
        let err = undo(&dir, "test", Some(Domain::FootprintEditor)).unwrap_err();
        assert_eq!(err[0].check, "board_no_undo");
    }

    /// `board::load`'s overlay (GAPS.md #8): a *published* library
    /// footprint reaches `ConstraintModel::footprints` (so a part naming
    /// it resolves to the edited pads); an unpublished one -- the ordinary
    /// state while still mid-edit -- must not, keeping "Update Footprint
    /// from Library" an explicit, observable step rather than automatic.
    #[test]
    fn loading_overlays_only_published_footprints_onto_the_model() {
        let dir = scratch("footprint_overlay");
        setup(&dir);
        step(&dir, Cmd::OpenFootprintForEdit { name: "2PAD".into() }, false, "test").unwrap();
        let pad = eda_model::ir::LibraryPad {
            id: String::new(),
            number: "3".into(),
            at: Point { x: Nm::ZERO, y: mm(2.0) },
            offset: Point { x: Nm::ZERO, y: Nm::ZERO },
            size: (mm(0.8), mm(0.8)),
            shape: eda_model::ir::LibraryPadShape::Rect,
            kind: PadKind::Smd,
            drill: None,
            drill_slot: None,
            rot: 0,
            roundrect_ratio: None,
            trapezoid_delta: None,
            chamfer_ratio: None,
            chamfer_corners: eda_model::ir::ChamferCorners::default(),
            custom: None,
            layers: vec!["F.Cu".into()],
            clearance_override: None,
            thermal_gap_override: None,
            thermal_spoke_width_override: None,
            zone_connection: None,
            thermal_spoke_angle_mdeg: None,
            stack: Default::default(),
            kicad: Default::default(),
        };
        step(&dir, Cmd::AddPad { footprint: "2PAD".into(), pad }, false, "test").unwrap();

        // Still unpublished: the board-wide model keeps resolving "2PAD" to
        // its original two-pad definition, exactly as before this editor
        // touched it -- a part's pads on the PCB tab must not shift while
        // someone is mid-edit in the Footprint Editor tab.
        let (_, _, model) = load(&dir).unwrap();
        assert_eq!(model.footprints.iter().find(|f| f.name == "2PAD").unwrap().pads.len(), 2, "unpublished edits must not reach the board's own model");

        step(&dir, Cmd::UpdateFootprintOnBoard { name: "2PAD".into() }, false, "test").unwrap();
        let (_, _, model) = load(&dir).unwrap();
        assert_eq!(model.footprints.iter().find(|f| f.name == "2PAD").unwrap().pads.len(), 3, "an explicit Update Footprint on Board must republish the edited definition");
    }

    // ------------------------------------------------------- symbol editor

    /// The Symbol Editor tab's `Domain::SymbolEditor` gets the exact same
    /// per-tab-undo treatment `undo_redo_are_scoped_to_the_tab_that_asked`/
    /// `footprint_editor_undo_is_scoped_independently_of_pcb_and_schematic`
    /// already prove for the other three tabs.
    #[test]
    fn symbol_editor_undo_is_scoped_independently_of_pcb_and_schematic() {
        let dir = scratch("symbol_editor_domain_scoped_undo");
        setup_both(&dir);

        step(&dir, Cmd::OpenSymbolForEdit { lib_id: "TEST:R".into() }, false, "test").unwrap();
        step(&dir, Cmd::MoveTo { part: "R1".into(), x: mm(11.0), y: mm(10.0) }, false, "test").unwrap();

        let pcb_at = |d: &eda_model::ir::Design| d.placement.as_ref().unwrap().footprints[0].at;
        let lib_has_sym = |d: &eda_model::ir::Design| d.symbol_library.as_ref().is_some_and(|l| l.by_lib_id("TEST:R").is_some());

        let (_, design, _) = load(&dir).unwrap();
        assert_eq!(pcb_at(&design), Point { x: mm(11.0), y: mm(10.0) });
        assert!(lib_has_sym(&design));

        // A Pcb-scoped undo must never touch the symbol library.
        undo(&dir, "test", Some(Domain::Pcb)).unwrap();
        let (_, design, _) = load(&dir).unwrap();
        assert_eq!(pcb_at(&design), Point { x: mm(10.0), y: mm(10.0) }, "the PCB move must revert");
        assert!(lib_has_sym(&design), "a Pcb-tab undo must never touch the Symbol Editor tab's edit");

        step(&dir, Cmd::MoveTo { part: "R1".into(), x: mm(11.0), y: mm(10.0) }, false, "test").unwrap();

        // A SymbolEditor-scoped undo must never touch the PCB tab.
        undo(&dir, "test", Some(Domain::SymbolEditor)).unwrap();
        let (_, design, _) = load(&dir).unwrap();
        assert!(!lib_has_sym(&design), "the OpenSymbolForEdit must revert");
        assert_eq!(pcb_at(&design), Point { x: mm(11.0), y: mm(10.0) }, "a SymbolEditor-tab undo must never touch the PCB tab's edit");

        // Nothing left to undo on this tab: a clean error, not a silent
        // fallback onto another tab's stack.
        let err = undo(&dir, "test", Some(Domain::SymbolEditor)).unwrap_err();
        assert_eq!(err[0].check, "board_no_undo");
    }

    /// Update Symbol(s) runs from the Schematic tab but flips `LibrarySymbol::published` in the symbol library: a Schematic-scope undo must
    /// bring the flag back (and redo restore it) without removing the edited symbol or touching the Symbol Editor's own history.
    #[test]
    fn update_symbols_from_the_schematic_is_undone_from_the_schematic_tab() {
        let dir = scratch("update_symbols_undo");
        setup_schematic(&dir);
        step(&dir, Cmd::OpenSymbolForEdit { lib_id: "TEST:R".into() }, false, "test").unwrap();
        let published = |d: &eda_model::ir::Design| d.symbol_library.as_ref().unwrap().by_lib_id("TEST:R").unwrap().published;
        assert!(!published(&load(&dir).unwrap().1), "an opened symbol starts unpublished");

        step(&dir, Cmd::sch(eda_ops::sch_edit::SchCmd::UpdateLibrarySymbols { lib_ids: vec!["TEST:R".into()] }), false, "test").unwrap();
        assert!(published(&load(&dir).unwrap().1));

        undo(&dir, "test", Some(Domain::Schematic)).unwrap();
        let (_, design, _) = load(&dir).unwrap();
        assert!(!published(&design), "a Schematic-tab undo brings the symbol back to unpublished");
        assert!(design.symbol_library.as_ref().unwrap().by_lib_id("TEST:R").is_some(), "...without removing the edited symbol");
        // The Symbol Editor's own step (the open) is still there to undo from its own tab.
        undo(&dir, "test", Some(Domain::SymbolEditor)).unwrap();
        assert!(load(&dir).unwrap().1.symbol_library.as_ref().is_none_or(|l| l.by_lib_id("TEST:R").is_none()));

        redo(&dir, "test", Some(Domain::SymbolEditor)).unwrap();
        redo(&dir, "test", Some(Domain::Schematic)).unwrap();
        assert!(published(&load(&dir).unwrap().1), "redo restores the update");
    }

    /// mcu30's flat schematic as the engine draws it, in a scratch board. The intent is read from `examples/` and never written.
    fn setup_mcu30_flat(dir: &Path) {
        let intent_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/mcu_board_30plus.yaml");
        let model: ConstraintModel = serde_yaml::from_str(&std::fs::read_to_string(&intent_path).unwrap()).unwrap();
        let mut design = eda_engine::derive_schematic(&model, &eda_engine::EngineOptions::new(1, "t")).unwrap();
        design.placement = Some(PlacementSection { outline: vec![], footprints: vec![], modules: vec![] });
        save(dir, &design).unwrap();
        let meta = Meta { intent: intent_path.display().to_string(), snap_nm: mm(0.1), spacing_nm: mm(0.3) };
        std::fs::write(meta_path(dir), serde_json::to_string_pretty(&meta).unwrap()).unwrap();
    }

    /// A net list in a form two of them can be compared in: nets by name, pins sorted.
    fn canonical(nets: &[Net]) -> Vec<(String, Vec<String>)> {
        let mut v: Vec<(String, Vec<String>)> = nets
            .iter()
            .map(|n| {
                let mut p = n.pins.clone();
                p.sort();
                (n.name.clone(), p)
            })
            .collect();
        v.sort();
        v
    }

    /// The nets that join two pins or more -- what a netlist is, apart from the names a lone pin is given.
    fn joined(nets: &[Net]) -> Vec<(String, Vec<String>)> {
        canonical(nets).into_iter().filter(|(_, p)| p.len() >= 2).collect()
    }

    /// [`joined`]'s pins alone: what a redrawing keeps when the names change with it (KiCad's names of what the new sheets draw: `/MCU (U1)/RESET`
    /// where the flat sheet had `/RESET`).
    fn pins_only(nets: &[(String, Vec<String>)]) -> Vec<Vec<String>> {
        let mut v: Vec<Vec<String>> = nets.iter().map(|(_, p)| p.clone()).collect();
        v.sort();
        v
    }

    /// The user's own board: mcu30 as it was before the drag that broke its nets (a copy of `work/mcu30`'s state, kept as a fixture; the board
    /// itself is never touched). The flat schematic is one an older engine drew -- its labels sit on the edge of the symbol box, not on the pin
    /// tips, so most pins read as loose -- over a routed PCB, and no net list is stored: the intent's nets are the board's nets.
    fn setup_mcu30_users_board(dir: &Path) {
        let intent_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/mcu_board_30plus.yaml");
        let design: eda_model::ir::Design = serde_json::from_str(include_str!("../tests/fixtures/mcu30_legacy_flat.design.json")).unwrap();
        save(dir, &design).unwrap();
        let meta = Meta { intent: intent_path.display().to_string(), snap_nm: mm(0.1), spacing_nm: mm(0.6) };
        std::fs::write(meta_path(dir), serde_json::to_string_pretty(&meta).unwrap()).unwrap();
    }

    /// Every net a track or a via is on is a net of the design: what DRC and the fab exports refuse a board over ("unknown net").
    fn assert_every_routed_net_exists(design: &eda_model::ir::Design, model: &ConstraintModel) {
        let known: std::collections::BTreeSet<&str> = model.nets.iter().map(|n| n.name.as_str()).collect();
        let routing = design.routing.as_ref().expect("the board is routed");
        for net in routing.tracks.iter().map(|t| t.net.as_str()).chain(routing.vias.iter().map(|v| v.net.as_str())) {
            assert!(known.contains(net), "a track is on net {net}, which the design no longer has: {known:?}");
        }
    }

    /// The (wire, point) ends of `id`'s wires that sit on its pins, as the studio finds them when a drag starts (`state.dragAttach`).
    fn attached_ends(design: &eda_model::ir::Design, model: &ConstraintModel, id: &str) -> Vec<(usize, usize)> {
        let sch = design.schematic.as_ref().unwrap();
        let sym = sch.symbols.iter().find(|s| s.id == id).unwrap();
        let part = model.part(id).unwrap();
        let tips: Vec<Point> = eda_engine::placed::pin_points(sym, part, model.real_symbol_of(&sym.lib_id, part).as_ref()).into_iter().map(|(_, at)| at).collect();
        let mut out = Vec::new();
        for (wi, w) in sch.wires.iter().enumerate() {
            for pi in [0, w.pts.len().saturating_sub(1)] {
                if w.pts.get(pi).is_some_and(|p| tips.contains(p)) && !out.contains(&(wi, pi)) {
                    out.push((wi, pi));
                }
            }
        }
        out
    }

    /// The edit that broke the user's board, replayed: `schematic drag J1 --to 133.35,86.36` rewrote the net list into dozens of loose pins named
    /// NET_12, NET_13, ... while the tracks stayed on GND, LED1.. and PA0.., so DRC and every export refused the board. Moving a part is layout:
    /// the net list is what it was, names and pins, and every net a track is on is still there.
    #[test]
    fn dragging_j1_on_the_users_board_leaves_the_nets_alone() {
        let dir = scratch("users_board_drag");
        setup_mcu30_users_board(&dir);
        let (_, before, model_before) = load(&dir).unwrap();
        assert!(!std::fs::read_to_string(dir.join("design.json")).unwrap().contains("\"nets\""), "the board has never stored a net list: the intent's nets are its nets");
        // read, it has the list its drawing reads as, under KiCad's names (`net_names`), which the next command stores
        assert_eq!(before.nets.as_deref().map(canonical), Some(canonical(&model_before.nets)));
        let intent = joined(&model_before.nets);
        assert_eq!(intent.len(), 20);
        assert_every_routed_net_exists(&before, &model_before);

        step(&dir, Cmd::DragSymbol { id: "J1".into(), x: mm(133.35), y: mm(86.36), attached_wire_endpoints: vec![], unit: None }, true, "ui").unwrap();
        let (_, after, model_after) = load(&dir).unwrap();
        assert_eq!(after.schematic.as_ref().unwrap().symbols.iter().find(|s| s.id == "J1").unwrap().at, Point { x: mm(133.35), y: mm(86.36) }, "the part moved");
        assert_eq!(after.nets.as_deref().map(canonical), before.nets.as_deref().map(canonical), "a move stores the net list it was read with, and changes nothing in it");
        assert_eq!(pins_only(&joined(&model_after.nets)), pins_only(&intent));
        assert_eq!(canonical(&model_after.nets), canonical(&model_before.nets), "same names, same pins, lone pins included");
        assert_every_routed_net_exists(&after, &model_after);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Dragging any one symbol -- each of the 30 -- leaves the net list alone (the wires go along), through the symbol verb and through the one that moves
    /// any item (`SchMove`), on the user's board and on mcu30 reorganized into module sheets. Moving, turning or mirroring it takes its pins off the wires they
    /// were on, as KiCad does (`RecalculateConnections` after the commit; UI-LEFT-2 SS20): only the nets of its own pins change, every other net keeps its
    /// pins and every routed net that is not one of them stays, and one Undo puts the net list back.
    #[test]
    fn dragging_any_one_symbol_leaves_the_nets_alone_and_a_move_changes_only_its_own() {
        for hierarchical in [false, true] {
            let dir = scratch(if hierarchical { "any_symbol_hier" } else { "any_symbol_flat" });
            setup_mcu30_users_board(&dir);
            if hierarchical {
                // the same board with its schematic drawn anew as module sheets
                let (_, mut design, model) = load(&dir).unwrap();
                let fresh = eda_engine::derive_schematic_modules(&model, &eda_engine::EngineOptions::new(1, "t")).unwrap();
                design.schematic = fresh.schematic;
                design.sheet_contents = fresh.sheet_contents;
                save(&dir, &design).unwrap();
                assert!(load(&dir).unwrap().1.schematic.as_ref().unwrap().sheets.len() == 3);
            }
            // The routing makes every step's gate check slow, so it is set aside: the nets the tracks are on are checked by name instead.
            let routed: Vec<String> = {
                let (_, mut d, _) = load(&dir).unwrap();
                let r = d.routing.take().expect("the board is routed");
                save(&dir, &d).unwrap();
                r.tracks.iter().map(|t| t.net.clone()).chain(r.vias.iter().map(|v| v.net.clone())).collect::<std::collections::BTreeSet<_>>().into_iter().collect()
            };
            assert!(routed.len() >= 20);
            let (_, start, model) = load(&dir).unwrap();
            let canonical_before = canonical(&model.nets);
            // the symbols with the sheet each is drawn on
            let mut placed: Vec<(String, Option<String>)> = Vec::new();
            let root = start.schematic.as_ref().unwrap();
            placed.extend(root.symbols.iter().map(|s| (s.id.clone(), None)));
            for sheet in &root.sheets {
                let screen = &start.sheet_contents.as_ref().unwrap()[&sheet.file];
                placed.extend(screen.symbols.iter().map(|s| (s.id.clone(), Some(sheet.id.clone()))));
            }
            assert_eq!(placed.len(), 30);
            for (id, sheet) in placed {
                let (_, now, model_now) = load(&dir).unwrap();
                let screen = match &sheet {
                    None => now.schematic.clone().unwrap(),
                    Some(sid) => {
                        let file = &now.schematic.as_ref().unwrap().sheets.iter().find(|s| &s.id == sid).unwrap().file;
                        now.sheet_contents.as_ref().unwrap()[file].clone()
                    }
                };
                let at = screen.symbols.iter().find(|s| s.id == id).unwrap().at;
                let (dx, dy) = (mm(5.08), mm(2.54));
                // the drag takes the wires glued to the symbol along; the studio finds them in the drawing it shows
                let view = Design { schematic: Some(screen.clone()), ..now.clone() };
                let attached = attached_ends(&view, &model_now, &id);
                let on = |cmd: Cmd| match &sheet {
                    None => cmd,
                    Some(sid) => Cmd::OnSheet { sheet: sid.clone(), cmd: Box::new(cmd) },
                };
                let verb = |cmd: eda_ops::sch_move::SchMoveCmd| on(Cmd::SchMove(cmd));
                let one = vec![id.clone()];
                // (the command, whether it keeps every connection): the drags take the wires along (there, then back); the rest leave them and are undone
                let commands = [
                    (on(Cmd::DragSymbol { id: id.clone(), x: at.x + dx, y: at.y + dy, attached_wire_endpoints: attached, unit: None }), true),
                    (on(Cmd::MoveSymbol { id: id.clone(), x: at.x + dx, y: at.y + dy, unit: None }), false),
                    (on(Cmd::RotateSymbol { id: id.clone(), quarter_turns: 1, unit: None }), false),
                    (on(Cmd::MirrorSymbol { id: id.clone(), unit: None }), false),
                    // the same through the verb that moves any item
                    (verb(eda_ops::sch_move::SchMoveCmd::Drag { ids: one.clone(), vertices: Default::default(), dx: (-dx), dy: (-dy), ortho: true, grid: Nm::ZERO, turns: Vec::new(), about: None }), true),
                    (verb(eda_ops::sch_move::SchMoveCmd::Move { ids: one.clone(), dx: dx, dy: dy, turns: Vec::new(), about: None }), false),
                    (verb(eda_ops::sch_move::SchMoveCmd::Rotate { ids: one.clone(), vertices: Default::default(), ccw: true, about: None, grid: Nm::ZERO }), false),
                    (verb(eda_ops::sch_move::SchMoveCmd::Mirror { ids: one.clone(), vertices: Default::default(), vertical: false, about: None, grid: Nm::ZERO }), false),
                    (verb(eda_ops::sch_move::SchMoveCmd::AlignToGrid { ids: one.clone(), grid: Nm::ZERO }), false),
                ];
                let mine = |p: &String| p.split_once('.').is_some_and(|(r, _)| r == id);
                for (k, (cmd, keeps)) in commands.into_iter().enumerate() {
                    step(&dir, cmd, true, "ui").unwrap_or_else(|e| panic!("{id}: {}", reasons(&e)));
                    let (_, _, model_after) = load(&dir).unwrap();
                    let after = canonical(&model_after.nets);
                    if keeps {
                        assert_eq!(after, canonical_before, "{id} (hierarchical: {hierarchical}): drag #{k} changed the net list");
                    } else {
                        // a net none of whose pins is the symbol's is as it was -- or, where a pin of the symbol came down on its wire, joined whole to the
                        // symbol's net (KiCad joins what touches)
                        for (name, pins) in canonical_before.iter().filter(|(_, p)| !p.iter().any(mine)) {
                            let kept = after.iter().any(|(n, p)| n == name && p == pins);
                            let joined_to_symbol = after.iter().any(|(_, p)| p.iter().any(mine) && pins.iter().all(|x| p.contains(x)));
                            assert!(kept || joined_to_symbol, "{id} (hierarchical: {hierarchical}): the net {name} {pins:?}, none of whose pins is {id}'s, changed: {after:?}");
                        }
                    }
                    // the copper of a net the move did not touch keeps its name (one it touched or joined is healed by the pads its copper reaches, on load)
                    let touched = |net: &String| canonical_before.iter().any(|(n, p)| n == net && (p.iter().any(mine) || after.iter().any(|(_, q)| q.iter().any(mine) && p.iter().all(|x| q.contains(x)))));
                    for net in routed.iter().filter(|net| keeps || !touched(net)) {
                        assert!(model_after.nets.iter().any(|n| &n.name == net), "{id}: the net {net} a track is on is gone");
                    }
                    // a drag stays (the next command starts from it, as the drags go there and back); anything else is undone
                    if !keeps {
                        undo(&dir, "ui", Some(Domain::Schematic)).unwrap_or_else(|e| panic!("{id}: {}", reasons(&e)));
                        let (_, _, model_undone) = load(&dir).unwrap();
                        assert_eq!(canonical(&model_undone.nets), canonical_before, "{id} (hierarchical: {hierarchical}): one Undo puts the net list back");
                    }
                }
            }
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// Every kind of schematic item moved, dragged, turned or mirrored by the one verb is a single undo step: the sheet changes, and one Undo
    /// brings back exactly what was there, the wires the drag added and the junctions it moved included.
    #[test]
    fn every_schematic_move_verb_is_one_undo_step_for_every_kind_of_item() {
        use eda_ops::sch_move::SchMoveCmd as V;
        let dir = scratch("sch_move_undo");
        setup_schematic(&dir);
        let (_, mut design, _) = load(&dir).unwrap();
        {
            let sch = design.schematic.as_mut().unwrap();
            let pt = |x: Nm, y: Nm| Point { x, y };
            // R1.1 is at (10_000, 10_000) and R2.1 at (20_000, 10_000): wires to both, a label and a junction on them, and one of everything else
            sch.wires.push(eda_model::ir::Wire { id: "wire_a".into(), net: "N1".into(), pins: vec![], pts: vec![pt(mm(10.0), mm(10.0)), pt(mm(10.0), mm(30.0))], bus: false });
            sch.wires.push(eda_model::ir::Wire { id: "wire_b".into(), net: "N2".into(), pins: vec![], pts: vec![pt(mm(20.0), mm(10.0)), pt(mm(20.0), mm(40.0)), pt(mm(30.0), mm(40.0))], bus: false });
            sch.labels.push(eda_model::ir::NetLabel { id: "lbl_a".into(), net: "N1".into(), at: pt(mm(10.0), mm(20.0)), kind: eda_model::ir::LabelKind::Local });
            sch.labels.push(eda_model::ir::NetLabel { id: "lbl_g".into(), net: "N2".into(), at: pt(mm(30.0), mm(40.0)), kind: eda_model::ir::LabelKind::Global { shape: eda_model::ir::LabelShape::Input } });
            sch.texts.push(eda_model::ir::SchematicText { id: "txt_a".into(), content: "note".into(), at: pt(mm(50.0), mm(10.0)), angle: 0, size_nm: mm(1.27) });
            sch.no_connects.push(eda_model::ir::NoConnect { id: "nc_a".into(), at: pt(mm(60.0), mm(10.0)), pin: String::new() });
            sch.bus_entries.push(eda_model::ir::BusEntry { id: "bent_a".into(), at: pt(mm(70.0), mm(10.0)), size: pt(mm(2.54), mm(2.54)) });
            sch.junctions.push(eda_model::ir::Junction { id: "jct_a".into(), at: pt(mm(80.0), mm(10.0)) });
            sch.lines.push(eda_model::ir::SchLine { id: "sln_a".into(), pts: vec![pt(mm(50.0), mm(30.0)), pt(mm(60.0), mm(30.0))], width_nm: Nm::ZERO });
            sch.power_symbols.push(eda_model::ir::PowerSymbol { id: "#PWR01".into(), lib_id: "power:GND".into(), at: pt(mm(10.0), mm(30.0)), rot: 0, net: "N1".into(), pin: String::new() });
            sch.extras.graphics.push(eda_model::sch_extras::SchGraphic::new(eda_model::sch_extras::SchGraphicKind::Rectangle { start: pt(mm(70.0), mm(30.0)), end: pt(mm(80.0), mm(40.0)), corner_radius_nm: Nm::ZERO }));
            sch.sheets.push(eda_model::ir::SheetInstance { id: "sheet_a".into(), name: "Sub".into(), file: "sub.kicad_sch".into(), at: pt(mm(90.0), mm(10.0)), size: (mm(20.0), mm(10.0)), pins: vec![eda_model::ir::SheetPin { id: "shpin_a".into(), name: "IN".into(), shape: eda_model::ir::LabelShape::Input, at: pt(mm(90.0), mm(15.0)) }], page: String::new() });
            sch.assign_missing_ids();
        }
        save(&dir, &design).unwrap();
        let everything = |extra: &[&str]| -> Vec<String> {
            let mut v: Vec<String> = ["R1", "R2", "wire_a", "wire_b", "lbl_a", "lbl_g", "txt_a", "nc_a", "bent_a", "jct_a", "sln_a", "#PWR01", "sheet_a"].iter().map(|s| s.to_string()).collect();
            v.extend(extra.iter().map(|s| s.to_string()));
            v
        };
        let graphic_id = load(&dir).unwrap().1.schematic.as_ref().unwrap().extras.graphics[0].id.clone();
        let all = everything(&[&graphic_id]);
        let sheet_of = |d: &eda_model::ir::Design| serde_json::to_value(d.schematic.as_ref().unwrap()).unwrap();
        let start = sheet_of(&load(&dir).unwrap().1);
        let commands = vec![
            Cmd::SchMove(V::Move { ids: all.clone(), dx: mm(2.54), dy: mm(-1.27), turns: Vec::new(), about: None }),
            Cmd::SchMove(V::Drag { ids: vec!["R1".into(), "lbl_g".into(), "sheet_a".into()], vertices: Default::default(), dx: mm(5.08), dy: mm(2.54), ortho: true, grid: Nm::ZERO, turns: Vec::new(), about: None }),
            Cmd::SchMove(V::Drag { ids: vec!["wire_b".into()], vertices: [("wire_b".to_string(), vec![0usize])].into_iter().collect(), dx: Nm::ZERO, dy: mm(2.54), ortho: true, grid: Nm::ZERO, turns: Vec::new(), about: None }),
            Cmd::SchMove(V::Rotate { ids: all.clone(), vertices: Default::default(), ccw: true, about: None, grid: Nm::ZERO }),
            Cmd::SchMove(V::Rotate { ids: vec!["lbl_a".into()], vertices: Default::default(), ccw: false, about: None, grid: Nm::ZERO }),
            Cmd::SchMove(V::Mirror { ids: all.clone(), vertices: Default::default(), vertical: false, about: None, grid: Nm::ZERO }),
            Cmd::SchMove(V::Mirror { ids: all, vertices: Default::default(), vertical: true, about: None, grid: Nm::ZERO }),
            Cmd::SchMove(V::AlignToGrid { ids: vec!["R1".into(), "txt_a".into()], grid: Nm::ZERO }),
        ];
        for cmd in commands {
            // each is wrapped to the sheet in view, as the studio sends it
            let wrapped = Cmd::OnSheet { sheet: String::new(), cmd: Box::new(cmd.clone()) };
            step(&dir, wrapped, false, "test").unwrap_or_else(|e| panic!("{cmd:?}: {}", reasons(&e)));
            let moved = sheet_of(&load(&dir).unwrap().1);
            assert_ne!(moved, start, "{cmd:?} changed nothing");
            undo(&dir, "test", Some(Domain::Schematic)).unwrap_or_else(|e| panic!("{cmd:?}: {}", reasons(&e)));
            let back = sheet_of(&load(&dir).unwrap().1);
            assert_eq!(back, start, "one Undo puts the sheet back exactly after {cmd:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Properties (`E`) on a label, a free text, a sheet, a wire, a bus entry, a graphic line and a junction: each dialog's OK is a single undo step that
    /// changes the sheet, and one Undo brings back exactly what was there (the stroke annotations and a moved sheet file included).
    #[test]
    fn every_schematic_properties_verb_is_one_undo_step() {
        use eda_model::sch_extras::{SchColor, SchLineStyle};
        use eda_ops::sch_edit::SchCmd as V;
        let dir = scratch("sch_props_undo");
        setup_schematic(&dir);
        let (_, mut design, _) = load(&dir).unwrap();
        {
            let sch = design.schematic.as_mut().unwrap();
            let pt = |x: Nm, y: Nm| Point { x, y };
            sch.wires.push(eda_model::ir::Wire { id: "wire_a".into(), net: "N1".into(), pins: vec![], pts: vec![pt(mm(10.0), mm(10.0)), pt(mm(10.0), mm(30.0))], bus: false });
            sch.labels.push(eda_model::ir::NetLabel { id: "lbl_a".into(), net: "N1".into(), at: pt(mm(10.0), mm(20.0)), kind: eda_model::ir::LabelKind::Local });
            sch.labels.push(eda_model::ir::NetLabel { id: "lbl_g".into(), net: "N2".into(), at: pt(mm(30.0), mm(40.0)), kind: eda_model::ir::LabelKind::Global { shape: eda_model::ir::LabelShape::Input } });
            sch.texts.push(eda_model::ir::SchematicText { id: "txt_a".into(), content: "note".into(), at: pt(mm(50.0), mm(10.0)), angle: 0, size_nm: mm(1.27) });
            sch.bus_entries.push(eda_model::ir::BusEntry { id: "bent_a".into(), at: pt(mm(70.0), mm(10.0)), size: pt(mm(2.54), mm(2.54)) });
            sch.junctions.push(eda_model::ir::Junction { id: "jct_a".into(), at: pt(mm(80.0), mm(10.0)) });
            sch.lines.push(eda_model::ir::SchLine { id: "sln_a".into(), pts: vec![pt(mm(50.0), mm(30.0)), pt(mm(60.0), mm(30.0))], width_nm: Nm::ZERO });
            sch.sheets.push(eda_model::ir::SheetInstance { id: "sheet_a".into(), name: "Sub".into(), file: "sub.kicad_sch".into(), at: pt(mm(90.0), mm(10.0)), size: (mm(20.0), mm(10.0)), pins: vec![], page: String::new() });
            sch.assign_missing_ids();
        }
        design.sheet_contents = Some([("sub.kicad_sch".to_string(), eda_model::ir::SchematicSection::default())].into_iter().collect());
        save(&dir, &design).unwrap();
        let sheet_of = |d: &eda_model::ir::Design| serde_json::to_value((d.schematic.as_ref().unwrap(), &d.sheet_contents)).unwrap();
        let start = sheet_of(&load(&dir).unwrap().1);
        let red = SchColor { r: 255, g: 0, b: 0, a: 255 };
        let commands = vec![
            V::EditLabel { id: "lbl_a".into(), text: Some("VCC".into()), shape: None, spin: Some(eda_model::sch_extras::LabelSpin::Up), size_nm: None, bold: None, italic: None, auto_rotate: None, fields: None },
            V::EditLabel { id: "lbl_g".into(), text: None, shape: Some(eda_model::ir::LabelShape::Bidirectional), spin: None, size_nm: None, bold: None, italic: None, auto_rotate: None, fields: None },
            V::EditText { id: "txt_a".into(), text: Some("changed".into()), size_nm: Some(mm(2.54)), angle: Some(90_000), h: None, v: None },
            V::EditSheet { id: "sheet_a".into(), name: Some("Power".into()), file: Some("power".into()) },
            V::SetStroke { ids: vec!["wire_a".into(), "bent_a".into(), "sln_a".into(), "jct_a".into()], width_nm: Some(mm(0.3)), style: Some(SchLineStyle::Dash), color: Some(red), diameter_nm: Some(mm(0.9)) },
        ];
        for cmd in commands {
            let wrapped = Cmd::OnSheet { sheet: String::new(), cmd: Box::new(Cmd::SchEdit(cmd.clone())) };
            step(&dir, wrapped, false, "test").unwrap_or_else(|e| panic!("{cmd:?}: {}", reasons(&e)));
            let after = sheet_of(&load(&dir).unwrap().1);
            assert_ne!(after, start, "{cmd:?} changed nothing");
            undo(&dir, "test", Some(Domain::Schematic)).unwrap_or_else(|e| panic!("{cmd:?}: {}", reasons(&e)));
            assert_eq!(sheet_of(&load(&dir).unwrap().1), start, "one Undo puts the design back exactly after {cmd:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The fields of a symbol as items (move, turn, mirror, Field Properties, Autoplace Fields) and a label's look: each is a single undo step that changes the
    /// sheet, and one Undo brings back exactly what was there (the stored places of the fields and the autoplaced flags included), on the user's board.
    #[test]
    fn every_schematic_field_verb_is_one_undo_step() {
        use eda_engine::fields_edit::field_id;
        use eda_ops::sch_edit::SchCmd as E;
        use eda_ops::sch_move::SchMoveCmd as V;
        let dir = scratch("sch_field_undo");
        setup_mcu30_users_board(&dir);
        let (_, design, _) = load(&dir).unwrap();
        let sheet_of = |d: &eda_model::ir::Design| serde_json::to_value((d.schematic.as_ref().unwrap(), &d.sheet_contents)).unwrap();
        let start = sheet_of(&design);
        let label = design.schematic.as_ref().unwrap().labels.first().map(|l| l.id.clone()).expect("the board has a net label");
        let commands = vec![
            Cmd::SchMove(V::Move { ids: vec![field_id("R1", "Reference")], dx: mm(2.54), dy: Nm::ZERO, turns: Vec::new(), about: None }),
            Cmd::SchMove(V::Rotate { ids: vec![field_id("R1", "Value")], vertices: Default::default(), ccw: true, about: None, grid: Nm::ZERO }),
            Cmd::SchMove(V::Mirror { ids: vec![field_id("R1", "Value")], vertices: Default::default(), vertical: false, about: None, grid: Nm::ZERO }),
            Cmd::SchMove(V::Rotate { ids: vec!["R1".into()], vertices: Default::default(), ccw: true, about: None, grid: Nm::ZERO }),
            Cmd::SchEdit(E::EditField { id: field_id("R1", "Value"), text: Some("4k7".into()), at: None, vertical: None, h: None, v: None, size_nm: Some(mm(2.0)), bold: Some(true), italic: None, visible: None, name_shown: None, allow_autoplace: None, local_at: None, local_vertical: None, keep_autoplaced: false }),
            Cmd::SchEdit(E::EditField { id: field_id("R1", "Footprint"), text: None, at: None, vertical: None, h: None, v: None, size_nm: None, bold: None, italic: None, visible: Some(true), name_shown: None, allow_autoplace: None, local_at: None, local_vertical: None, keep_autoplaced: false }),
            Cmd::SchEdit(E::AutoplaceFields { ids: vec!["R1".into()] }),
            Cmd::SchEdit(E::EditLabel { id: label, text: None, shape: None, spin: Some(eda_model::sch_extras::LabelSpin::Up), size_nm: Some(mm(2.0)), bold: Some(true), italic: Some(true), auto_rotate: None, fields: None }),
        ];
        for cmd in commands {
            let wrapped = Cmd::OnSheet { sheet: String::new(), cmd: Box::new(cmd.clone()) };
            step(&dir, wrapped, false, "test").unwrap_or_else(|e| panic!("{cmd:?}: {}", reasons(&e)));
            let after = sheet_of(&load(&dir).unwrap().1);
            assert_ne!(after, start, "{cmd:?} changed nothing");
            undo(&dir, "test", Some(Domain::Schematic)).unwrap_or_else(|e| panic!("{cmd:?}: {}", reasons(&e)));
            assert_eq!(sheet_of(&load(&dir).unwrap().1), start, "one Undo puts the sheet back exactly after {cmd:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A symbol placed in the alternate ("De Morgan") body style of its library symbol: Change Symbol onto a library symbol that has one, then Cycle Body Style, are each a
    /// single undo step on the user's board; the studio's `GET /api/schematic` sends the style of the symbol and both bodies of the library symbol (each item of
    /// `body_style` 1 or 2, so the painter draws the one the symbol is in), and the file KiCad reads has the style on the instance and both bodies in the symbol.
    #[test]
    fn cycle_body_style_is_one_undo_step_and_the_studio_draws_the_style() {
        use eda_model::ir::{LibraryFill, LibrarySymbol, LibrarySymbolGraphic, LibrarySymbolPin, SymbolLibrarySection};
        use eda_model::symbol::SPoint;
        use eda_ops::sch_edit::SchCmd as E;
        let dir = scratch("sch_body_style_undo");
        setup_mcu30_users_board(&dir);
        let (_, mut design, _) = load(&dir).unwrap();
        // a published library symbol with the pins of the resistor R1 is, a rectangle in its normal body and a wider one in the alternate body
        let pin = |number: &str, y: f64, angle: f64, style: u32| LibrarySymbolPin { id: String::new(), number: number.into(), name: String::new(), electrical_type: "passive".into(), shape: "line".into(), at: SPoint::new(0.0, y), angle_deg: angle, length_mm: 1.27, unit: 1, body_style: style, hidden: false, name_size_mm: None, number_size_mm: None, alternates: Vec::new() };
        let rect = |half: f64, style: u32| LibrarySymbolGraphic::Rectangle { id: String::new(), unit: 1, body_style: style, start: SPoint::new(-half, 2.54), end: SPoint::new(half, -2.54), stroke_mm: 0.254, fill: LibraryFill::None };
        let mut lib = LibrarySymbol::new_empty("Test:Gate2");
        lib.reference_prefix = "R".into();
        lib.has_alternate_body_style = true;
        lib.published = true;
        lib.pins = vec![pin("1", 3.81, 270.0, 0), pin("2", -3.81, 90.0, 0)];
        lib.graphics = vec![rect(1.016, 1), rect(2.032, 2)];
        lib.assign_missing_ids();
        design.symbol_library = Some(SymbolLibrarySection { symbols: vec![lib], ..Default::default() });
        save(&dir, &design).unwrap();

        let on_root = |cmd: Cmd| Cmd::OnSheet { sheet: String::new(), cmd: Box::new(cmd) };
        let sheet_of = |d: &eda_model::ir::Design| serde_json::to_value((d.schematic.as_ref().unwrap(), &d.sheet_contents)).unwrap();
        step(&dir, on_root(Cmd::SchEdit(E::ChangeSymbol { id: "R1".into(), lib_id: "Test:Gate2".into() })), false, "test").unwrap_or_else(|e| panic!("{}", reasons(&e)));
        let (_, placed, model) = load(&dir).unwrap();
        let before = sheet_of(&placed);
        assert!(placed.schematic.as_ref().unwrap().extras.body_styles.is_empty(), "a symbol is placed in its normal body style");

        step(&dir, on_root(Cmd::SchEdit(E::SetBodyStyle { ids: vec!["R1".into()], style: None })), false, "test").unwrap_or_else(|e| panic!("{}", reasons(&e)));
        let (_, alt, model_alt) = load(&dir).unwrap();
        assert_eq!(alt.schematic.as_ref().unwrap().extras.body_styles.get("R1"), Some(&2));
        assert_ne!(sheet_of(&alt), before);

        // what the studio is sent
        let json = crate::studio::schematic_json_of(&alt, &model_alt, "");
        let r1 = json["symbols"].as_array().unwrap().iter().find(|s| s["id"] == "R1").unwrap();
        assert_eq!(r1["body_style"], 2, "the symbol says which body style it is drawn in");
        let lib_json = &json["lib_symbols"]["Test:Gate2"];
        assert_eq!(lib_json["body_style_count"], 2);
        let styles_of = |items: &serde_json::Value| -> Vec<u64> { items.as_array().unwrap().iter().filter(|g| g["kind"] == "rectangle").map(|g| g["body_style"].as_u64().unwrap()).collect() };
        assert_eq!(styles_of(&lib_json["graphics"]), vec![1, 2], "the normal body is of style 1 and the alternate one of style 2: the painter keeps the items of the style the symbol is in");
        assert!(lib_json["pins"].as_array().unwrap().iter().all(|p| p["body_style"] == 0), "pins both bodies share are drawn in either");
        let normal_json = crate::studio::schematic_json_of(&placed, &model, "");
        assert_eq!(normal_json["symbols"].as_array().unwrap().iter().find(|s| s["id"] == "R1").unwrap()["body_style"], 1);

        // the file KiCad reads
        let text = eda_kicad::export_kicad_sch(&alt, &model_alt, &eda_kicad::ExportMeta { date: "2026-01-01", title: "body_style" }).unwrap();
        assert!(text.contains("(unit 1) (convert 2)"), "the instance is in body style 2");
        assert!(text.contains("\"Gate2_1_1\"") && text.contains("\"Gate2_1_2\""), "both bodies are in the symbol");

        undo(&dir, "test", Some(Domain::Schematic)).unwrap_or_else(|e| panic!("{}", reasons(&e)));
        assert_eq!(sheet_of(&load(&dir).unwrap().1), before, "one Undo puts the body style back");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Dragging a symbol with the verb that moves any item takes the wires on its pins along: after the drag every wire end that was on one of its
    /// pins is on that pin where it now is, on the user's board (flat) and on mcu30 as module sheets, for each of the 30 symbols.
    #[test]
    fn dragging_a_symbol_keeps_the_wires_on_its_pins() {
        for hierarchical in [false, true] {
            let dir = scratch(if hierarchical { "drag_wires_hier" } else { "drag_wires_flat" });
            setup_mcu30_users_board(&dir);
            let (_, mut design, model) = load(&dir).unwrap();
            design.routing = None;
            if hierarchical {
                let fresh = eda_engine::derive_schematic_modules(&model, &eda_engine::EngineOptions::new(1, "t")).unwrap();
                design.schematic = fresh.schematic;
                design.sheet_contents = fresh.sheet_contents;
            }
            save(&dir, &design).unwrap();
            let (_, start, _) = load(&dir).unwrap();
            let root = start.schematic.as_ref().unwrap();
            let mut placed: Vec<(String, Option<String>)> = root.symbols.iter().map(|s| (s.id.clone(), None)).collect();
            for sheet in &root.sheets {
                placed.extend(start.sheet_contents.as_ref().unwrap()[&sheet.file].symbols.iter().map(|s| (s.id.clone(), Some(sheet.id.clone()))));
            }
            assert_eq!(placed.len(), 30);
            // how many wire ends sit on this symbol's pins
            let ends_on_pins = |d: &eda_model::ir::Design, model: &ConstraintModel, id: &str, sheet: &Option<String>| -> usize {
                let screen = match sheet {
                    None => d.schematic.clone().unwrap(),
                    Some(sid) => d.sheet_contents.as_ref().unwrap()[&d.schematic.as_ref().unwrap().sheets.iter().find(|s| &s.id == sid).unwrap().file].clone(),
                };
                let sym = screen.symbols.iter().find(|s| s.id == id).unwrap();
                let part = model.part(id).unwrap();
                let tips: Vec<Point> = eda_engine::placed::pin_points(sym, part, model.real_symbol_of(&sym.lib_id, part).as_ref()).into_iter().map(|(_, at)| at).collect();
                screen.wires.iter().flat_map(|w| w.pts.windows(2).flat_map(|q| [q[0], q[1]]).collect::<Vec<_>>()).filter(|p| tips.contains(p)).count()
            };
            let mut wired = 0;
            for (id, sheet) in placed {
                let (_, now, model_now) = load(&dir).unwrap();
                let before = ends_on_pins(&now, &model_now, &id, &sheet);
                wired += (before > 0) as usize;
                let cmd = Cmd::SchMove(eda_ops::sch_move::SchMoveCmd::Drag { ids: vec![id.clone()], vertices: Default::default(), dx: mm(5.08), dy: mm(2.54), ortho: true, grid: Nm::ZERO, turns: Vec::new(), about: None });
                let cmd = match &sheet {
                    None => cmd,
                    Some(sid) => Cmd::OnSheet { sheet: sid.clone(), cmd: Box::new(cmd) },
                };
                step(&dir, cmd, true, "ui").unwrap_or_else(|e| panic!("{id}: {}", reasons(&e)));
                let (_, after, model_after) = load(&dir).unwrap();
                assert!(ends_on_pins(&after, &model_after, &id, &sheet) >= before, "{id} (hierarchical: {hierarchical}): a wire was left behind when the symbol was dragged");
            }
            eprintln!("hierarchical {hierarchical}: {wired} of 30 symbols have a wire on a pin");
            assert!(wired >= 10, "the board must have wired symbols for this to mean anything: {wired}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// An edit that does connect things is read from the drawing, and only what it touched changes: a wire from R1.1 to R3.1 joins the nets PA0 and PA2
    /// -- whole, under the name that wins -- and nothing else moves; the tracks' nets are still nets (PA2's copper takes the joined net's name); and no net
    /// is ever named NET_<n>.
    #[test]
    fn a_wire_on_the_users_board_joins_two_nets_and_nothing_else() {
        let dir = scratch("users_board_wire");
        setup_mcu30_users_board(&dir);
        let (_, before, model) = load(&dir).unwrap();
        let sch = before.schematic.as_ref().unwrap();
        let tip = |reference: &str, number: &str| {
            let sym = sch.symbols.iter().find(|s| s.id == reference).unwrap();
            let part = model.part(reference).unwrap();
            eda_engine::placed::pin_points(sym, part, model.real_symbol_of(&sym.lib_id, part).as_ref()).into_iter().find(|(n, _)| n == number).unwrap().1
        };
        let (a, b) = (tip("R1", "1"), tip("R3", "1"));
        step(&dir, Cmd::AddWire { pts: vec![a, Point { x: a.x, y: a.y - mm(2.54) }, Point { x: b.x, y: a.y - mm(2.54) }, b], bus: false }, true, "ui").unwrap();
        let (_, after, model_after) = load(&dir).unwrap();
        // the intent's PA0 and PA2, under the names KiCad gives what the board's drawing has of them (`Net-(U1-PA0)`, `Net-(U1-PA2)`)
        let name_of = |pin: &str| model.nets.iter().find(|n| n.pins.iter().any(|p| p == pin)).unwrap().name.clone();
        let (pa0, pa2) = (name_of("U1.3"), name_of("U1.5"));
        assert_eq!((pa0.as_str(), pa2.as_str()), ("Net-(U1-PA0)", "Net-(U1-PA2)"));
        let want: Vec<(String, Vec<String>)> = {
            let mut nets: Vec<(String, Vec<String>)> = joined(&model.nets).into_iter().filter(|(n, _)| *n != pa0 && *n != pa2).collect();
            // joined, the net takes the name of its best pin (`compareDrivers`: U1-PA0 before U1-PA2)
            nets.push((pa0.clone(), vec!["R1.1".into(), "R3.1".into(), "U1.3".into(), "U1.5".into()]));
            nets.sort();
            nets
        };
        assert_eq!(joined(&model_after.nets), want);
        assert!(model_after.nets.iter().all(|n| !n.name.starts_with("NET_")), "no net is called NET_<n>: {:?}", model_after.nets.iter().map(|n| &n.name).collect::<Vec<_>>());
        // the net PA2 is gone: its track reaches the pads of the joined net, and takes that net's name (`net_names::heal_stale_nets`)
        let routing = after.routing.as_ref().unwrap();
        assert!(routing.tracks.iter().all(|t| t.net != pa2), "no track is left on the net that is gone");
        assert!(model_after.nets.iter().all(|n| n.name != pa2));
        assert_every_routed_net_exists(&after, &model_after);
        // Undo puts the net list back, and with it every routed net
        undo(&dir, "ui", Some(Domain::Schematic)).unwrap();
        let (_, undone, model_undone) = load(&dir).unwrap();
        assert_eq!(canonical(&model_undone.nets), canonical(&model.nets));
        assert_every_routed_net_exists(&undone, &model_undone);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// With the design on module sheets the root sheet holds no symbol, so the dialogs must not read the root alone: the Symbol Fields Table and the BOM
    /// preview list every sheet's symbols, and Find searches the sheet in view (where Replace then edits).
    #[test]
    fn the_fields_table_reads_every_sheet_and_find_the_sheet_in_view() {
        let dir = scratch("sheets_dialogs");
        setup_mcu30_flat(&dir);
        step(&dir, Cmd::ReorganizeSheets, false, "test").unwrap();
        let table = crate::sch_api::fields_table(&dir, b"{}");
        assert_eq!(table["ok"], true, "{table}");
        let text = table["rows"].to_string();
        for reference in ["U1", "J1", "R1", "D8", "C12"] {
            assert!(text.contains(&format!("\"{reference}\"")) || text.contains(reference), "{reference} is missing from the fields table: {text}");
        }
        let bom = crate::sch_api::bom_export(&dir, br#"{"preview":true}"#);
        assert_eq!(bom["ok"], true, "{bom}");
        assert!(bom["text"].as_str().unwrap().contains("D8") || bom["text"].as_str().unwrap().contains("D1"), "the BOM lists the LEDs of the channels sheet: {}", bom["text"]);

        // Find: the root has no symbol; the channels sheet has the resistors
        let (_, hier, _) = load(&dir).unwrap();
        let channels = hier.schematic.as_ref().unwrap().sheets.iter().find(|s| s.name.starts_with("LED")).unwrap().id.clone();
        let search = |sheet: &str| {
            let body = serde_json::json!({ "search": { "find": "R3", "search_and_replace": false }, "sheet": sheet }).to_string();
            crate::sch_api::find(&dir, body.as_bytes())
        };
        assert_eq!(search("")["matches"].as_array().unwrap().len(), 0, "the root sheet has no R3");
        let hits = search(&channels);
        assert!(hits["matches"].as_array().unwrap().iter().any(|m| m["id"] == "R3"), "{hits}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The user's own board was drawn before generated symbols (its symbols name no library symbol, its fields sit at the page's corner): Tools >
    /// Reorganize into Module Sheets draws the new sheets with generated symbols and fields where KiCad puts them, and nothing on any of them
    /// overlaps anything else as KiCad draws it.
    #[test]
    fn reorganizing_the_users_board_gives_sheets_with_nothing_overlapping() {
        let dir = scratch("legacy_overlap");
        setup_mcu30_users_board(&dir);
        step(&dir, Cmd::ReorganizeSheets, false, "test").unwrap();
        let (_, design, model) = load(&dir).unwrap();
        assert!(design.sheet_contents.as_ref().unwrap().values().flat_map(|s| s.symbols.iter()).all(|s| !s.lib_id.starts_with("eda:")), "no legacy box survives on the new sheets");
        let files = eda_kicad::export_kicad_sch_tree(&design, &model, &eda_kicad::ExportMeta { date: "2026-10-08", title: "t" }, "root.kicad_sch").expect("the sheets export");
        let reports = eda_kicad::sch_overlap::check_tree(&files).expect("the exported sheets read back");
        let found: Vec<String> = reports.iter().filter(|r| r.count() > 0).map(|r| r.render()).collect();
        assert!(found.is_empty(), "overlaps on the reorganized sheets:\n{}", found.join("\n"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Tools > Reorganize into Module Sheets on the user's own board: the old flat drawing reads as loose pins, so the new sheets are drawn from the
    /// intent's nets -- and every one of them, with its name, is still a net the tracks are on. The board stays routable.
    #[test]
    fn reorganizing_the_users_board_keeps_every_net_a_track_is_on() {
        let dir = scratch("users_board_reorganize");
        setup_mcu30_users_board(&dir);
        let (_, _, model_before) = load(&dir).unwrap();
        let intent = joined(&model_before.nets);
        step(&dir, Cmd::ReorganizeSheets, true, "ui").unwrap();
        let (_, after, model_after) = load(&dir).unwrap();
        assert_eq!(after.schematic.as_ref().unwrap().sheets.len(), 3);
        assert_eq!(pins_only(&joined(&model_after.nets)), pins_only(&intent));
        assert!(model_after.nets.iter().all(|n| !n.name.starts_with("NET_")));
        assert_every_routed_net_exists(&after, &model_after);
        // and the next edit, on a sheet, keeps them
        let mcu = after.schematic.as_ref().unwrap().sheets.iter().find(|s| s.name.starts_with("MCU")).unwrap().id.clone();
        let note = Cmd::AddSchText { content: "checked".into(), at: Point { x: mm(20.0), y: mm(20.0) }, angle_millideg: 0, size_nm: mm(1.27) };
        step(&dir, Cmd::OnSheet { sheet: mcu, cmd: Box::new(note) }, true, "ui").unwrap();
        let (_, noted, model_noted) = load(&dir).unwrap();
        assert_eq!(pins_only(&joined(&model_noted.nets)), pins_only(&intent));
        assert_every_routed_net_exists(&noted, &model_noted);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Reorganize into Module Sheets, end to end through `step`: the nets stored with the design after it are the design's nets (the same nets with the same
    /// pins, traced back across the new sheets, not the root sheet's alone), an edit inside a sheet reaches that sheet alone and moves the nets the way the
    /// drawing says, and Undo puts each step back -- the sheet edit, then the reorganization.
    ///
    /// The nets to keep are the intent's, not the ones traced from the flat drawing: the flat sheet the engine drew used to run a wire through the pin of
    /// another net, so tracing it merges LED1..LED8 into GND (that is what a board edited on the flat sheet stored). Reorganize reads such a list as stale.
    #[test]
    fn reorganizing_into_module_sheets_keeps_the_nets_and_every_step_undoes() {
        let dir = scratch("reorganize_nets");
        setup_mcu30_flat(&dir);
        let (_, flat, model_flat) = load(&dir).unwrap();
        let nets_before = joined(&model_flat.nets);
        assert_eq!(nets_before.len(), 20, "mcu30 joins pins in twenty nets: GND, VDD, RESET, SWD, 8 PA and 8 LED");
        assert!(flat.sheet_contents.is_none());

        step(&dir, Cmd::ReorganizeSheets, false, "test").unwrap();
        let (_, hier, model_hier) = load(&dir).unwrap();
        let root = hier.schematic.as_ref().unwrap();
        assert_eq!(root.sheets.len(), 3, "MCU, LED channels and the header");
        assert!(root.symbols.is_empty(), "the root holds sheet symbols only");
        let screens = hier.sheet_contents.as_ref().unwrap();
        assert_eq!(screens.len(), 3);
        assert_eq!(pins_only(&joined(hier.nets.as_ref().unwrap())), pins_only(&nets_before), "design.nets after the reorganization: the same nets, the same pins");
        assert_eq!(pins_only(&joined(&model_hier.nets)), pins_only(&nets_before), "...and so is the netlist everything else reads");
        // under the names KiCad gives what the sheets draw: a net between two sheets by the hierarchical label of the first sheet
        assert!(model_hier.nets.iter().any(|n| n.name == "/Header (J1)/RESET"), "{:?}", model_hier.nets.iter().map(|n| &n.name).collect::<Vec<_>>());
        let nets_hier = joined(&model_hier.nets);

        // An edit inside the MCU sheet lands on that sheet alone, and the nets are still read across all the sheets.
        let mcu = root.sheets.iter().find(|s| s.name.starts_with("MCU")).unwrap().clone();
        let note = Cmd::AddSchText { content: "note".into(), at: Point { x: mm(20.0), y: mm(20.0) }, angle_millideg: 0, size_nm: mm(1.27) };
        step(&dir, Cmd::OnSheet { sheet: mcu.id.clone(), cmd: Box::new(note) }, false, "test").unwrap();
        let (_, noted, _) = load(&dir).unwrap();
        assert_eq!(noted.sheet_contents.as_ref().unwrap()[&mcu.file].texts.len(), 1);
        assert!(noted.schematic.as_ref().unwrap().texts.is_empty(), "nothing leaked onto the root");
        assert_eq!(joined(noted.nets.as_ref().unwrap()), nets_hier);

        // Taking the hierarchical label PA0 out of the MCU sheet is an electrical edit: U1.3 leaves the net, read across the sheets.
        let label = noted.sheet_contents.as_ref().unwrap()[&mcu.file].labels.iter().find(|l| l.net == "PA0").expect("the MCU sheet has a PA0 label").id.clone();
        step(&dir, Cmd::OnSheet { sheet: mcu.id.clone(), cmd: Box::new(Cmd::DeleteLabel { id: label }) }, false, "test").unwrap();
        let (_, cut, model_cut) = load(&dir).unwrap();
        let pa0 = |nets: &[Net]| nets.iter().find(|n| n.name.ends_with("/PA0")).map(|n| n.pins.clone());
        assert_eq!(pa0(&model_cut.nets), Some(vec!["R1.1".to_string()]), "PA0 keeps the LED side: {:?}", cut.nets);
        assert!(model_cut.nets.iter().any(|n| n.pins == vec!["U1.3".to_string()]), "U1.3 is on a net of its own");
        assert!(model_cut.nets.iter().all(|n| !n.name.starts_with("NET_")), "no net is called NET_<n>");
        // ...and Undo puts the label and the nets back.
        undo(&dir, "test", Some(Domain::Schematic)).unwrap();
        let (_, restored, _) = load(&dir).unwrap();
        assert_eq!(joined(restored.nets.as_ref().unwrap()), nets_hier);
        assert!(restored.sheet_contents.as_ref().unwrap()[&mcu.file].labels.iter().any(|l| l.net == "PA0"));

        // Moving U1 with M lands on the sheet and takes its pins off the wires they were on, as in KiCad (`RecalculateConnections` after the commit; UI-LEFT-2 SS20).
        let u1 = screens[&mcu.file].symbols.iter().find(|s| s.id == "U1").unwrap().at;
        let moved = Point { x: u1.x + mm(2.54), y: u1.y };
        step(&dir, Cmd::OnSheet { sheet: mcu.id.clone(), cmd: Box::new(Cmd::MoveSymbol { id: "U1".into(), x: moved.x, y: moved.y, unit: None }) }, false, "test").unwrap();
        let (_, edited, _) = load(&dir).unwrap();
        assert_eq!(edited.sheet_contents.as_ref().unwrap()[&mcu.file].symbols.iter().find(|s| s.id == "U1").unwrap().at, moved);
        assert_eq!(edited.schematic.as_ref().unwrap().sheets.len(), 3);
        // RESET's wire ends where U1.11 was: the pin left it; every net with no pin of U1 is as it was
        let after = joined(edited.nets.as_ref().unwrap());
        assert!(after.iter().all(|(_, p)| !p.iter().any(|x| x == "U1.11")), "U1.11 left the RESET wire: {after:?}");
        for (name, pins) in nets_hier.iter().filter(|(_, p)| !p.iter().any(|x| x.starts_with("U1."))) {
            assert!(after.iter().any(|(n, p)| n == name && p == pins), "{name} {pins:?} has no pin of U1 and is as it was: {after:?}");
        }

        // Undo takes the move back; then the note; then the reorganization, back to the flat sheet.
        undo(&dir, "test", Some(Domain::Schematic)).unwrap();
        let (_, undone, _) = load(&dir).unwrap();
        assert_eq!(undone.sheet_contents.as_ref().unwrap()[&mcu.file].symbols.iter().find(|s| s.id == "U1").unwrap().at, u1);
        assert_eq!(joined(undone.nets.as_ref().unwrap()), nets_hier);
        undo(&dir, "test", Some(Domain::Schematic)).unwrap();
        assert!(load(&dir).unwrap().1.sheet_contents.as_ref().unwrap()[&mcu.file].texts.is_empty());
        undo(&dir, "test", Some(Domain::Schematic)).unwrap();
        let (_, back, model_back) = load(&dir).unwrap();
        assert!(back.sheet_contents.is_none());
        assert!(back.schematic.as_ref().unwrap().sheets.is_empty());
        assert_eq!(back.schematic.as_ref().unwrap().symbols.len(), flat.schematic.as_ref().unwrap().symbols.len());
        assert_eq!(joined(&model_back.nets), nets_before);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `board::load`'s overlay (mirroring `loading_overlays_only_published_
    /// footprints_onto_the_model`): a *published* library symbol reaches
    /// `ConstraintModel::symbols` (so a placed instance naming it resolves
    /// to the edited pins/graphics); an unpublished one -- the ordinary
    /// state while still mid-edit -- must not.
    #[test]
    fn loading_overlays_only_published_symbols_onto_the_model() {
        let dir = scratch("symbol_overlay");
        setup_schematic(&dir);
        step(&dir, Cmd::OpenSymbolForEdit { lib_id: "TEST:R".into() }, false, "test").unwrap();
        let pin = eda_model::ir::LibrarySymbolPin {
            id: String::new(),
            number: "2".into(),
            name: String::new(),
            electrical_type: "passive".into(),
            shape: "line".into(),
            at: eda_model::symbol::SPoint::new(0.0, -2.54),
            angle_deg: 90.0,
            length_mm: 2.54,
            unit: 1,
            body_style: 1,
            hidden: false,
            name_size_mm: None,
            number_size_mm: None,
            alternates: Vec::new(),
        };
        step(&dir, Cmd::AddSymbolPin { lib_id: "TEST:R".into(), pin }, false, "test").unwrap();

        // Still unpublished: the board-wide model keeps resolving "TEST:R"
        // to its original one-pin definition, exactly as before this
        // editor touched it -- a part's pins must not shift while someone
        // is mid-edit in the Symbol Editor tab.
        let (_, _, model) = load(&dir).unwrap();
        assert_eq!(model.symbol_of("TEST:R").unwrap().pins.len(), 1, "unpublished edits must not reach the board's own model");

        step(&dir, Cmd::UpdateSymbolOnBoard { lib_id: "TEST:R".into() }, false, "test").unwrap();
        let (_, _, model) = load(&dir).unwrap();
        assert_eq!(model.symbol_of("TEST:R").unwrap().pins.len(), 2, "an explicit Update Symbol on Board must republish the edited definition");
    }

    /// The Footprint Properties and Pad Properties verbs end to end: each is one undo step, the model answers with the edited pads
    /// afterwards, and the derived `.kicad_pcb` carries the text, the attributes and the pad extras.
    #[test]
    fn a_footprint_edit_and_a_pad_edit_are_one_undo_step_each_and_reach_the_model_and_the_board_file() {
        use eda_model::fp_edit::{FieldLayout, FootprintAttrs, FootprintKind, PadEdit, UserField};
        let dir = scratch("footprint_edit_undo");
        setup(&dir);
        let mut reference = FieldLayout::new(Point { x: mm(1.5), y: mm(-2.5) }, "F.Fab");
        reference.size = (mm(0.9), mm(0.9));
        reference.thickness = mm(0.12);
        let vendor = UserField { name: "Vendor".into(), text: "ACME".into(), layout: FieldLayout::new(Point { x: Nm::ZERO, y: mm(2.0) }, "F.Fab") };
        let attrs = FootprintAttrs { kind: FootprintKind::Smd, exclude_from_pos_files: true, dnp: true, ..Default::default() };
        step(&dir, Cmd::EditBoardFootprint { part: "U1".into(), reference: Some(reference.clone()), value: None, fields: Some(vec![vendor]), attrs: Some(attrs) }, false, "test").unwrap();

        let (_, design, model) = load(&dir).unwrap();
        let pcb = |design: &Design, model: &ConstraintModel| eda_kicad::export_kicad_pcb(design, model, &eda_kicad::ExportMeta { date: "2026-01-01", title: "t" }).unwrap();
        let text = pcb(&design, &model);
        assert!(text.contains("(property \"Reference\" \"U1\" (at 1.5 -2.5 0) (layer \"F.Fab\")"), "{text}");
        assert!(text.contains("(property \"Vendor\" \"ACME\""), "{text}");
        assert!(text.contains("(attr smd exclude_from_pos_files dnp)"), "{text}");
        assert_eq!(design.footprint_edit("U1").unwrap().reference.as_ref(), Some(&reference));
        assert!(design.footprint_edit("U2").is_none());

        let mut pad = PadEdit::none("1", 1);
        pad.shape = Some(PadShape::Oval);
        pad.size = Some((mm(1.2), mm(0.5)));
        pad.offset = Some(Point { x: mm(0.1), y: Nm::ZERO });
        step(&dir, Cmd::EditBoardPad { part: "U1".into(), edit: pad.clone() }, false, "test").unwrap();
        let (_, design, model) = load(&dir).unwrap();
        let pads = |model: &ConstraintModel, r: &str| model.footprint_of(model.part(r).unwrap()).unwrap().pads;
        assert_eq!((pads(&model, "U1")[0].size, pads(&model, "U1")[0].shape), ((mm(1.2), mm(0.5)), PadShape::Oval), "the model answers with the pad as edited");
        assert_eq!(pads(&model, "U2")[0].size, (mm(0.8), mm(0.8)), "another instance of the same footprint keeps the library's pad");
        let text = pcb(&design, &model);
        assert!(text.contains("(size 1.2 0.5)") && text.contains("(drill (offset 0.1 0))"), "{text}");

        undo(&dir, "test", Some(Domain::Pcb)).unwrap();
        let (_, after_pad, model) = load(&dir).unwrap();
        assert_eq!(pads(&model, "U1")[0].size, (mm(0.8), mm(0.8)), "one undo takes the pad edit back");
        assert!(after_pad.footprint_edit("U1").unwrap().pad("1", 1).is_none() && after_pad.footprint_edit("U1").unwrap().reference.is_some(), "and only the pad edit");
        undo(&dir, "test", Some(Domain::Pcb)).unwrap();
        assert!(load(&dir).unwrap().1.footprint_edit("U1").is_none(), "the next one takes the footprint edit back");
    }

    /// A footprint carrying both overlays: our edit (fields, attributes, a pad's shape and offset) and the zone filler's (the footprint's zone
    /// connection and clearance, a pad's connection, relief gap and clearance on the same pad).
    fn edit_both_ways(dir: &Path) -> (eda_model::fp_edit::FieldLayout, eda_model::fp_edit::FootprintAttrs, eda_model::fp_edit::PadEdit) {
        use eda_model::fp_edit::{FieldLayout, FootprintAttrs, FootprintKind, PadEdit};
        use eda_model::ir::PadConnection;
        let mut reference = FieldLayout::new(Point { x: mm(1.5), y: mm(-2.5) }, "F.Fab");
        reference.size = (mm(0.9), mm(0.9));
        let attrs = FootprintAttrs { kind: FootprintKind::Smd, dnp: true, ..Default::default() };
        step(dir, Cmd::EditBoardFootprint { part: "U1".into(), reference: Some(reference.clone()), value: None, fields: None, attrs: Some(attrs) }, false, "test").unwrap();
        let mut pad = PadEdit::none("2", 1);
        pad.size = Some((mm(1.0), mm(1.0)));
        pad.offset = Some(Point { x: mm(0.1), y: Nm::ZERO });
        pad.solder_mask_margin = Some(mm(0.05));
        step(dir, Cmd::EditBoardPad { part: "U1".into(), edit: pad.clone() }, false, "test").unwrap();
        step(dir, Cmd::SetPadZoneOverrides { part: "U1".into(), pad: "2".into(), zone_connection: Some(PadConnection::Full), thermal_gap: Some(mm(0.4)), thermal_spoke_width: None, thermal_spoke_angle_mdeg: None, clearance: Some(mm(0.25)) }, false, "test").unwrap();
        step(dir, Cmd::SetFootprintZoneConnection { part: "U1".into(), zone_connection: Some(PadConnection::None), clearance: Some(mm(0.3)) }, false, "test").unwrap();
        (reference, attrs, pad)
    }

    /// What a footprint that went through [`edit_both_ways`] has, on `reference`: our edit and the zone overrides, and one `(pad ..)` form in the
    /// file that carries the fields of both.
    fn assert_has_both(design: &Design, model: &ConstraintModel, reference: &str, edited: &(eda_model::fp_edit::FieldLayout, eda_model::fp_edit::FootprintAttrs, eda_model::fp_edit::PadEdit)) {
        use eda_model::ir::PadConnection;
        let (layout, attrs, pad) = edited;
        let ours = design.footprint_edit(reference).unwrap_or_else(|| panic!("{reference} has its own edit"));
        assert_eq!((ours.reference.as_ref().map(|l| l.at), ours.attrs), (Some(layout.at), Some(*attrs)), "{reference}");
        // The pad edit's extras are the edit's (a paste has the pad's shape and size in the footprint it brings: checked below).
        let got = ours.pad("2", 1).unwrap_or_else(|| panic!("{reference}: the pad edit"));
        assert_eq!((got.offset, got.solder_mask_margin), (pad.offset, pad.solder_mask_margin), "{reference}: the pad edit");
        let zone = design.drawings.as_ref().unwrap().zone_overrides.iter().find(|z| z.id == reference).unwrap_or_else(|| panic!("{reference} has its own zone overrides"));
        let p2 = zone.pads.iter().find(|p| p.number == "2").unwrap_or_else(|| panic!("{reference}: pad 2's zone overrides"));
        assert_eq!((p2.zone_connection, p2.thermal_gap, p2.clearance), (Some(PadConnection::Full), Some(mm(0.4)), Some(mm(0.25))), "{reference}");
        assert_eq!(zone.footprint.map(|f| (f.zone_connection, f.clearance)), Some((Some(PadConnection::None), Some(mm(0.3)))), "{reference}: the footprint's own");
        assert_eq!(model.footprint_of(model.part(reference).unwrap()).unwrap().pads[1].size, (mm(1.0), mm(1.0)), "{reference}: its pads are the edited ones");
        // One pad form carries the pad edit's offset and margin and the zone facts, in KiCad's order.
        let text = eda_kicad::export_kicad_pcb(design, model, &eda_kicad::ExportMeta { date: "2026-01-01", title: "t" }).unwrap();
        let line = text.lines().filter(|l| l.contains("(pad \"2\"") && l.contains("(size 1 1)")).find(|l| l.contains("(thermal_gap 0.4)")).unwrap_or_else(|| panic!("a pad 2 form with both overlays:\n{text}"));
        assert!(line.contains("(drill (offset 0.1 0))") && line.find("(solder_mask_margin 0.05)") < line.find("(clearance 0.25)") && line.find("(clearance 0.25)") < line.find("(zone_connect 2)"), "{line}");
    }

    /// A duplicate of an edited footprint is edited the same way: its fields, attributes and pad edits, and the zone filler's overrides, are its own copies.
    #[test]
    fn a_duplicate_of_an_edited_footprint_keeps_its_fields_attributes_pad_edits_and_zone_overrides() {
        let dir = scratch("footprint_edit_duplicate");
        setup(&dir);
        let edited = edit_both_ways(&dir);
        step(&dir, Cmd::Duplicate { ids: vec!["U1".into()] }, false, "test").unwrap();
        let (_, design, model) = load(&dir).unwrap();
        assert_has_both(&design, &model, "U1", &edited);
        assert_has_both(&design, &model, "U3", &edited);
        undo(&dir, "test", Some(Domain::Pcb)).unwrap();
        let (_, back, _) = load(&dir).unwrap();
        assert!(back.footprint_edit("U3").is_none() && !back.drawings.as_ref().unwrap().zone_overrides.iter().any(|z| z.id == "U3"), "undo takes the copy's edit and its zone overrides with it");
    }

    /// Copy and Paste go through KiCad's clipboard text, whose one `(pad ..)` form carries both overlays: the paste, here and on another board,
    /// has the pad edit, the fields, the attributes and the zone overrides.
    #[test]
    fn a_copy_and_paste_of_a_footprint_keeps_the_pad_edit_and_the_zone_overrides() {
        let a = scratch("copy_both_from");
        setup(&a);
        let edited = edit_both_ways(&a);
        let body = serde_json::json!({ "ids": ["U1"], "reference": { "x": 0, "y": 0 } }).to_string();
        let reply = crate::clipboard_api::copy(&a, body.as_bytes());
        assert_eq!(reply["ok"], true, "{reply}");
        let text = reply["text"].as_str().unwrap().to_string();

        // On the same board, where U1 exists: a part of its own.
        step(&a, Cmd::PasteClipboard { text: text.clone(), at: Point { x: mm(30.0), y: mm(30.0) } }, false, "test").unwrap();
        let (_, design, model) = load(&a).unwrap();
        assert_has_both(&design, &model, "U3", &edited);
        undo(&a, "test", Some(Domain::Pcb)).unwrap();

        // On another board.
        let b = scratch("paste_both_into");
        setup(&b);
        step(&b, Cmd::PasteClipboard { text, at: Point { x: mm(30.0), y: mm(30.0) } }, false, "test").unwrap();
        let (_, design, model) = load(&b).unwrap();
        assert_has_both(&design, &model, "U3", &edited);
    }

    /// Slow tier (kicad-cli, `EDA_SLOW_TESTS=1`): the file we write for an edited board is one kicad-cli loads, and it honours what
    /// the edits say. Through the existing fab routes: the position file leaves out a footprint excluded from position files, one marked
    /// Do Not Populate when asked, and with `smd_only` the one whose type is not SMD; the BOM leaves out one excluded from the BOM and
    /// one marked DNP. A pad's clearance override is a clearance kicad-cli enforces, and Undo takes it back.
    #[test]
    fn kicad_cli_loads_the_edited_board_and_its_position_and_bom_exports_honour_the_attributes() {
        use eda_model::fp_edit::{FootprintAttrs, FootprintKind, PadEdit};
        if std::env::var_os("EDA_SLOW_TESTS").is_none() {
            eprintln!("skipped: slow test; set EDA_SLOW_TESTS=1 to run it");
            return;
        }
        if eda_kicad_engine::find_cli().is_none() {
            eprintln!("kicad-cli not found; skipping");
            return;
        }
        let dir = scratch("footprint_attrs_exports");
        setup(&dir);
        step(&dir, Cmd::Duplicate { ids: vec!["U1".into()] }, false, "test").unwrap();
        step(&dir, Cmd::MoveItems { ids: vec!["U3".into()], dx: Nm::ZERO, dy: mm(6.0) }, false, "test").unwrap();
        let attrs = |part: &str, a: FootprintAttrs| step(&dir, Cmd::EditBoardFootprint { part: part.into(), reference: None, value: None, fields: None, attrs: Some(a) }, false, "test").unwrap();
        attrs("U1", FootprintAttrs { kind: FootprintKind::Smd, exclude_from_pos_files: true, ..Default::default() });
        attrs("U2", FootprintAttrs { kind: FootprintKind::Smd, dnp: true, ..Default::default() });
        attrs("U3", FootprintAttrs { kind: FootprintKind::Unspecified, exclude_from_bom: true, ..Default::default() });

        // kicad-cli loads the board with every kind of edit in it.
        let clean = drc_counts(&dir);
        assert_eq!(clean.get("clearance").copied().unwrap_or(0), 0, "{clean:?}");

        let read = |reply: serde_json::Value| -> String {
            assert_eq!(reply["ok"], true, "{reply}");
            let file = reply["files"][0].as_str().unwrap_or_else(|| panic!("no file in {reply}")).to_string();
            std::fs::read_to_string(dir.join(file)).unwrap()
        };
        let pos = |body: serde_json::Value| read(crate::fab_api::pos(&dir, body.to_string().as_bytes()));
        let has = |text: &str, r: &str| text.contains(&format!("\"{r}\""));

        let all = pos(serde_json::json!({ "format": "csv" }));
        assert!(!has(&all, "U1") && has(&all, "U2") && has(&all, "U3"), "U1 is excluded from the position files:\n{all}");
        let no_dnp = pos(serde_json::json!({ "format": "csv", "exclude_dnp": true }));
        assert!(!has(&no_dnp, "U1") && !has(&no_dnp, "U2") && has(&no_dnp, "U3"), "Do Not Populate leaves U2 out when asked:\n{no_dnp}");
        let smd = pos(serde_json::json!({ "format": "csv", "smd_only": true }));
        assert!(!has(&smd, "U1") && has(&smd, "U2") && !has(&smd, "U3"), "only an SMD footprint is listed with smd_only (U3 is of no type):\n{smd}");

        let bom = read(crate::fab_api::bom(&dir));
        assert!(bom.contains("U1") && !bom.contains("U2") && !bom.contains("U3"), "the BOM has neither the DNP footprint nor the one excluded from it:\n{bom}");

        // A pad's clearance override (the zone overlay's: a pad has one clearance) is the clearance kicad-cli enforces between pad 1 and pad 2 of
        // U2 (1.2 mm apart); and a pad edit of ours beside it (a solder mask margin) is written with it, on the same pad line.
        let mut pad = PadEdit::none("1", 1);
        pad.solder_mask_margin = Some(mm(0.05));
        step(&dir, Cmd::EditBoardPad { part: "U2".into(), edit: pad }, false, "test").unwrap();
        step(&dir, Cmd::SetPadZoneOverrides { part: "U2".into(), pad: "1".into(), zone_connection: None, thermal_gap: None, thermal_spoke_width: None, thermal_spoke_angle_mdeg: None, clearance: Some(mm(3.0)) }, false, "test").unwrap();
        {
            let (_, design, model) = load(&dir).unwrap();
            let text = eda_kicad::export_kicad_pcb(&design, &model, &eda_kicad::ExportMeta { date: "2026-01-01", title: "t" }).unwrap();
            assert!(text.contains("(solder_mask_margin 0.05) (clearance 3)"), "one pad line carries the margin of the pad edit and the clearance of the zone overrides, in KiCad's order");
        }
        let tight = drc_counts(&dir);
        assert!(tight.get("clearance").copied().unwrap_or(0) > 0, "a 3 mm override on a pad 1.2 mm from the next: {tight:?}");
        undo(&dir, "test", Some(Domain::Pcb)).unwrap();
        assert_eq!(drc_counts(&dir).get("clearance").copied().unwrap_or(0), 0, "Undo takes the override back");
        undo(&dir, "test", Some(Domain::Pcb)).unwrap();
    }

    /// A grid array of a footprint is one command and so one undo step: the copies are parts of the board for the gates and the
    /// writer, on the original's nets, with the next free references; Undo takes every copy back at once.
    #[test]
    fn an_array_of_a_footprint_is_one_undo_step_and_its_copies_are_parts_of_the_board() {
        let dir = scratch("array_footprint");
        setup(&dir);
        let geometry = eda_ops::ArrayGeometry::Grid { nx: 2, ny: 2, dx: Nm::ZERO, dy: Nm::ZERO, offset_x: Nm::ZERO, offset_y: Nm::ZERO, centred: false, stagger: 0, stagger_rows: true, horizontal_then_vertical: true, reverse_alternate: false };
        // a zero spacing is the dialog's refusal; a real one
        let bad = step(&dir, Cmd::CreateArray { ids: vec!["U1".into()], geometry, arrange: false, reannotate: true, group_positions: Default::default() }, false, "test");
        assert!(bad.is_err(), "horizontal delta of zero with 2 objects");
        let geometry = eda_ops::ArrayGeometry::Grid { nx: 2, ny: 2, dx: mm(3.0), dy: mm(4.0), offset_x: Nm::ZERO, offset_y: Nm::ZERO, centred: false, stagger: 0, stagger_rows: true, horizontal_then_vertical: true, reverse_alternate: false };
        let msg = step(&dir, Cmd::CreateArray { ids: vec!["U1".into()], geometry, arrange: false, reannotate: true, group_positions: Default::default() }, false, "test").unwrap();
        assert!(msg.contains("5/5 placed"), "three copies join the two parts: {msg}");
        let (_, design, model) = load(&dir).unwrap();
        let refs: Vec<String> = design.placement.as_ref().unwrap().footprints.iter().map(|f| f.id.clone()).collect();
        assert_eq!(refs, ["U1", "U2", "U3", "U4", "U5"]);
        let at = |r: &str| design.placement.as_ref().unwrap().footprints.iter().find(|f| f.id == r).unwrap().at;
        assert_eq!((at("U3"), at("U4"), at("U5")), (Point { x: at("U1").x + mm(3.0), y: at("U1").y }, Point { x: at("U1").x, y: at("U1").y + mm(4.0) }, Point { x: at("U1").x + mm(3.0), y: at("U1").y + mm(4.0) }));
        let on = |net: &str| model.nets.iter().find(|n| n.name == net).unwrap().pins.clone();
        assert!(on("GND").contains(&"U5.1".to_string()) && on("VCC").contains(&"U5.2".to_string()), "the copies are on U1's nets: {:?}", model.nets);
        let pcb = eda_kicad::export_kicad_pcb(&design, &model, &eda_kicad::ExportMeta { date: "2026-01-01", title: "t" }).unwrap();
        for r in ["U3", "U4", "U5"] {
            assert!(pcb.contains(&format!("(property \"Reference\" \"{r}\"")), "{r} is in the file kicad-cli reads");
        }
        undo(&dir, "test", Some(Domain::Pcb)).unwrap();
        let (_, back, model) = load(&dir).unwrap();
        assert_eq!(back.placement.as_ref().unwrap().footprints.len(), 2);
        assert!(model.part("U3").is_none() && back.drawings.as_ref().map_or(true, |d| d.board_parts.is_empty()), "one undo takes every copy away");
    }

    /// Pad Properties' and Footprint Properties' zone connection reach the fill kicad-cli makes of the derived `.kicad_pcb` (Fill All Zones, the only filler there is), and
    /// Undo takes each edit back: a GND pour thermal-relieves U1's GND pad, a solid connection floods it, the pad's own choice beats its footprint's (slow tier).
    #[test]
    fn a_pads_zone_connection_changes_the_fill_and_undo_takes_it_back() {
        if std::env::var_os("EDA_SLOW_TESTS").is_none() {
            eprintln!("skipped: slow test; set EDA_SLOW_TESTS=1 to run it");
            return;
        }
        if eda_kicad_engine::find_cli().is_none() {
            eprintln!("kicad-cli not found; skipping");
            return;
        }
        let dir = scratch("pad_zone_connection");
        setup(&dir);
        let outline = vec![Point { x: mm(1.0), y: mm(1.0) }, Point { x: mm(19.0), y: mm(1.0) }, Point { x: mm(19.0), y: mm(19.0) }, Point { x: mm(1.0), y: mm(19.0) }];
        step(&dir, Cmd::AddZone { net: "GND".into(), layer: "F.Cu".into(), outline }, false, "test").unwrap();
        // The area of the pour after kicad-cli has filled the board as it is now.
        let area = |dir: &Path| -> f64 {
            let done = crate::fill_api::refill(dir, None);
            assert_eq!(done["ok"], true, "{done}");
            let (_, design, _) = load(dir).unwrap();
            let copper = crate::fill_api::cached(dir).expect("kicad-cli's fill").copper(&design);
            copper.zones.values().map(|f| f.area()).sum()
        };
        let relieved = area(&dir);
        assert!(relieved > 100_000_000.0, "the pour has a fill: {relieved}");
        let set = |c: Option<eda_model::ir::PadConnection>| Cmd::SetPadZoneOverrides { part: "U1".into(), pad: "1".into(), zone_connection: c, thermal_gap: None, thermal_spoke_width: None, thermal_spoke_angle_mdeg: None, clearance: None };

        step(&dir, set(Some(eda_model::ir::PadConnection::Full)), false, "ui").unwrap();
        let solid = area(&dir);
        assert!(solid > relieved + 100_000.0, "a solid connection floods the pad's relief gap: {solid} against {relieved}");
        undo(&dir, "test", Some(Domain::Pcb)).unwrap();
        assert!((area(&dir) - relieved).abs() < 1_000.0, "Undo takes the edit back");

        // the footprint says solid, the pad (its own choice) says thermal: the pad wins
        step(&dir, Cmd::SetFootprintZoneConnection { part: "U1".into(), zone_connection: Some(eda_model::ir::PadConnection::Full), clearance: None }, false, "ui").unwrap();
        assert!(area(&dir) > relieved + 100_000.0, "the footprint's solid connection reaches its pad");
        step(&dir, set(Some(eda_model::ir::PadConnection::Thermal)), false, "ui").unwrap();
        assert!((area(&dir) - relieved).abs() < 1_000.0, "the pad's own thermal relief beats its footprint's solid one");
    }

    /// A board whose sheet is drawn in KiCad's frame (a symbol at its library origin): R1, two pins, each on a wire to a label (`A` above it, `B` below),
    /// and U2, a two-unit part with two pins in each unit, every pin on a wire to a label of its own (`L1`..`L4`). The intent has each pin on a net of its own.
    fn setup_pin_swap_board(dir: &Path) {
        let pin = |n: &str| Pin { number: n.into(), name: None, kind: PinKind::Passive };
        let part = |r: &str, pins: &[&str], symbol: &str| Part { reference: r.into(), mpn: None, lcsc: None, value: None, package: None, footprint: None, symbol: Some(symbol.into()), pins: pins.iter().map(|n| pin(n)).collect(), body_nm: None, datasheet: None, edge: None };
        let lib_pin = |n: &str, y: f64, unit: u32| eda_model::LibPin { number: n.into(), name: String::new(), electrical_type: "passive".into(), shape: "line".into(), at: eda_model::symbol::SPoint::new(0.0, y), angle_deg: 0.0, length_mm: 2.54, unit, hidden: false };
        let lib = |id: &str, units: u32, pins: Vec<eda_model::LibPin>| eda_model::LibSymbol { connectivity: Default::default(),
            lib_id: id.into(),
            graphics: vec![],
            pins,
            power: false,
            in_bom: true,
            on_board: true,
            datasheet: String::new(),
            description: String::new(),
            reference_prefix: "U".into(),
            unit_count: units,
            pin_names_hidden: false,
            pin_numbers_hidden: false,
            pin_name_offset_mm: 0.508,
            alternate: None,
        };
        let model = ConstraintModel {
            parts: vec![part("R1", &["1", "2"], "TEST:R2"), part("U2", &["1", "2", "3", "4"], "TEST:DUAL")],
            nets: ["R1.1", "R1.2", "U2.1", "U2.2", "U2.3", "U2.4"].iter().enumerate().map(|(i, p)| Net { name: format!("N{}", i + 1), pins: vec![p.to_string()] }).collect(),
            symbols: vec![lib("TEST:R2", 1, vec![lib_pin("1", 2.54, 1), lib_pin("2", -2.54, 1)]), lib("TEST:DUAL", 2000, vec![lib_pin("1", 2.54, 1), lib_pin("2", -2.54, 1), lib_pin("3", 2.54, 2000), lib_pin("4", -2.54, 2000)])],
            ..Default::default()
        };
        let intent_path = dir.join("intent.yaml");
        std::fs::write(&intent_path, serde_yaml::to_string(&model).unwrap()).unwrap();

        let pt = |x: Nm, y: Nm| Point { x, y };
        let sym = |id: &str, lib_id: &str, unit: u32, at: Point| eda_model::ir::SymbolInstance { id: id.into(), at, rot: 0, mirrored: false, mirror_y: false, lib_id: lib_id.into(), unit, value: String::new(), footprint: String::new(), datasheet: String::new(), dnp: false, exclude_from_bom: false, exclude_from_board: false, exclude_from_sim: false, no_footprint: false };
        let mut sch = eda_model::ir::SchematicSection { symbols: vec![sym("R1", "TEST:R2", 1, pt(mm(20.0), mm(20.0))), sym("U2", "TEST:DUAL", 1, pt(mm(60.0), mm(20.0))), sym("U2", "TEST:DUAL", 2000, pt(mm(100.0), mm(20.0)))], imported_from_kicad: true, ..Default::default() };
        // a pin is 2.54 mm above or below its symbol's origin: a wire 10 mm further out to a label
        let mut wire_to_label = |tip: Point, up: bool, label: &str| {
            let end = pt(tip.x, tip.y + if up { mm(-10.0) } else { mm(10.0) });
            sch.wires.push(eda_model::ir::Wire { id: format!("wire_{label}"), net: label.into(), pins: vec![], pts: vec![tip, end], bus: false });
            sch.labels.push(eda_model::ir::NetLabel { id: format!("lbl_{label}"), net: label.into(), at: end, kind: eda_model::ir::LabelKind::Local });
        };
        wire_to_label(pt(mm(20.0), mm(17.46)), true, "A");
        wire_to_label(pt(mm(20.0), mm(22.54)), false, "B");
        wire_to_label(pt(mm(60.0), mm(17.46)), true, "L1");
        wire_to_label(pt(mm(60.0), mm(22.54)), false, "L2");
        wire_to_label(pt(mm(100.0), mm(17.46)), true, "L3");
        wire_to_label(pt(mm(100.0), mm(22.54)), false, "L4");
        sch.assign_missing_ids();
        let design = Design {
            footprint_library: None, sheet_contents: None, bus_aliases: vec![], symbol_library: None,
            schema: eda_model::ir::SCHEMA_VERSION,
            provenance: Provenance { engine_version: "t".into(), intent_hash: "x".into(), seed: 0, stage_hashes: vec![] },
            schematic: Some(sch),
            nets: None,
            placement: Some(PlacementSection { outline: vec![], footprints: vec![], modules: vec![] }),
            routing: None,
            drawings: None,
        };
        save(dir, &design).unwrap();
        let meta = Meta { intent: intent_path.display().to_string(), snap_nm: mm(0.1), spacing_nm: mm(0.3) };
        std::fs::write(meta_path(dir), serde_json::to_string_pretty(&meta).unwrap()).unwrap();
    }

    /// The pins of a hierarchical sheet, taken one by one -- moved along the border, edited, swapped with another pin of the sheet and deleted -- each make exactly one undo
    /// step, and one Undo puts the sheet and the net list back exactly.
    #[test]
    fn every_sheet_pin_verb_is_one_undo_step() {
        use eda_ops::sch_edit::SchCmd as V;
        use eda_ops::sch_move::SchMoveCmd as M;
        let dir = scratch("sch_sheet_pin_undo");
        setup_schematic(&dir);
        let (_, mut design, _) = load(&dir).unwrap();
        {
            let sch = design.schematic.as_mut().unwrap();
            let pt = |x: Nm, y: Nm| Point { x, y };
            let pin = |id: &str, name: &str, at: Point| eda_model::ir::SheetPin { id: id.into(), name: name.into(), shape: eda_model::ir::LabelShape::Input, at };
            // a sheet 20 x 10 mm at (90, 10) mm with a pin on its left border (to a wire and a label) and one on its right border
            sch.sheets.push(eda_model::ir::SheetInstance { id: "sheet_a".into(), name: "Sub".into(), file: "sub.kicad_sch".into(), at: pt(mm(90.0), mm(10.0)), size: (mm(20.0), mm(10.0)), pins: vec![pin("shpin_in", "IN", pt(mm(90.0), mm(15.0))), pin("shpin_out", "OUT", pt(mm(110.0), mm(14.0)))], page: String::new() });
            sch.wires.push(eda_model::ir::Wire { id: "wire_in".into(), net: "N1".into(), pins: vec![], pts: vec![pt(mm(80.0), mm(15.0)), pt(mm(90.0), mm(15.0))], bus: false });
            sch.labels.push(eda_model::ir::NetLabel { id: "lbl_in".into(), net: "N1".into(), at: pt(mm(80.0), mm(15.0)), kind: eda_model::ir::LabelKind::Local });
            sch.assign_missing_ids();
        }
        design.sheet_contents = Some([("sub.kicad_sch".to_string(), eda_model::ir::SchematicSection::default())].into_iter().collect());
        save(&dir, &design).unwrap();
        let sheet_of = |d: &Design| serde_json::to_value((d.schematic.as_ref().unwrap(), &d.sheet_contents, &d.nets)).unwrap();
        let start = sheet_of(&load(&dir).unwrap().1);
        let on_sheet = |cmd: Cmd| Cmd::OnSheet { sheet: String::new(), cmd: Box::new(cmd) };
        let commands = vec![
            // along the border, and across to the other one
            Cmd::SchMove(M::Move { ids: vec!["shpin_in".into()], dx: Nm::ZERO, dy: mm(3.0), turns: Vec::new(), about: None }),
            Cmd::SchMove(M::Move { ids: vec!["shpin_in".into()], dx: mm(18.0), dy: mm(2.0), turns: Vec::new(), about: None }),
            Cmd::SchMove(M::Drag { ids: vec!["shpin_in".into()], vertices: Default::default(), dx: Nm::ZERO, dy: mm(2.0), ortho: true, grid: Nm::ZERO, turns: Vec::new(), about: None }),
            Cmd::SchEdit(V::EditSheetPin { id: "shpin_in".into(), name: Some("SDA".into()), shape: Some(eda_model::ir::LabelShape::Bidirectional), at: None, size_nm: None, bold: None, italic: None }),
            Cmd::SwapSchItems { a: "shpin_in".into(), b: "shpin_out".into() },
            Cmd::SchEdit(V::DeleteSheetPin { id: "shpin_out".into() }),
            // the sheet point editor's drag of the left side (UI-LEFT-3 S3-2): the pin and its wire follow
            Cmd::SchEdit(V::ResizeSheet { id: "sheet_a".into(), at: Point { x: mm(85.0), y: mm(10.0) }, width_nm: mm(25.0), height_nm: mm(10.0) }),
            // a wire's end put on its start: set, then deleted by the commit's clean-up (`SCHEMATIC::CleanUp`); one Undo brings it back
            Cmd::SchEdit(V::SetLineEnds { id: "wire_in".into(), start: None, end: Some(Point { x: mm(80.0), y: mm(15.0) }) }),
        ];
        for cmd in commands {
            step(&dir, on_sheet(cmd.clone()), false, "test").unwrap_or_else(|e| panic!("{cmd:?}: {}", reasons(&e)));
            assert_ne!(sheet_of(&load(&dir).unwrap().1), start, "{cmd:?} changed nothing");
            undo(&dir, "test", Some(Domain::Schematic)).unwrap_or_else(|e| panic!("{cmd:?}: {}", reasons(&e)));
            assert_eq!(sheet_of(&load(&dir).unwrap().1), start, "one Undo puts the sheet back exactly after {cmd:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The five group verbs, and a move, a turn, a mirror and a delete of a group, each make exactly one undo step on the sheet, and one Undo puts the sheet back exactly
    /// -- the groups with it (`SCH_COMMIT` keeps the group in the same commit as its members).
    #[test]
    fn every_schematic_group_verb_is_one_undo_step_and_the_tree_survives_the_edits() {
        use eda_ops::sch_edit::SchCmd as V;
        use eda_ops::sch_move::SchMoveCmd as M;
        let dir = scratch("sch_group_undo");
        setup_schematic(&dir);
        let (_, mut design, _) = load(&dir).unwrap();
        {
            let sch = design.schematic.as_mut().unwrap();
            let pt = |x: Nm, y: Nm| Point { x, y };
            sch.texts.push(eda_model::ir::SchematicText { id: "txt_a".into(), content: "a".into(), at: pt(mm(15.0), mm(30.0)), angle: 0, size_nm: mm(1.27) });
            sch.texts.push(eda_model::ir::SchematicText { id: "txt_b".into(), content: "b".into(), at: pt(mm(25.0), mm(30.0)), angle: 0, size_nm: mm(1.27) });
            sch.assign_missing_ids();
            // inner = {R1, R2}, outer = {inner, txt_a}
            sch.extras.groups = vec![
                eda_model::ir::Group { id: "grp_inner".into(), name: "pair".into(), member_ids: vec!["R1".into(), "R2".into()], design_block: String::new() },
                eda_model::ir::Group { id: "grp_outer".into(), name: "all".into(), member_ids: vec!["grp_inner".into(), "txt_a".into()], design_block: String::new() },
            ];
        }
        save(&dir, &design).unwrap();
        let ids = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let sheet_of = |d: &Design| serde_json::to_value(d.schematic.as_ref().unwrap()).unwrap();
        let on_sheet = |cmd: Cmd| Cmd::OnSheet { sheet: String::new(), cmd: Box::new(cmd) };
        let start = sheet_of(&load(&dir).unwrap().1);
        let commands = vec![
            Cmd::SchEdit(V::Group { ids: ids(&["grp_outer", "txt_b"]) }),
            Cmd::SchEdit(V::Ungroup { ids: ids(&["grp_outer"]) }),
            Cmd::SchEdit(V::AddToGroup { group_id: "grp_inner".into(), ids: ids(&["txt_b"]) }),
            Cmd::SchEdit(V::RemoveFromGroup { ids: ids(&["txt_a"]) }),
            Cmd::SchEdit(V::EditGroup { id: "grp_outer".into(), name: "renamed".into(), member_ids: ids(&["grp_inner", "txt_b"]), design_block: None }),
            Cmd::SchMove(M::Move { ids: ids(&["grp_outer"]), dx: mm(2.54), dy: Nm::ZERO, turns: Vec::new(), about: None }),
            Cmd::SchMove(M::Rotate { ids: ids(&["grp_outer"]), vertices: Default::default(), ccw: true, about: None, grid: Nm::ZERO }),
            Cmd::SchMove(M::Mirror { ids: ids(&["grp_outer"]), vertices: Default::default(), vertical: false, about: None, grid: Nm::ZERO }),
            Cmd::DeleteSchText { id: "txt_a".into() },
        ];
        for cmd in commands {
            step(&dir, on_sheet(cmd.clone()), false, "test").unwrap_or_else(|e| panic!("{cmd:?}: {}", reasons(&e)));
            assert_ne!(sheet_of(&load(&dir).unwrap().1), start, "{cmd:?} changed nothing");
            undo(&dir, "test", Some(Domain::Schematic)).unwrap_or_else(|e| panic!("{cmd:?}: {}", reasons(&e)));
            assert_eq!(sheet_of(&load(&dir).unwrap().1), start, "one Undo puts the sheet and its groups back exactly after {cmd:?}");
        }
        // the move really took the whole tree: R1, R2 and txt_a are 2.54 mm further right; txt_b, in no group, is where it was
        step(&dir, on_sheet(Cmd::SchMove(M::Move { ids: ids(&["grp_outer"]), dx: mm(2.54), dy: Nm::ZERO, turns: Vec::new(), about: None })), false, "test").unwrap();
        let d = load(&dir).unwrap().1;
        let sch = d.schematic.as_ref().unwrap();
        assert_eq!(sch.symbols.iter().find(|s| s.id == "R1").unwrap().at.x, mm(12.54));
        assert_eq!(sch.symbols.iter().find(|s| s.id == "R2").unwrap().at.x, mm(22.54));
        assert_eq!(sch.texts.iter().find(|t| t.id == "txt_a").unwrap().at.x, mm(17.54));
        assert_eq!(sch.texts.iter().find(|t| t.id == "txt_b").unwrap().at.x, mm(25.0));
        assert_eq!(sch.extras.groups.len(), 2, "the tree is still the tree");
        // the studio's sheet carries the groups
        let json = crate::studio::schematic_json_of(&d, &load(&dir).unwrap().2, "");
        assert_eq!(json["groups"].as_array().map(Vec::len), Some(2));
        assert_eq!(json["groups"][0]["name"], "pair");
        // a refused one is no step at all
        undo(&dir, "test", Some(Domain::Schematic)).unwrap();
        let e = step(&dir, on_sheet(Cmd::SchEdit(V::Group { ids: ids(&["R1"]) })), false, "test").unwrap_err();
        assert!(reasons(&e).contains("at least two"), "{}", reasons(&e));
        assert_eq!(sheet_of(&load(&dir).unwrap().1), start);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Each Pin Helper (a wire stub, a no-connect, a local, a hierarchical and a global label on a pin) makes exactly one undo step on the sheet, and one Undo puts it back exactly; a
    /// helper that would change nothing is refused and is no step at all.
    #[test]
    fn every_pin_helper_is_one_undo_step() {
        use eda_ops::sch_edit::SchCmd as V;
        use eda_ops::sch_pin_helpers::PinHelper as H;
        let dir = scratch("sch_pin_helper_undo");
        setup_schematic(&dir);
        let on_sheet = |cmd: Cmd| Cmd::OnSheet { sheet: String::new(), cmd: Box::new(cmd) };
        let sheet_of = |d: &Design| serde_json::to_value((d.schematic.as_ref().unwrap(), &d.nets)).unwrap();
        let start = sheet_of(&load(&dir).unwrap().1);
        for what in [H::Wire, H::NoConnect, H::NetLabel, H::HierLabel, H::GlobalLabel] {
            let cmd = Cmd::SchEdit(V::PinHelper { what, pins: vec!["pin:R1:1".into(), "pin:R2:1".into()], grid: Nm::ZERO });
            step(&dir, on_sheet(cmd.clone()), false, "test").unwrap_or_else(|e| panic!("{cmd:?}: {}", reasons(&e)));
            assert_ne!(sheet_of(&load(&dir).unwrap().1), start, "{cmd:?} changed nothing");
            undo(&dir, "test", Some(Domain::Schematic)).unwrap_or_else(|e| panic!("{cmd:?}: {}", reasons(&e)));
            assert_eq!(sheet_of(&load(&dir).unwrap().1), start, "one Undo puts the sheet back exactly after {cmd:?}");
        }
        // two labels on two pins, the text each pin's: the pins have no name, so `<reference>_<number>`
        step(&dir, on_sheet(Cmd::SchEdit(V::PinHelper { what: H::NetLabel, pins: vec!["pin:R1:1".into(), "pin:R2:1".into()], grid: Nm::ZERO })), false, "test").unwrap();
        let d = load(&dir).unwrap().1;
        let mut texts: Vec<String> = d.schematic.as_ref().unwrap().labels.iter().map(|l| l.net.clone()).collect();
        texts.sort();
        assert_eq!(texts, ["R1_1", "R2_1"]);
        // a no-connect where there is one already changes nothing: refused, and no step
        undo(&dir, "test", Some(Domain::Schematic)).unwrap();
        step(&dir, on_sheet(Cmd::SchEdit(V::PinHelper { what: H::NoConnect, pins: vec!["pin:R1:1".into()], grid: Nm::ZERO })), false, "test").unwrap();
        let e = step(&dir, on_sheet(Cmd::SchEdit(V::PinHelper { what: H::NoConnect, pins: vec!["pin:R1:1".into()], grid: Nm::ZERO })), false, "test").unwrap_err();
        assert!(reasons(&e).contains("have it already"), "{}", reasons(&e));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The verbs of a user-defined field (show it, edit its text, move, turn and mirror it, autoplace the fields, add and remove one) each make exactly one undo step on the
    /// sheet and one Undo puts it back exactly; the studio's sheet lists the field, hidden until it is shown, with the id every verb takes it by.
    #[test]
    fn every_user_field_verb_is_one_undo_step_and_the_studios_sheet_lists_the_field() {
        use eda_ops::sch_edit::SchCmd as V;
        use eda_ops::sch_move::SchMoveCmd as M;
        let dir = scratch("sch_user_field_undo");
        setup_schematic(&dir);
        let (_, mut design, _) = load(&dir).unwrap();
        // a sheet this project drew, not one read from a file: only such a sheet has places for its fields
        design.schematic.as_mut().unwrap().imported_from_kicad = false;
        design.schematic.as_mut().unwrap().user_fields.entry("R1".into()).or_default().insert("MPN".into(), "ERJ-3EKF".into());
        save(&dir, &design).unwrap();
        let field = "fld:R1:MPN".to_string();
        let on_sheet = |cmd: Cmd| Cmd::OnSheet { sheet: String::new(), cmd: Box::new(cmd) };
        let edit = |f: &dyn Fn(&mut Option<String>, &mut Option<bool>)| {
            let (mut text, mut visible) = (None, None);
            f(&mut text, &mut visible);
            Cmd::SchEdit(V::EditField { id: "fld:R1:MPN".into(), text, at: None, vertical: None, h: None, v: None, size_nm: None, bold: None, italic: None, visible, name_shown: None, allow_autoplace: None, local_at: None, local_vertical: None, keep_autoplaced: false })
        };
        let sheet_of = |d: &Design| serde_json::to_value((d.schematic.as_ref().unwrap(), &d.nets)).unwrap();
        let start = sheet_of(&load(&dir).unwrap().1);

        // the studio's sheet lists it with the four standard fields, hidden
        let (_, d0, m0) = load(&dir).unwrap();
        let json = crate::studio::schematic_json_of(&d0, &m0, "");
        let r1 = json["symbols"].as_array().unwrap().iter().find(|s| s["id"] == "R1").expect("R1");
        let names: Vec<&str> = r1["fields"].as_array().unwrap().iter().filter_map(|f| f["name"].as_str()).collect();
        assert_eq!(names, ["Reference", "Value", "Footprint", "Datasheet", "MPN"]);
        let mpn = r1["fields"].as_array().unwrap().iter().find(|f| f["name"] == "MPN").unwrap();
        assert_eq!((mpn["id"].as_str(), mpn["text"].as_str(), mpn["visible"].as_bool()), (Some("fld:R1:MPN"), Some("ERJ-3EKF"), Some(false)));

        let commands = vec![
            edit(&|_, v| *v = Some(true)),
            edit(&|t, _| *t = Some("RC0603".into())),
            Cmd::SchMove(M::Move { ids: vec![field.clone()], dx: mm(2.54), dy: Nm::ZERO, turns: Vec::new(), about: None }),
            Cmd::SchMove(M::Rotate { ids: vec![field.clone()], vertices: Default::default(), ccw: true, about: None, grid: Nm::ZERO }),
            Cmd::SchMove(M::Mirror { ids: vec![field.clone()], vertical: false, vertices: Default::default(), about: None, grid: Nm::ZERO }),
            Cmd::SchEdit(V::AutoplaceFields { ids: vec!["R1".into()] }),
            Cmd::SchEdit(V::AddUserField { id: "R1".into(), name: "Maker".into(), text: "Panasonic".into() }),
            Cmd::SchEdit(V::RemoveUserField { id: "R1".into(), name: "MPN".into() }),
        ];
        for cmd in commands {
            step(&dir, on_sheet(cmd.clone()), false, "test").unwrap_or_else(|e| panic!("{cmd:?}: {}", reasons(&e)));
            assert_ne!(sheet_of(&load(&dir).unwrap().1), start, "{cmd:?} changed nothing");
            undo(&dir, "test", Some(Domain::Schematic)).unwrap_or_else(|e| panic!("{cmd:?}: {}", reasons(&e)));
            assert_eq!(sheet_of(&load(&dir).unwrap().1), start, "one Undo puts the sheet back exactly after {cmd:?}");
        }

        // shown, it is listed as visible, and its place is the studio's to draw
        step(&dir, on_sheet(edit(&|_, v| *v = Some(true))), false, "test").unwrap();
        let (_, d1, m1) = load(&dir).unwrap();
        let json = crate::studio::schematic_json_of(&d1, &m1, "");
        let r1 = json["symbols"].as_array().unwrap().iter().find(|s| s["id"] == "R1").unwrap();
        let mpn = r1["fields"].as_array().unwrap().iter().find(|f| f["name"] == "MPN").unwrap();
        assert_eq!(mpn["visible"], true);
        assert!(mpn["at"][0].is_number() && mpn["at"][1].is_number());
        // a refused one is no step at all
        let e = step(&dir, on_sheet(Cmd::SchEdit(V::RemoveUserField { id: "R1".into(), name: "Value".into() })), false, "test").unwrap_err();
        assert!(reasons(&e).contains("cannot be removed"), "{}", reasons(&e));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Swap Pins, Swap Pin Labels and Swap Unit Labels each make exactly one undo step, and the net list follows what they did to the drawing: the pins end up
    /// on each other's nets.
    #[test]
    fn swap_pins_and_labels_are_one_undo_step_and_the_nets_follow() {
        use eda_ops::sch_edit::SchCmd as V;
        let dir = scratch("sch_swap_pins");
        setup_pin_swap_board(&dir);
        let sheet_of = |d: &Design| serde_json::to_value((d.schematic.as_ref().unwrap(), &d.nets)).unwrap();
        // net of a pin, by what shares its net
        let mate = |model: &ConstraintModel, pin: &str| -> String { model.nets.iter().find(|n| n.pins.iter().any(|p| p == pin)).map(|n| n.name.clone()).unwrap_or_default() };
        let (_, start_design, start_model) = load(&dir).unwrap();
        // the intent's nets: each pin on its own
        assert_eq!((mate(&start_model, "R1.1"), mate(&start_model, "R1.2")), ("N1".to_string(), "N2".to_string()), "{:?}", start_model.nets);
        let start = sheet_of(&start_design);
        let ids = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let on_sheet = |cmd: V| Cmd::OnSheet { sheet: String::new(), cmd: Box::new(Cmd::SchEdit(cmd)) };

        // Swap Pins: R1's pins trade places, so pin 1 is on the wire to B
        step(&dir, on_sheet(V::SwapPins { pins: ids(&["pin:R1:1", "pin:R1:2"]) }), false, "test").unwrap_or_else(|e| panic!("{}", reasons(&e)));
        let (_, d, model) = load(&dir).unwrap();
        assert_ne!(sheet_of(&d), start);
        assert_eq!(d.schematic.as_ref().unwrap().extras.pin_swaps["R1"].len(), 2);
        assert_eq!((mate(&model, "R1.1"), mate(&model, "R1.2")), ("/B".to_string(), "/A".to_string()), "R1.1 is on the net of the wire to B now: {:?}", model.nets);
        undo(&dir, "test", Some(Domain::Schematic)).unwrap_or_else(|e| panic!("{}", reasons(&e)));
        let (_, d, model) = load(&dir).unwrap();
        assert_eq!(sheet_of(&d), start, "one Undo puts the sheet and its net list back");
        assert_eq!((mate(&model, "R1.1"), mate(&model, "R1.2")), ("N1".to_string(), "N2".to_string()));

        // Swap Pin Labels: A and B trade texts, so the pins are on each other's nets again, with the pins where they were
        step(&dir, on_sheet(V::SwapPinLabels { pins: ids(&["pin:R1:1", "pin:R1:2"]) }), false, "test").unwrap_or_else(|e| panic!("{}", reasons(&e)));
        let (_, d, model) = load(&dir).unwrap();
        let sch = d.schematic.as_ref().unwrap();
        assert_eq!(sch.labels.iter().find(|l| l.id == "lbl_A").unwrap().net, "B");
        assert!(sch.extras.pin_swaps.is_empty(), "the pins did not move");
        assert_eq!((mate(&model, "R1.1"), mate(&model, "R1.2")), ("/B".to_string(), "/A".to_string()), "{:?}", model.nets);
        undo(&dir, "test", Some(Domain::Schematic)).unwrap();
        assert_eq!(sheet_of(&load(&dir).unwrap().1), start);

        // Swap Unit Labels: the two units of U2 pass their labels along
        step(&dir, on_sheet(V::SwapUnitLabels { ids: ids(&["U2"]) }), false, "test").unwrap_or_else(|e| panic!("{}", reasons(&e)));
        let (_, d, model) = load(&dir).unwrap();
        let sch = d.schematic.as_ref().unwrap();
        let text = |id: &str| sch.labels.iter().find(|l| l.id == id).unwrap().net.clone();
        assert_eq!((text("lbl_L1"), text("lbl_L2"), text("lbl_L3"), text("lbl_L4")), ("L3".into(), "L4".into(), "L1".into(), "L2".into()));
        assert_eq!((mate(&model, "U2.1"), mate(&model, "U2.3")), ("/L3".to_string(), "/L1".to_string()), "{:?}", model.nets);
        undo(&dir, "test", Some(Domain::Schematic)).unwrap();
        assert_eq!(sheet_of(&load(&dir).unwrap().1), start);

        // a refused one is no step at all
        let e = step(&dir, on_sheet(V::SwapPins { pins: ids(&["pin:R1:1"]) }), false, "test").unwrap_err();
        assert!(reasons(&e).contains("at least two pins"), "{}", reasons(&e));
        assert_eq!(sheet_of(&load(&dir).unwrap().1), start);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A library editor's history is cleared when it loads a symbol or footprint (`ClearUndoRedoList`): its own steps go from both stacks, every other scope's stay.
    #[test]
    fn a_library_editor_clears_its_own_history_only() {
        let dir = scratch("editor_history_clear");
        setup_pin_swap_board(&dir);
        let (_, design, _) = load(&dir).unwrap();
        for tag in ["symbol_editor", "pcb", "symbol_editor", "footprint_editor", "schematic"] {
            push_snapshot_tagged(&undo_dir(&dir), &design, tag, "test").unwrap();
        }
        push_snapshot_tagged(&redo_dir(&dir), &design, "symbol_editor", "test").unwrap();
        clear_editor_history(&dir, Domain::SymbolEditor);
        assert!(pop_snapshot(&undo_dir(&dir), Some(Domain::SymbolEditor)).is_none(), "no symbol editor step is left to undo");
        assert!(pop_snapshot(&redo_dir(&dir), Some(Domain::SymbolEditor)).is_none(), "nor to redo");
        for d in [Domain::Pcb, Domain::FootprintEditor, Domain::Schematic] {
            assert!(pop_snapshot(&undo_dir(&dir), Some(d)).is_some(), "{d:?} keeps its step");
        }
        clear_editor_history(&dir, Domain::Pcb);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A symbol moved with M off the wires on its pins leaves their nets, and one dragged with G keeps them (UI-LEFT-2 SS20: KiCad derives the nets from the
    /// drawing after every commit, `RecalculateConnections`; the move was taken for layout and the pin stayed on the wire's net). Mirrored, its pins trade places.
    #[test]
    fn a_symbol_moved_off_its_wires_leaves_their_nets_and_a_dragged_one_keeps_them() {
        use eda_ops::sch_move::SchMoveCmd as M;
        let dir = scratch("sch_move_nets");
        setup_pin_swap_board(&dir);
        let mate = |model: &ConstraintModel, pin: &str| -> String { model.nets.iter().find(|n| n.pins.iter().any(|p| p == pin)).map(|n| n.name.clone()).unwrap_or_default() };
        let ids = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let go = |cmd: M| step(&dir, Cmd::SchMove(cmd), false, "test").unwrap_or_else(|e| panic!("{}", reasons(&e)));
        // M: the symbol goes 5 mm right, the wires stay; both pins leave their nets
        go(M::Move { ids: ids(&["R1"]), dx: mm(5.0), dy: Nm::ZERO, turns: Vec::new(), about: None });
        let (_, _, model) = load(&dir).unwrap();
        assert_eq!((mate(&model, "R1.1"), mate(&model, "R1.2")), ("unconnected-(R1-Pad1)".to_string(), "unconnected-(R1-Pad2)".to_string()), "moved off the wires: {:?}", model.nets);
        // and back onto them: joined again
        go(M::Move { ids: ids(&["R1"]), dx: mm(-5.0), dy: Nm::ZERO, turns: Vec::new(), about: None });
        let (_, _, model) = load(&dir).unwrap();
        assert_eq!((mate(&model, "R1.1"), mate(&model, "R1.2")), ("/A".to_string(), "/B".to_string()), "moved back onto the wires: {:?}", model.nets);
        // G: the wires' ends go along, the nets stay
        go(M::Drag { ids: ids(&["R1"]), vertices: Default::default(), dx: mm(5.0), dy: Nm::ZERO, ortho: false, grid: Nm::ZERO, turns: Vec::new(), about: None });
        let (_, _, model) = load(&dir).unwrap();
        assert_eq!((mate(&model, "R1.1"), mate(&model, "R1.2")), ("/A".to_string(), "/B".to_string()), "dragged: {:?}", model.nets);
        // mirrored top to bottom about its own place: pin 1 is where pin 2 was, on the wire to B
        go(M::Mirror { ids: ids(&["R1"]), vertices: Default::default(), vertical: true, about: None, grid: Nm::ZERO });
        let (_, _, model) = load(&dir).unwrap();
        assert_eq!((mate(&model, "R1.1"), mate(&model, "R1.2")), ("/B".to_string(), "/A".to_string()), "mirrored: {:?}", model.nets);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Placing a label (with "Auto"), placing a text, Label Properties, Text Properties, and turning and mirroring a text each make exactly one undo step, and one Undo puts the
    /// sheet back exactly.
    #[test]
    fn placing_and_editing_labels_and_texts_are_one_undo_step_each() {
        use eda_ops::sch_edit::SchCmd as V;
        use eda_ops::sch_move::SchMoveCmd as M;
        let dir = scratch("sch_label_text_undo");
        setup_pin_swap_board(&dir);
        let sheet_of = |d: &Design| serde_json::to_value((d.schematic.as_ref().unwrap(), &d.nets)).unwrap();
        let on_sheet = |cmd: Cmd| Cmd::OnSheet { sheet: String::new(), cmd: Box::new(cmd) };
        let pt = |x: Nm, y: Nm| Point { x, y };
        // one step that changes the sheet in the way `after` says, and one Undo that puts it back
        let check = |cmd: Cmd, after: &dyn Fn(&Design)| {
            let start = sheet_of(&load(&dir).unwrap().1);
            step(&dir, on_sheet(cmd.clone()), false, "test").unwrap_or_else(|e| panic!("{cmd:?}: {}", reasons(&e)));
            let d = load(&dir).unwrap().1;
            assert_ne!(sheet_of(&d), start, "{cmd:?} changed nothing");
            after(&d);
            undo(&dir, "test", Some(Domain::Schematic)).unwrap_or_else(|e| panic!("{cmd:?}: {}", reasons(&e)));
            assert_eq!(sheet_of(&load(&dir).unwrap().1), start, "one Undo puts the sheet back exactly after {cmd:?}");
        };
        let global = eda_model::ir::LabelKind::Global { shape: eda_model::ir::LabelShape::Output };
        // wire A runs from R1's top pin up to (20, 7.46) mm, where the local label A is
        let place = V::PlaceLabel { net: "CLK".into(), at: pt(mm(20.0), mm(7.46)), kind: global.clone(), spin: Some(eda_model::sch_extras::LabelSpin::Left), size_nm: None, bold: None, italic: None, auto_rotate: Some(true), fields: None, intersheet_refs: None, field_looks: None };
        check(Cmd::SchEdit(place.clone()), &|d| {
            let sch = d.schematic.as_ref().unwrap();
            let l = sch.labels.iter().find(|l| l.net == "CLK").expect("the label is on the sheet");
            // "Auto" is on: the wire that ends there decides, not the spin the dialog was left on
            assert_eq!(sch.extras.label_spins.get(&l.id), Some(&eda_model::sch_extras::LabelSpin::Up));
            assert!(sch.extras.label_looks[&l.id].auto_rotate);
        });
        check(Cmd::SchEdit(V::PlaceText { content: "note".into(), at: pt(mm(50.0), mm(50.0)), angle: 0, size_nm: mm(1.27), h: None, v: None }), &|d| {
            let sch = d.schematic.as_ref().unwrap();
            let t = sch.texts.iter().find(|t| t.content == "note").expect("the text is on the sheet");
            assert_eq!(sch.extras.text_justify_of(&t.id), eda_model::sch_extras::SchTextJustify::FILE_DEFAULT);
        });
        // a refused one is no step at all
        let before = sheet_of(&load(&dir).unwrap().1);
        let e = step(&dir, on_sheet(Cmd::SchEdit(V::PlaceLabel { net: "X".into(), at: pt(Nm::ZERO, Nm::ZERO), kind: eda_model::ir::LabelKind::Local, spin: None, size_nm: None, bold: None, italic: None, auto_rotate: Some(true), fields: None, intersheet_refs: None, field_looks: None })), false, "test").unwrap_err();
        assert!(reasons(&e).contains("rotate itself"), "{}", reasons(&e));
        assert_eq!(sheet_of(&load(&dir).unwrap().1), before);

        // keep a label and a text on the sheet to edit
        step(&dir, on_sheet(Cmd::SchEdit(place)), false, "test").unwrap();
        step(&dir, on_sheet(Cmd::SchEdit(V::PlaceText { content: "note".into(), at: pt(mm(50.0), mm(50.0)), angle: 0, size_nm: mm(1.27), h: Some(eda_model::ir::TextJustify::Left), v: Some(eda_model::ir::TextVAlign::Bottom) })), false, "test").unwrap();
        let (label, text) = {
            let d = load(&dir).unwrap().1;
            let sch = d.schematic.unwrap();
            (sch.labels.iter().find(|l| l.net == "CLK").unwrap().id.clone(), sch.texts[0].id.clone())
        };
        // Label Properties with "Auto" off: the spin chosen is kept
        let l2 = label.clone();
        check(Cmd::SchEdit(V::EditLabel { id: label.clone(), text: None, shape: None, spin: Some(eda_model::sch_extras::LabelSpin::Left), size_nm: None, bold: None, italic: None, auto_rotate: Some(false), fields: None }), &move |d| {
            let sch = d.schematic.as_ref().unwrap();
            assert_eq!(sch.extras.label_spins.get(&l2), Some(&eda_model::sch_extras::LabelSpin::Left));
            assert!(!sch.extras.label_looks.contains_key(&l2));
        });
        let t2 = text.clone();
        check(Cmd::SchEdit(V::EditText { id: text.clone(), text: None, size_nm: None, angle: None, h: Some(eda_model::ir::TextJustify::Right), v: Some(eda_model::ir::TextVAlign::Top) }), &move |d| {
            let sch = d.schematic.as_ref().unwrap();
            assert_eq!(sch.extras.text_justify_of(&t2), eda_model::sch_extras::SchTextJustify { h: eda_model::ir::TextJustify::Right, v: eda_model::ir::TextVAlign::Top });
        });
        // Rotate (counter-clockwise: runs up the sheet, the justification kept) and Mirror (the text ends at its anchor)
        let t3 = text.clone();
        check(Cmd::SchMove(M::Rotate { ids: vec![text.clone()], vertices: Default::default(), ccw: true, about: None, grid: Nm::ZERO }), &move |d| {
            let sch = d.schematic.as_ref().unwrap();
            let t = sch.texts.iter().find(|t| t.id == t3).unwrap();
            assert_eq!((t.angle, sch.extras.text_justify_of(&t3)), (90_000, eda_model::sch_extras::SchTextJustify::default()));
        });
        let t4 = text.clone();
        check(Cmd::SchMove(M::Mirror { ids: vec![text.clone()], vertices: Default::default(), vertical: false, about: None, grid: Nm::ZERO }), &move |d| {
            let sch = d.schematic.as_ref().unwrap();
            assert_eq!(sch.extras.text_justify_of(&t4), eda_model::sch_extras::SchTextJustify { h: eda_model::ir::TextJustify::Right, v: eda_model::ir::TextVAlign::Bottom });
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The move preview (`POST /api/sch/move_preview`) carries the net-collision overlay of the held selection: a circle where it would join two nets, a mark where it
    /// pulls a connection apart.
    #[test]
    fn the_move_preview_carries_the_net_collision_overlay() {
        let dir = scratch("sch_move_preview_collision");
        setup_pin_swap_board(&dir);
        let (_, mut design, _) = load(&dir).unwrap();
        {
            let sch = design.schematic.as_mut().unwrap();
            // a wire that stands apart from the others, 25 mm to the right of wire A (which runs up from R1's pin 1 at x = 20 mm)
            sch.wires.push(eda_model::ir::Wire { id: "wire_h2".into(), net: "H2".into(), pins: vec![], pts: vec![Point { x: mm(45.0), y: mm(12.0) }, Point { x: mm(60.0), y: mm(12.0) }], bus: false });
            sch.assign_missing_ids();
        }
        save(&dir, &design).unwrap();
        let preview = |cmd: serde_json::Value| crate::sch_move_api::move_preview(&dir, serde_json::json!({ "sheet": "", "cmds": [cmd] }).to_string().as_bytes());
        // carried onto wire A's middle: its end makes a T there, and the two are different nets
        let v = preview(serde_json::json!({ "op": "sch_move", "verb": "move", "ids": ["wire_h2"], "dx": -25_000_000, "dy": 0 }));
        assert_eq!(v["ok"], serde_json::json!(true), "{v}");
        assert_eq!(v["net_collision"]["collisions"], serde_json::json!([{ "at": [20_000_000, 12_000_000], "radius_nm": 914_400.0 * 1.5 }]), "{v}");
        assert_eq!(v["net_collision"]["disconnections"], serde_json::json!([]));
        // short of it nothing is marked, and the patch is there all the same
        let v = preview(serde_json::json!({ "op": "sch_move", "verb": "move", "ids": ["wire_h2"], "dx": -10_000_000, "dy": 0 }));
        assert_eq!((v["net_collision"]["collisions"].clone(), v["net_collision"]["disconnections"].clone()), (serde_json::json!([]), serde_json::json!([])), "{v}");
        assert!(v["wires"].as_array().is_some_and(|w| !w.is_empty()));
        // R1 carried off its wires: a mark at each pin it left
        let v = preview(serde_json::json!({ "op": "sch_move", "verb": "move", "ids": ["R1"], "dx": 10_000_000, "dy": 0 }));
        assert_eq!(v["net_collision"]["disconnections"].as_array().map(Vec::len), Some(2), "{v}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reasons_says_a_repeated_sentence_once_with_how_many() {
        let track = |net: &str| CheckResult::fail("kicad.unknown_net", net.to_string(), format!("a track is on net {net:?}, which is not in the netlist"));
        let mut failures: Vec<CheckResult> = (0..200).map(|_| track("GND")).collect();
        failures.push(track("PA7"));
        failures.push(CheckResult::fail("one_off", "x".to_string(), "a different problem"));
        failures.push(track("GND"));
        assert_eq!(
            reasons(&failures),
            "a track is on net \"GND\", which is not in the netlist (x201); a track is on net \"PA7\", which is not in the netlist; a different problem",
            "each distinct message once, in the order first met, with the number of times it was said"
        );
        assert_eq!(reasons(&[]), "");
        assert_eq!(reasons(&[CheckResult::pass("only_a_name")]), "only_a_name", "a failure with no hint says its check name, as before");
    }
}
