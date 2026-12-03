//! Change Footprint(s), Update Footprint(s) from Library and the schematic's Footprint field followed: [`Cmd::ExchangeFootprints`].
//!
//! Ports `PCB_EDIT_FRAME::ExchangeFootprint` (`pcbnew/pcb_edit_frame.cpp` at KiCad 8303b2ad) as the three callers use it: `DIALOG_EXCHANGE_FOOTPRINTS::processFootprint`
//! (Change Footprint and Update Footprint from the dialog, with its options) and `BOARD_NETLIST_UPDATER::replaceFootprint` (Update PCB from Schematic: every option on,
//! pad positions matched). The footprint a part is on is a per-instance assignment ([`eda_model::fp_assign::FootprintAssignment`]); what the exchange does to the
//! part is:
//!
//! * the pose keeps the side, the label side, the lock and the group; with "Match pad positions" the position and the orientation move so that the pads whose number is
//!   unique land where the old ones were ([`eda_model::fp_exchange::pad_alignment`], `ComputeFootprintShift`);
//! * the pads are the new footprint's. In Change and Update Footprint each takes the net, pin name and pin type of the old pad it matches as KiCad matches them
//!   (`matchItemsBySimilarity<PAD>`, [`eda_model::fp_exchange::match_pads`]: by number, then by place and shape; UI-LEFT P21), pad by pad (UI-LEFT-3 P3-22): a pad the
//!   new footprint numbers otherwise takes the old pad's net under its own number, an unnumbered pad or one of two pads of a number on two nets keeps the net of the
//!   pad it matched as its own (`PadMaskInfo::net`, `Board::set_pad_nets`), and a new pad no old one matches is on no net, until Update PCB from Schematic; that
//!   update's own exchange gives the nets by number (`ExchangeOptions::pads_by_number`, the netlist's `updateComponentPadConnections`). A footprint
//!   that exists only on the board keeps its `pad_nets` likewise;
//! * the pad edits (`footprint_edits[].pads`) are dropped: they were edits of the old pads;
//! * the footprint's texts: the Reference and Value layouts, the library texts and the user fields follow "update/reset text layers and visibilities", "sizes and styles",
//!   "position and rotation" and "content" ([`eda_model::fp_exchange::carry_text`]); a text of the old footprint the new one has no match for is kept where it was on the board
//!   unless "remove text items if not in library footprint" is on;
//! * the fabrication attributes (`footprint_edits[].attrs`) are the new footprint's unless "update/reset fabrication attributes" is off, the footprint-level clearance, mask
//!   and paste margins and zone-connection overrides (`zone_overrides`, `footprint_extras`, `footprint_edits[].solder_paste_*`) go with "update/reset clearance overrides",
//!   the 3D models and the Extruded 3D Body with "update/reset 3D models";
//! * what the board file said of the footprint (`footprint_extras`, [`exchanged_record`]): the uuid, the sheet, the footprint filters and the component classes stay (KiCad
//!   sets them on the new footprint from the old one), the Datasheet and Description fields the file gave it stay unless "update/reset text content" is on, and the rest is
//!   the new footprint's, the library footprint's record ([`crate::fp_on_board::LibraryRecord`], made of `library_items`, UI-LEFT PP5): its pads' layer sets, die lengths
//!   and fabrication properties, its description, tags, jumper groups, private layers, margins, net ties and 3D body, its pads with no copper and its holes, its text
//!   boxes, images, points, barcodes, dimensions and tables (KiCad's `aNew` keeps its own: they are no `PCB_TEXT`, which alone the exchange carries over) -- the board's
//!   own are gone -- and its zones, which replace the old footprint's on the board;
//! * the schematic's Footprint field follows the board in Change Footprint, as the back-annotation would carry it (the two editors are one design; the symbol is not left
//!   naming a footprint the board does not have).
//!
//! The verbs do not read libraries (a command has to replay and undo the same on a machine without them): `library` carries the library copy of each footprint the command
//! needs, filled in by the studio's server (`crates/cli/src/library_place.rs`).

use eda_model::units::Nm;
use super::{Board, Cmd};
use eda_model::footprint::Footprint;
use eda_model::fp_assign::FootprintAssignment;
use eda_model::fp_compare::{FootprintOverrides, InstanceFacts, PadOverrides};
use eda_model::fp_edit::{default_reference_layout, default_value_layout, FootprintAttrs, FootprintEdit};
use super::fp_on_board::LibraryRecord;
use eda_model::fp_exchange::{carry_layout, carry_text, keep_text, match_pads, match_texts, pad_alignment, TextReset};
use eda_model::ir::{FootprintExtra, FootprintInstance, LabelSide, LibraryFootprint, Point, Side};
use eda_model::{CheckResult, ConstraintModel, Part};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

fn fail(check: &str, what: &str, msg: impl Into<String>) -> Vec<CheckResult> {
    vec![CheckResult::fail(check, what, msg.into())]
}

/// `DIALOG_EXCHANGE_FOOTPRINTS`' options, and the flags of `PCB_EDIT_FRAME::ExchangeFootprint`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExchangeOptions {
    /// "Match pad positions": move and turn the new footprint so its pads are where the old ones were.
    #[serde(default = "yes")]
    pub match_pad_positions: bool,
    /// "Remove text items if not in library footprint" (`deleteExtraTexts`).
    #[serde(default = "yes")]
    pub remove_extra_texts: bool,
    /// "Update/reset text layers and visibilities".
    #[serde(default = "yes")]
    pub reset_text_layers: bool,
    /// "Update/reset text sizes and styles".
    #[serde(default = "yes")]
    pub reset_text_effects: bool,
    /// "Update/reset text position and rotation".
    #[serde(default = "yes")]
    pub reset_text_positions: bool,
    /// "Update/reset text content".
    #[serde(default = "yes")]
    pub reset_text_content: bool,
    /// "Update/reset fabrication attributes".
    #[serde(default = "yes")]
    pub reset_fabrication_attrs: bool,
    /// "Update/reset clearance overrides".
    #[serde(default = "yes")]
    pub reset_clearance_overrides: bool,
    /// "Update/reset 3D models".
    #[serde(default = "yes")]
    pub reset_3d_models: bool,
    /// The pads' nets by number, as `BOARD_NETLIST_UPDATER::replaceFootprint`'s exchange has them once `updateComponentPadConnections` has run (Update PCB from
    /// Schematic: the netlist gives each pad its pin's net). Off, the dialogs' exchange: each new pad takes the net, pin name and pin type of the old pad it matches
    /// (`matchItemsBySimilarity<PAD>`: by number, then by place and shape; UI-LEFT P21).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pads_by_number: bool,
}

fn yes() -> bool {
    true
}

impl Default for ExchangeOptions {
    fn default() -> Self {
        Self::replace()
    }
}

impl ExchangeOptions {
    /// What `BOARD_NETLIST_UPDATER::replaceFootprint` asks of `ExchangeFootprint`: pad positions matched and every other option left at its default, on.
    pub fn replace() -> Self {
        ExchangeOptions {
            match_pad_positions: true,
            remove_extra_texts: true,
            reset_text_layers: true,
            reset_text_effects: true,
            reset_text_positions: true,
            reset_text_content: true,
            reset_fabrication_attrs: true,
            reset_clearance_overrides: true,
            reset_3d_models: true,
            pads_by_number: true,
        }
    }

    /// The Change Footprint dialog as it opens (`DIALOG_EXCHANGE_FOOTPRINTS` with `updateMode` off): the texts, the attributes, the overrides and the models are the new
    /// footprint's, extra text items are kept, pad positions are matched.
    pub fn change() -> Self {
        ExchangeOptions { remove_extra_texts: false, pads_by_number: false, ..Self::replace() }
    }

    /// The Update Footprint dialog as it opens (`updateMode` on): what the board has of texts and attributes stays, the library's clearance overrides and models are taken.
    pub fn update() -> Self {
        ExchangeOptions { remove_extra_texts: false, reset_text_layers: false, reset_text_effects: false, reset_text_positions: false, reset_text_content: false, reset_fabrication_attrs: false, pads_by_number: false, ..Self::replace() }
    }

    fn text_reset(&self) -> TextReset {
        TextReset { layers: self.reset_text_layers, effects: self.reset_text_effects, positions: self.reset_text_positions, content: self.reset_text_content }
    }
}

/// Why the footprint a symbol names is not the footprint the board has, for Update PCB from Schematic: the symbol of `reference` says `to`, the board has `from`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FootprintChange {
    pub reference: String,
    /// The footprint the board has (empty when the part has none).
    pub from: String,
    /// The footprint the symbol's Footprint field names.
    pub to: String,
    /// `FOOTPRINT::IsLocked`: Update PCB from Schematic does not change a locked footprint (`replaceFootprint`: "Cannot change %s footprint ... (footprint is locked)").
    pub locked: bool,
}

/// The name of the footprint a part is on: the footprint the intent or the board gave it, else the package a built-in footprint stands for.
pub fn footprint_name_of(part: &Part) -> String {
    part.footprint.clone().or_else(|| part.package.clone()).unwrap_or_default()
}

/// Whether `name` names the footprint `part` is on: [`footprint_name_of`], or the name the files give it (`eda_model::footprint::footprint_lib_id`: a built-in
/// `0603` is `Resistor_SMD:R_0603_1608Metric` on the board and in its symbol's Footprint field), so that a field holding what the files say is no change.
pub fn names_footprint_of(part: &Part, name: &str) -> bool {
    footprint_name_of(part) == name || eda_model::footprint::footprint_lib_id(part) == name
}

/// The parts whose symbol names another footprint than the board has (`BOARD_NETLIST_UPDATER::replaceFootprint`'s test: the netlist component's `GetFPID()` against the
/// footprint's): what Update PCB from Schematic lists and applies, and what Update Schematic from PCB would carry back. A symbol whose Footprint field is unset (its part's),
/// one excluded from the board and a part the model has none of say nothing. A symbol whose Footprint was emptied (`SymbolInstance::no_footprint`, CvPcb's Delete) on a
/// part the board has a footprint for is listed with an empty `to`: Update PCB tells it (`PCB_EDIT_FRAME::LoadFootprints`: "No footprint defined for symbol %s.") and
/// leaves the footprint on the board (`UpdateNetlist` keeps the footprint matched by reference when the component names none); Update Schematic from PCB gives the
/// symbol the board's (`BACK_ANNOTATE::applyChangelist`: "Change %s footprint assignment from '%s' to '%s'.").
pub fn pending_footprint_changes(design: &eda_model::ir::Design, model: &ConstraintModel) -> Vec<FootprintChange> {
    let mut out: Vec<FootprintChange> = Vec::new();
    let locked: BTreeSet<&str> = design.drawings.iter().flat_map(|d| d.locked_ids.iter().map(String::as_str)).collect();
    for screen in design.schematic.iter().chain(design.sheet_contents.iter().flat_map(|c| c.values())) {
        for sym in &screen.symbols {
            if sym.exclude_from_board || out.iter().any(|c| c.reference == sym.id) {
                continue;
            }
            let to = sym.footprint.trim();
            if to.is_empty() && sym.no_footprint {
                let Some(part) = model.part(&sym.id) else { continue };
                let from = eda_model::footprint::footprint_lib_id(part);
                if !from.is_empty() {
                    out.push(FootprintChange { reference: sym.id.clone(), from, to: String::new(), locked: locked.contains(sym.id.as_str()) });
                }
                continue;
            }
            if to.is_empty() {
                continue;
            }
            let Some(part) = model.part(&sym.id) else { continue };
            if !names_footprint_of(part, to) {
                let from = eda_model::footprint::footprint_lib_id(part);
                out.push(FootprintChange { reference: sym.id.clone(), from, to: to.to_string(), locked: locked.contains(sym.id.as_str()) });
            }
        }
    }
    out.sort_by(|a, b| a.reference.cmp(&b.reference));
    out
}

/// A footprint as the board has it, with what the board knows of it beyond the pads and the drawings: the thing to compare with a library's copy
/// ([`eda_model::fp_compare::footprint_differences`]).
#[derive(Debug, Clone)]
pub struct BoardFootprint {
    /// The reference the part goes by (`FOOTPRINT::GetReference`: the report's "Segment of R1 on F.SilkS differs.").
    pub reference: String,
    /// The pads with the edits laid on, the graphics, the courtyard.
    pub footprint: Footprint,
    pub attrs: FootprintAttrs,
    pub overrides: FootprintOverrides,
    pub pad_overrides: Vec<PadOverrides>,
    /// `AllowSolderMaskBridges()` and `GetNetTiePadGroups().size()` as the board's file has them (`FootprintExtra`; a footprint placed here writes none).
    pub allow_soldermask_bridges: bool,
    pub net_tie_groups: usize,
}

impl BoardFootprint {
    pub fn facts(&self) -> InstanceFacts<'_> {
        InstanceFacts { footprint: &self.footprint, reference: &self.reference, attrs: self.attrs, overrides: self.overrides.clone(), pad_overrides: self.pad_overrides.clone(), allow_soldermask_bridges: self.allow_soldermask_bridges, net_tie_groups: self.net_tie_groups }
    }
}

/// The footprint of the part `reference` as the board has it: its pads (the edits of Pad Properties laid on), the attributes in effect and the overrides it carries
/// (`footprint_extras`, `zone_overrides`, the margins of its pad edits). `None` for a part with no footprint.
pub fn board_footprint(design: &eda_model::ir::Design, model: &ConstraintModel, reference: &str) -> Option<BoardFootprint> {
    let part = model.part(reference)?;
    let footprint = model.footprint_of(part)?;
    let attrs = design.effective_attrs(reference, &footprint);
    let name = footprint_name_of(part);
    let dr = design.drawings.as_ref();
    let extra = dr.and_then(|d| d.footprint_extras.iter().find(|e| e.id == reference));
    let edit = design.footprint_edit(reference);
    let n = footprint.pads.len();
    let first = footprint.pads.first().map(|p| design.pad_zone_facts(reference, &name, 0, n, &p.number));
    // The footprint-level paste margins are kept as the file wrote them (`FootprintExtra::tokens`: the model has no field for them); a footprint whose record holds no
    // file form has them in its edit (`FootprintEdit::solder_paste_margin`, UI-LEFT P14), as the writer writes them.
    let file = extra.filter(|e| e.holds_file_form());
    // a part put on the board from the schematic has its library footprint's settings, as the writer writes them (`eda_model::footprint::library_facts_in_effect`)
    let lib = eda_model::footprint::library_facts_in_effect(extra, &footprint, &eda_model::fp_items_place::written_name(model, part)).cloned();
    let lib_settings = lib.as_ref().map(|l| &l.settings);
    let overrides = FootprintOverrides {
        clearance: first.and_then(|f| f.footprint_clearance).or(lib_settings.and_then(|l| l.clearance)),
        solder_mask_margin: extra.and_then(|e| e.solder_mask_margin).or(lib_settings.and_then(|l| l.solder_mask_margin)),
        solder_paste_margin: match file {
            Some(e) => eda_model::lib_keep::kept_mm(&e.tokens, "solder_paste_margin"),
            None => edit.and_then(|e| e.solder_paste_margin).or(lib_settings.and_then(|l| l.solder_paste_margin)),
        },
        solder_paste_margin_ratio: match file {
            Some(e) => eda_model::lib_keep::kept_number(&e.tokens, "solder_paste_margin_ratio").or_else(|| eda_model::lib_keep::kept_number(&e.tokens, "solder_paste_ratio")),
            None => edit.and_then(|e| e.solder_paste_ratio).or(lib_settings.and_then(|l| l.solder_paste_margin_ratio)),
        },
        zone_connection: first.and_then(|f| f.footprint_connection).or(lib.as_ref().and_then(|l| l.zone_connection)),
    };
    let net_tie_groups = eda_model::footprint::net_tie_pad_groups(extra, Some(&footprint)).len();
    let mut pad_overrides = Vec::new();
    for (i, pad) in footprint.pads.iter().enumerate() {
        let facts = design.pad_zone_facts(reference, &name, i, n, &pad.number);
        let pad_edit = edit.and_then(|e| e.pad(&pad.number, footprint.pads[..i].iter().filter(|p| p.number == pad.number).count() as u32 + 1));
        // The pad's own file facts (`PadMaskInfo`), when the board was read from one and the counts still agree.
        let record_pad = extra.filter(|e| e.pads.len() == n).map(|e| &e.pads[i]);
        // (a library footprint's pad, for a footprint whose record has none: the writer gives it the library pad's own paste margins where its edit sets none)
        let lib_pad = lib.as_ref().filter(|l| l.pads.len() == n).map(|l| &l.pads[i]).filter(|_| record_pad.is_none());
        let file_pad = record_pad.or(lib_pad);
        let o = PadOverrides {
            number: pad.number.clone(),
            clearance: facts.pad_clearance,
            solder_mask_margin: pad_edit.and_then(|e| e.solder_mask_margin).or_else(|| file_pad.and_then(|p| p.solder_mask_margin)),
            solder_paste_margin: pad_edit.and_then(|e| e.solder_paste_margin).or_else(|| lib_pad.and_then(|p| p.solder_paste_margin)),
            solder_paste_margin_ratio: pad_edit.and_then(|e| e.solder_paste_margin_ratio).or_else(|| lib_pad.and_then(|p| p.solder_paste_margin_ratio)),
            zone_connection: facts.connection,
            thermal_gap: facts.thermal_gap,
            thermal_spoke_width: facts.thermal_spoke_width,
            thermal_spoke_angle_mdeg: facts.thermal_spoke_angle_mdeg,
            // the pad's edit (Pad Properties on the board, UI-LEFT P3), else its file's
            pad_to_die_length: pad_edit.and_then(|e| e.die_length).filter(|l| *l != Nm::ZERO).or_else(|| file_pad.and_then(|p| eda_model::lib_keep::kept_mm(&p.tokens, "die_length")).filter(|_| pad_edit.and_then(|e| e.die_length).is_none())),
            fabrication_property: pad_edit.and_then(|e| e.property.clone()).or_else(|| file_pad.and_then(|p| eda_model::lib_keep::kept_atom(&p.tokens, "property"))).filter(|p| p != "pad_prop_none"),
            // The set the board's file has for the pad (`padNeedsUpdate`'s "%s layers differ."), from the kept facts or the defaults of its kind.
            layers: Some(eda_model::fp_compare::written_pad_layers(pad, file_pad)),
        };
        if o != (PadOverrides { number: pad.number.clone(), ..Default::default() }) {
            pad_overrides.push(o);
        }
    }
    Some(BoardFootprint {
        reference: reference.to_string(),
        footprint,
        attrs,
        overrides,
        pad_overrides,
        allow_soldermask_bridges: extra.is_some_and(|e| e.allow_soldermask_bridges) || lib.as_ref().and_then(|l| l.attributes).is_some_and(|a| a.allow_soldermask_bridges),
        net_tie_groups,
    })
}

/// Whether the kept token `token` (`FootprintExtra::tokens`, the file's form) is the `(property "<name>" ..)` of the field `name`, quoted or bare as the file had it.
fn is_property(token: &str, name: &str) -> bool {
    let Some(rest) = token.strip_prefix("(property ") else { return false };
    let quoted = format!("\"{name}\"");
    let after = rest.strip_prefix(quoted.as_str()).or_else(|| rest.strip_prefix(name));
    after.is_some_and(|r| r.starts_with(' ') || r.starts_with(')'))
}

/// Whether the kept token is one of the footprint's paste margins (`(solder_paste_margin ..)`, `(solder_paste_margin_ratio ..)` and its older spelling `(solder_paste_ratio ..)`).
fn is_paste_margin(token: &str) -> bool {
    ["(solder_paste_margin ", "(solder_paste_margin_ratio ", "(solder_paste_ratio "].iter().any(|head| token.starts_with(head))
}

/// What becomes of the board file's record of a footprint (`FootprintExtra`) when `ExchangeFootprint` puts the part on another footprint or on the library's copy of its
/// own: the new record, and the footprint's own paste margins when the record no longer holds the file's form that kept them (they go into the footprint's edit,
/// `FootprintEdit::solder_paste_margin` and `..ratio`, which the writer writes for a footprint whose record holds no file form).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ExchangedRecord {
    pub record: Option<FootprintExtra>,
    pub paste_margin: Option<Nm>,
    pub paste_ratio: Option<f64>,
}

/// The record of the footprint `reference` once it is exchanged (`PCB_EDIT_FRAME::ExchangeFootprint`, pcbnew/pcb_edit_frame.cpp at KiCad 8303b2ad): `old` is the record it
/// had, `live` whether that record's file form is still the footprint's (its `source_name` is the name the board file gives the footprint the part is on, so the writer
/// writes its tokens), `library` the new footprint's own record (the library footprint's, [`LibraryRecord`]; `None` for one the engine resolves by itself, a built-in
/// package, which has nothing of a file) and `written_name` the name the file gives the new footprint. `aNew` is the library's footprint, and KiCad sets on it from
/// `aExisting`:
///
/// * always: the uuid (`aNew->SetUuid( aExisting->m_Uuid )`), the sheet (`SetSheetfile`, `SetSheetname`), the footprint filters (`SetFilters`, the file's `ki_fp_filters`)
///   and the component class (`SetStaticComponentClass( aExisting->GetComponentClass() )`, the classes the file gave the footprint);
/// * with "update/reset clearance overrides" off: the clearance, the mask and paste margins, the zone connection and the solder mask bridges (`SetLocalClearance`,
///   `SetLocalSolderMaskMargin`, `SetLocalSolderPasteMargin`, `SetLocalSolderPasteMarginRatio`, `SetLocalZoneConnection`, `SetAllowSolderMaskBridges`);
/// * with "update/reset 3D models" off: the Extruded 3D Body (`SetExtrudedBody`) and the model files the footprint embeds (`EMBEDDED_FILE::FILE_TYPE::MODEL`);
/// * with "update/reset text content" off: the Datasheet and Description fields, which `processTextItem` gives the old text (`aDest.SetText( aSrc.GetText() )`) and a
///   footprint read from a file holds among its tokens: kept whole, with their place and look (the layer, size and position options are not applied to these two; see
///   `PARITY-pcb.md`). With it on the record holds no file form (`source_name` empty): the writer gives the footprint the symbol's fields, which are what Update PCB from
///   Schematic sets after `replaceFootprint` (`updateFootprintParameters`), and the footprint filters go with the file's form.
///
/// Everything else is the new footprint's (UI-LEFT PP5): its text boxes, images, points, barcodes, dimensions and tables (no `PCB_TEXT`: `ExchangeFootprint` carries over
/// the `PCB_TEXT` and `PCB_FIELD`s alone, every other child of `aNew` is the library's), its description, tags, jumper groups, private layers and kept items, its pads'
/// layer sets, die lengths and properties, its courtyard, holes and pads with no copper, its margins, net ties and 3D body (with the options that reset them on), its
/// gates; its zones are the caller's ([`Board::set_footprint_zones`]). The record is in the library's frame (`library_frame`: the new footprint is the library's), the
/// library's ([`FootprintExtra::from_library`]) unless the file's fields stay; `None` when nothing is left to hold. With the clearance overrides reset, the paste margins
/// returned are the library's (a footprint whose record holds no file form keeps them in its edit).
pub(crate) fn exchanged_record(old: Option<&FootprintExtra>, live: bool, reference: &str, options: &ExchangeOptions, library: Option<&LibraryRecord>, change: bool, written_name: &str) -> ExchangedRecord {
    let mut ex = match library {
        Some(lib) => FootprintExtra { id: reference.to_string(), source_name: written_name.to_string(), ..lib.record.clone() },
        None => FootprintExtra { id: reference.to_string(), library_frame: true, ..Default::default() },
    };
    // (the library's pads with no copper get uuids of the part's own: `loadFootprint` does not keep the library's)
    eda_kicad::aperture_pads::renew_record_uuids(&mut ex);
    // (a footprint with no record keeps its edit's paste margins with "update/reset clearance overrides" off: the exchange leaves the edit's)
    let reset = options.reset_clearance_overrides;
    let (mut paste_margin, mut paste_ratio) = (library.and_then(|l| l.paste_margin).filter(|_| reset), library.and_then(|l| l.paste_ratio).filter(|_| reset));
    if let Some(old) = old {
        paste_margin = None;
        paste_ratio = None;
        ex.uuid = old.uuid.clone();
        ex.sheetname = old.sheetname.clone();
        ex.sheetfile = old.sheetfile.clone();
        ex.component_classes = old.component_classes.clone();
        // a footprint with no library link that is updated stays unlinked (the update reads its own name); one changed is on the footprint it was changed to
        if !change {
            ex.unlinked_name = old.unlinked_name.clone();
        }
        let keep_overrides = !options.reset_clearance_overrides;
        if keep_overrides {
            ex.solder_mask_margin = old.solder_mask_margin;
            ex.allow_soldermask_bridges = old.allow_soldermask_bridges;
            ex.clearance = old.clearance;
            ex.zone_connection = old.zone_connection;
        }
        if !options.reset_3d_models {
            ex.extruded_body = old.extruded_body.clone();
            ex.embedded.files = old.embedded.files.iter().filter(|f| f.kind == eda_model::embedded_files::EmbeddedFileType::Model).cloned().collect();
        }
        let tokens: &[String] = if live { &old.tokens } else { &[] };
        if !options.reset_text_content && live {
            // the file's fields stay (and with them the filters and, when kept, the paste margins, which the file's form holds): the record holds a file form again, the
            // library's forms with the fields of the board's file in place of the library's
            let library_forms = ex.tokens.iter().filter(|t| !(is_property(t, "Datasheet") || is_property(t, "Description") || is_property(t, "ki_fp_filters"))).cloned();
            let kept = tokens.iter().filter(|t| is_property(t, "Datasheet") || is_property(t, "Description") || is_property(t, "ki_fp_filters") || (keep_overrides && is_paste_margin(t))).cloned();
            ex.tokens = library_forms.chain(kept).collect();
            if !keep_overrides {
                crate::pcb_props::set_paste_margin_tokens(&mut ex.tokens, library.and_then(|l| l.paste_margin), library.and_then(|l| l.paste_ratio));
            }
            ex.from_library = false;
            ex.source_name = written_name.to_string();
        } else if keep_overrides {
            paste_margin = eda_model::lib_keep::kept_mm(tokens, "solder_paste_margin");
            paste_ratio = eda_model::lib_keep::kept_number(tokens, "solder_paste_margin_ratio").or_else(|| eda_model::lib_keep::kept_number(tokens, "solder_paste_ratio"));
        } else {
            paste_margin = library.and_then(|l| l.paste_margin);
            paste_ratio = library.and_then(|l| l.paste_ratio);
        }
    }
    let empty = FootprintExtra { id: reference.to_string(), library_frame: true, ..Default::default() };
    let empty_library = FootprintExtra { id: reference.to_string(), library_frame: true, from_library: true, source_name: written_name.to_string(), ..Default::default() };
    ExchangedRecord { record: (ex != empty && ex != empty_library).then_some(ex), paste_margin, paste_ratio }
}

/// The courtyard graphics the board writes for a footprint `old` whose record is `record` and whose name in the file is `written_name`, in its definition's frame, each with
/// the uuid it is written with where that is known: the record's courtyard items while the writer writes them (on either side: `pcb::write_footprint`'s `own_courtyard` and
/// `flipped_courtyard`), each with the uuid of its text; else the footprint's own courtyard graphics (`FpArt::courtyard`) with the uuids the writer gives them
/// ([`eda_kicad::courtyard_graphic_uuid`]). (A courtyard the writer makes up from the pads or the library's outlines has no graphic to match.)
fn old_board_courtyard(record: Option<&FootprintExtra>, reference: &str, old: &Footprint, written_name: &str, side: Side) -> Vec<(eda_model::fp_art::FpShape, String)> {
    if let Some(e) = record.filter(|e| !e.courtyard_items.is_empty() && e.source_name == written_name) {
        // (each with the uuid it is written with on the footprint's side, `courtyard_items::courtyard_item_uuid`)
        return eda_kicad::courtyard_items::courtyard_item_shapes_each(e)
            .into_iter()
            .enumerate()
            .filter_map(|(k, item)| Some((item?.0, eda_kicad::courtyard_items::courtyard_item_uuid(e, reference, k, side)?)))
            .collect();
    }
    old.art.courtyard.iter().enumerate().map(|(i, s)| (s.clone(), eda_kicad::courtyard_graphic_uuid(record, reference, i))).collect()
}

/// `ExchangeFootprint`'s `matchItemsBySimilarity<BOARD_ITEM>` for the courtyard (pcb_edit_frame.cpp at KiCad 8303b2ad): each graphic of the new footprint's courtyard matched to
/// one of the old footprint's ([`eda_kicad::courtyard_items::match_courtyard_shapes`]) takes its uuid (`newItem->SetUuid( oldItem->m_Uuid )`), the others keep the new ones
/// they have. The new courtyard is the record's courtyard items while the writer writes them (their text's uuid set, a group member naming it following), else the new
/// footprint's own graphics (`child_uuids`, `crtyd:<j>`).
fn keep_matched_courtyard_uuids(record: &mut Option<FootprintExtra>, reference: &str, new: &Footprint, written_name: &str, side: Side, old: &[(eda_model::fp_art::FpShape, String)]) {
    if old.is_empty() {
        return;
    }
    let old_shapes: Vec<eda_model::fp_art::FpShape> = old.iter().map(|(s, _)| s.clone()).collect();
    let old_uuids: Vec<String> = old.iter().map(|(_, u)| u.clone()).collect();
    // (record items written on the other side than they were read for go by their `crtyd:<k>` child uuid: `courtyard_items::courtyard_item_uuid`)
    if let Some(e) = record.as_mut().filter(|e| !e.courtyard_items.is_empty() && e.source_name == written_name && e.courtyard_bottom != (side == Side::Bottom)) {
        let each = eda_kicad::courtyard_items::courtyard_item_shapes_each(e);
        let readable: Vec<usize> = (0..each.len()).filter(|&k| each[k].is_some()).collect();
        let shapes: Vec<eda_model::fp_art::FpShape> = each.into_iter().flatten().map(|(s, _)| s).collect();
        let matches: Vec<(usize, usize)> = eda_kicad::courtyard_items::match_courtyard_shapes(&old_shapes, &shapes).into_iter().map(|(i, j)| (i, readable[j])).collect();
        let current: Vec<String> = (0..e.courtyard_items.len()).map(|k| eda_kicad::courtyard_graphic_uuid(Some(e), reference, k)).collect();
        for (k, u) in courtyard_uuids_after_exchange(reference, &current, &matches, &old_uuids).into_iter().enumerate() {
            if u != current[k] {
                e.child_uuids.insert(format!("crtyd:{k}"), u);
            }
        }
        return;
    }
    if let Some(e) = record.as_mut().filter(|e| !e.courtyard_items.is_empty() && e.source_name == written_name) {
        // (the items whose text the reader reads as a shape, by their place among the items)
        let each = eda_kicad::courtyard_items::courtyard_item_shapes_each(e);
        let readable: Vec<usize> = (0..each.len()).filter(|&k| each[k].is_some()).collect();
        let shapes: Vec<eda_model::fp_art::FpShape> = each.into_iter().flatten().map(|(s, _)| s).collect();
        let matches: Vec<(usize, usize)> = eda_kicad::courtyard_items::match_courtyard_shapes(&old_shapes, &shapes).into_iter().map(|(i, j)| (i, readable[j])).collect();
        // (an item with no uuid of its own is written with none: it keeps none unless matched)
        let current: Vec<String> = e.courtyard_items.iter().map(|t| eda_kicad::aperture_pads::text_uuid(t).unwrap_or_default()).collect();
        // (the members follow their items in one pass, old uuid to new: two items that swap uuids each keep their place in a group, `ExchangeFootprint` moving the
        // group with its items)
        let mut renamed: std::collections::BTreeMap<String, String> = std::collections::BTreeMap::new();
        for (k, u) in courtyard_uuids_after_exchange(reference, &current, &matches, &old_uuids).into_iter().enumerate() {
            if u == current[k] || (current[k].is_empty() && !matches.iter().any(|(_, m)| *m == k)) {
                continue;
            }
            e.courtyard_items[k] = eda_kicad::aperture_pads::with_text_uuid(&e.courtyard_items[k], &u);
            // (a member naming a uuid two items share is the first one's -- the writer's and KiCad's reader bind it so, and `SetUuid` leaves groups alone --
            // so only that item's new uuid renames it)
            if !current[k].is_empty() && !current[..k].contains(&current[k]) {
                renamed.insert(current[k].clone(), u);
            }
        }
        for m in e.groups.iter_mut().flat_map(|g| g.members.iter_mut()) {
            if let Some(u) = m.strip_prefix("uuid:").and_then(|old| renamed.get(old)) {
                *m = format!("uuid:{u}");
            }
        }
        return;
    }
    let matches = eda_kicad::courtyard_items::match_courtyard_shapes(&old_shapes, &new.art.courtyard);
    let current: Vec<String> = (0..new.art.courtyard.len()).map(|j| eda_kicad::courtyard_graphic_uuid(record.as_ref(), reference, j)).collect();
    for (j, u) in courtyard_uuids_after_exchange(reference, &current, &matches, &old_uuids).into_iter().enumerate() {
        if u != current[j] {
            let e = record.get_or_insert_with(|| FootprintExtra { id: reference.to_string(), library_frame: true, ..Default::default() });
            e.child_uuids.insert(format!("crtyd:{j}"), u);
        }
    }
}

/// The uuid each of the new footprint's courtyard graphics is written with after `ExchangeFootprint`: a graphic matched to an old one (`matches`, `(old, new)`) takes the
/// old one's (`newItem->SetUuid( oldItem->m_Uuid )`); every other keeps the one it has (`current`) unless that is one of the old footprint's (`old`) or already given --
/// then it gets a new one (`newItem->ResetUuid()`, a fresh `KIID`), made from the reference and its place, that none of these is. So no uuid is written twice when the
/// match is not place for place (a graphic inserted, removed or reordered).
fn courtyard_uuids_after_exchange(reference: &str, current: &[String], matches: &[(usize, usize)], old: &[String]) -> Vec<String> {
    let mut out: Vec<Option<String>> = vec![None; current.len()];
    let mut taken: BTreeSet<String> = old.iter().cloned().collect();
    for &(i, k) in matches {
        out[k] = Some(old[i].clone());
    }
    for (k, u) in current.iter().enumerate() {
        if out[k].is_none() && !u.is_empty() && !taken.contains(u) && !current[..k].contains(u) {
            out[k] = Some(u.clone());
        }
        if let Some(u) = &out[k] {
            taken.insert(u.clone());
        }
    }
    for k in 0..current.len() {
        if out[k].is_none() {
            let u = (0..).map(|n| eda_kicad::uuid_from_seed(&format!("footprint:{reference}:crtyd:fresh:{k}:{n}"))).find(|u| !taken.contains(u)).unwrap();
            taken.insert(u.clone());
            out[k] = Some(u);
        }
    }
    out.into_iter().map(Option::unwrap).collect()
}

/// The name of the field a record's token is (`(property "Name" ..)`), `None` for another token.
fn property_name(token: &str) -> Option<String> {
    let rest = token.strip_prefix("(property ")?;
    match rest.strip_prefix('"') {
        Some(q) => Some(q.split('"').next()?.to_string()),
        None => rest.split([' ', ')']).next().map(str::to_string),
    }
}

/// A field other than the Reference and the Value of the old footprint as the board writes it: its name, the uuid it is written with, its text, and its layout in the
/// frame of the footprint at `pose`.
struct OldField {
    name: String,
    uuid: String,
    text: String,
    layout: eda_model::fp_edit::FieldLayout,
    pose: FootprintInstance,
}

/// `pose` as the file writes the footprint: half a turn round when it is written so (a back footprint made here, `eda_drc::board::written_half_turned`: no record, or
/// a record in the library's frame).
fn file_pose(pose: &FootprintInstance, record: Option<&FootprintExtra>) -> FootprintInstance {
    let mut p = pose.clone();
    if p.side == Side::Bottom && record.is_none_or(|e| e.library_frame) {
        p.rot = (p.rot + 180_000) % 360_000;
    }
    p
}

/// A `(property ..)` token of the record `e` of the footprint at `pose` as a field: its name, text, layout and the pose that layout is in. A board file's form
/// (`!from_library`) is in the frame the file writes the footprint in ([`file_pose`]): its angle absolute, its place relative to the footprint (parser
/// `parsePCB_TEXT_effects`: the footprint's orientation taken off the angle). A library footprint's record (`from_library`, made of its `.kicad_mod`,
/// `fp_library_record::library_on_board`) is in the library's frame -- the footprint at orientation 0 on the front -- which `ExchangeFootprint` places, flips and
/// turns as `aNew` (pcb_edit_frame.cpp 2735-2742) before it matches: read at orientation 0, flipped onto the back as a front copy's field is (`fp_editor::turned`:
/// the layer to the other side, the mirror toggled on a side-specific layer), and placed at `pose`.
fn record_field(t: &str, e: &FootprintExtra, pose: &FootprintInstance) -> Option<(String, String, eda_model::fp_edit::FieldLayout, FootprintInstance)> {
    if e.from_library {
        let (name, text, layout) = eda_kicad::footprint_property(t, Side::Top, 0)?;
        return Some((name, text, crate::fp_editor::turned(layout, pose.side), pose.clone()));
    }
    let in_file = file_pose(pose, Some(e));
    let (name, text, layout) = eda_kicad::footprint_property(t, in_file.side, in_file.rot)?;
    Some((name, text, layout, in_file))
}

/// Each field other than the Reference and the Value the board writes for the footprint `reference` at `pose` (as `pcb::write_footprint` writes them), in the order
/// it writes them, one per name: the fields of its Footprint Properties edit (`fp_fields::write_fields`, [`eda_kicad::edit_field_uuid`]); the symbol's fields a
/// footprint whose record holds no file form is given (`updateFootprintParameters`: hidden on the side's Fab layer at the footprint's origin,
/// [`eda_kicad::symbol_field_uuid`]) -- but one the symbol leaves empty that the library's record has -- and the fields its record holds as the file's text, while the
/// part is on the footprint they describe (`written_name`), but a library record's field the symbol gives text to.
fn old_fields(reference: &str, record: Option<&FootprintExtra>, written_name: &str, symbol_fields: &[(String, String)], edit_fields: &[eda_model::fp_edit::UserField], pose: &FootprintInstance) -> Vec<OldField> {
    let mut out: Vec<OldField> = Vec::new();
    let mut add = |f: OldField| {
        if !out.iter().any(|o| o.name == f.name) {
            out.push(f);
        }
    };
    let in_file = file_pose(pose, record);
    // a field of the Footprint Properties edit is written in place of the record's and the symbol's of its name (`fp_fields::write_fields`)
    for (i, f) in edit_fields.iter().enumerate() {
        add(OldField { name: f.name.clone(), uuid: eda_kicad::edit_field_uuid(record, reference, &f.name, i), text: f.text.clone(), layout: f.layout.clone(), pose: pose.clone() });
    }
    let live = record.filter(|e| e.source_name == written_name);
    let library_field = |name: &str| live.is_some_and(|e| e.from_library && e.tokens.iter().any(|t| property_name(t).as_deref() == Some(name)));
    if record.is_none_or(|e| !e.holds_file_form()) {
        let fab = if in_file.side == Side::Bottom { "B.Fab" } else { "F.Fab" };
        for (name, text) in symbol_fields {
            if !(text.is_empty() && library_field(name)) {
                let mut layout = eda_model::fp_edit::FieldLayout::new(Point { x: Nm::ZERO, y: Nm::ZERO }, fab);
                layout.visible = false;
                add(OldField { name: name.clone(), uuid: eda_kicad::symbol_field_uuid(reference, name), text: text.clone(), layout, pose: in_file.clone() });
            }
        }
    }
    if let Some(e) = live {
        for t in &e.tokens {
            let Some(name) = property_name(t) else { continue };
            let symbols = e.from_library && symbol_fields.iter().any(|(n, text)| *n == name && !text.is_empty());
            if !symbols {
                if let Some(u) = eda_kicad::aperture_pads::text_uuid(t) {
                    let (text, layout, at) = record_field(t, e, pose)
                        .map(|(_, text, layout, at)| (text, layout, at))
                        .unwrap_or_else(|| (String::new(), eda_model::fp_edit::FieldLayout::new(Point { x: Nm::ZERO, y: Nm::ZERO }, "F.Fab"), in_file.clone()));
                    add(OldField { name, uuid: u, text, layout, pose: at });
                }
            }
        }
    }
    out.retain(|f| f.name != "Reference" && f.name != "Value");
    out
}

/// `ExchangeFootprint`'s `matchItemsBySimilarity<PCB_FIELD>` (pcb_edit_frame.cpp at KiCad 8303b2ad) for the fields a record holds as the file's text (the Datasheet, the
/// Description, the user fields; never the Reference or the Value, which `ExchangeFootprint` gives the old uuids itself): each field of the new record (written under
/// `written_name`, the footprint at `pose`) matched to one of the old footprint's ([`old_fields`]) by `PCB_FIELD::Similarity`
/// ([`eda_model::fp_exchange::field_similarity`]: a mandatory field the one of its id, a user field the one of its name, else the most alike in look, place and text)
/// takes its uuid (`newField->SetUuid( oldField->m_Uuid )`); a property KiCad's reader makes no field of (`ki_fp_filters`, the legacy `Footprint`, ..) goes by its name.
/// An old field the board still writes under its own name after the exchange (`kept`: a field of the footprint's edit that stays, a symbol's field) keeps its uuid
/// and matches only a field of its name: KiCad's footprint holds no field of that name any more once it matched another (the old field is not carried over), here
/// it is written again. (The exchange does not yet put the library footprint's user fields on the board -- dog-board-todo -- so a new record holds the Datasheet,
/// the Description and the filters only, and a field of another name has nothing to match yet.)
fn keep_matched_field_uuids(record: &mut Option<FootprintExtra>, written_name: &str, old: &[OldField], pose: &FootprintInstance, kept: &BTreeSet<String>) {
    let Some(e) = record.as_mut().filter(|e| e.source_name == written_name) else { return };
    // (the record's fields: their place among its tokens, name, uuid, text, layout and the pose it is in)
    let new: Vec<(usize, String, String, String, eda_model::fp_edit::FieldLayout, FootprintInstance)> = e
        .tokens
        .iter()
        .enumerate()
        .filter_map(|(k, t)| {
            let name = property_name(t).filter(|n| n != "Reference" && n != "Value")?;
            let (_, text, layout, at) = record_field(t, e, pose)?;
            Some((k, name, eda_kicad::aperture_pads::text_uuid(t).unwrap_or_default(), text, layout, at))
        })
        .collect();
    fn item(f: &OldField) -> eda_model::fp_exchange::FieldItem<'_> {
        eda_model::fp_exchange::FieldItem { name: &f.name, uuid: &f.uuid, text: &f.text, layout: &f.layout, pose: &f.pose }
    }
    let matches = eda_model::fp_exchange::match_by_similarity(old.len(), new.len(), |i, j| {
        let (_, name, uuid, text, layout, at) = &new[j];
        // (a property KiCad's reader makes no field of -- the footprint filters, the legacy Footprint field and symbol properties -- goes by its name)
        let no_field = |n: &str| matches!(n, "ki_fp_filters" | "Footprint" | "ki_keywords" | "ki_locked" | "ki_description" | "Sheetfile" | "Sheet file" | "Sheetname" | "Sheet name");
        if no_field(&old[i].name) || no_field(name) {
            return if old[i].name == *name { 1.0 } else { 0.0 };
        }
        if kept.contains(&old[i].name) && old[i].name != *name {
            return 0.0;
        }
        eda_model::fp_exchange::field_similarity(&item(&old[i]), &eda_model::fp_exchange::FieldItem { name, uuid, text, layout, pose: at })
    });
    for (i, j) in matches {
        let k = new[j].0;
        e.tokens[k] = eda_kicad::aperture_pads::with_text_uuid(&e.tokens[k], &old[i].uuid);
    }
}

impl Board<'_> {
    /// The library copy of footprint `name` for an exchange: the Footprint Editor's entry for it (where the footprint was edited, the project's library is the one that
    /// has the newest copy), else the one the command carries, and -- when the footprint is changed to another (`update` off) -- one the model already knows by that name
    /// (another part's, a built-in package).
    fn footprint_to_put(&self, name: &str, part: &Part, library: &BTreeMap<String, Footprint>, update: bool) -> Option<Footprint> {
        // (an entry's pads with no copper are the record's, as the board's reader of the library file leaves them out: `fp_on_board::with_copper_pads_only`)
        let mut found = self.editor_entry(name, part, update).map(|e| crate::fp_on_board::with_copper_pads_only(e).to_engine_footprint()).or_else(|| library.get(name).cloned());
        if found.is_none() && !update {
            let probe = Part { reference: part.reference.clone(), mpn: None, lcsc: None, value: part.value.clone(), package: None, footprint: Some(name.to_string()), symbol: None, datasheet: None, pins: vec![], body_nm: None, edge: None };
            found = self.model.footprint_of(&probe);
        }
        found.map(|mut f| {
            f.name = name.to_string();
            f
        })
    }

    /// The Footprint Editor's entry for footprint `name`; for an update, also the one under the name the part goes by (an entry the editor made of a built-in `0603`).
    fn editor_entry(&self, name: &str, part: &Part, update: bool) -> Option<&LibraryFootprint> {
        let lib = self.design.footprint_library.as_ref()?;
        lib.by_name(name).or_else(|| update.then(|| lib.by_name(&footprint_name_of(part))).flatten())
    }

    /// The library copy of footprint `name` as the Footprint Editor reads it, for what the engine's footprint does not carry (the same copy as [`Self::footprint_to_put`]'s:
    /// the Footprint Editor's entry, else the one the command carries); none for a footprint the model resolves by itself (a built-in package has none).
    fn library_to_put(&self, name: &str, part: &Part, library_items: &BTreeMap<String, LibraryFootprint>, update: bool) -> Option<LibraryFootprint> {
        match self.editor_entry(name, part, update) {
            Some(entry) => Some(entry.clone()),
            None => library_items.get(name).cloned(),
        }
    }

    /// [`Cmd::ExchangeFootprints`]. All or nothing: a footprint that cannot be found, or a reference the board has no part for, refuses the whole command.
    pub(crate) fn exchange_footprints(&mut self, references: &[String], footprint: Option<&str>, options: &ExchangeOptions, library: &BTreeMap<String, Footprint>, library_items: &BTreeMap<String, LibraryFootprint>) -> Result<(), Vec<CheckResult>> {
        let target = footprint.map(str::trim);
        if target == Some("") {
            return Err(fail("ops_bad_footprint", "footprint", "there is no footprint to change to"));
        }
        let mut seen = BTreeSet::new();
        let refs: Vec<&String> = references.iter().filter(|r| seen.insert(r.as_str())).collect();
        if refs.is_empty() {
            return Err(fail("ops_nothing_to_change", "footprints", "no footprint to change"));
        }
        let update = target.is_none();
        // Everything that can be refused is refused before anything changes.
        let mut plan: Vec<(String, String, Footprint, Footprint, Option<LibraryFootprint>)> = Vec::new();
        for r in refs {
            let part = self.model.part(r).ok_or_else(|| fail("ops_unknown_part", r, "no footprint with this reference is on the board"))?;
            // An update reads the library copy of the footprint the board names (`GetFPID()`: a built-in `0603` is `Resistor_SMD:R_0603_1608Metric` on the board), and
            // the part stays on that name; a change puts it on the one given.
            let name = target.map(str::to_string).unwrap_or_else(|| eda_model::footprint::footprint_lib_id(part));
            if name.is_empty() {
                return Err(fail("ops_unknown_footprint", r, format!("{r} has no footprint to update")));
            }
            let key = if update { eda_model::footprint::library_lookup_name(part, &self.model.footprints) } else { name.clone() };
            let mut new = self.footprint_to_put(&key, part, library, update).ok_or_else(|| fail("ops_unknown_footprint", &name, format!("library footprint '{name}' not found")))?;
            new.name = name.clone();
            let old = self.model.footprint_of(part).unwrap_or_default();
            let lib = self.library_to_put(&key, part, library_items, update);
            plan.push((r.to_string(), name, old, new, lib));
        }
        for (reference, name, old, new, lib) in plan {
            self.exchange_one(&reference, &name, &old, new, lib.as_ref(), options, !update);
        }
        Ok(())
    }

    /// One footprint (`ExchangeFootprint`): `old` is the footprint the part is on as the board has it (pad edits laid on), `new` the one it is put on, `lib` the library
    /// footprint `new` is, as the Footprint Editor reads it (its record, [`LibraryRecord`]: what the engine's footprint does not carry), when it is known.
    pub(crate) fn exchange_one(&mut self, reference: &str, name: &str, old: &Footprint, mut new: Footprint, lib: Option<&LibraryFootprint>, options: &ExchangeOptions, change: bool) {
        let placed_pose = self.pose_of(reference).cloned();
        let old_pose = placed_pose.clone().unwrap_or_else(|| FootprintInstance { id: reference.to_string(), at: Point { x: Nm::ZERO, y: Nm::ZERO }, rot: 0, side: Side::Top, label: LabelSide::default() });

        // "Update/reset 3D models": off keeps the models of the footprint on the board
        if !options.reset_3d_models {
            new.model = old.model.clone();
            new.models3d = old.models3d.clone();
        }

        // Where the new footprint goes: the old position and orientation, moved so that the pads are where they were ("Match pad positions")
        let new_pose = match (&placed_pose, options.match_pad_positions) {
            (Some(p), true) => pad_alignment(old, &new, p.side).map(|a| a.apply(p)).unwrap_or_else(|| p.clone()),
            _ => old_pose.clone(),
        };

        // The footprint's own texts: each of the old footprint's is carried over its match in the new one, or kept where it was, or dropped
        let reset = options.text_reset();
        let pairs = match_texts(&old.art.texts, &new.art.texts);
        let matched: BTreeSet<usize> = pairs.iter().map(|(i, _)| *i).collect();
        for (i, j) in &pairs {
            let mut text = new.art.texts[*j].clone();
            carry_text(&old.art.texts[*i], &mut text, &old_pose, &new_pose, &reset);
            new.art.texts[*j] = text;
        }
        if !options.remove_extra_texts {
            for (i, text) in old.art.texts.iter().enumerate() {
                if !matched.contains(&i) {
                    new.art.texts.push(keep_text(text, &old_pose, &new_pose));
                }
            }
        }

        // The Reference and the Value: their text is the schematic's; their layout is carried like any text's
        let was = self.design.footprint_edit(reference).cloned().unwrap_or_else(|| FootprintEdit::new(reference));
        let mut edit = was.clone();
        let old_reference = was.reference.clone().unwrap_or_else(|| default_reference_layout(&old_pose, old));
        let mut reference_layout = default_reference_layout(&new_pose, &new);
        let default_reference = reference_layout.clone();
        carry_layout(&old_reference, &mut reference_layout, &old_pose, &new_pose, &reset);
        edit.reference = (reference_layout != default_reference).then_some(reference_layout);
        let old_value = was.value.clone().unwrap_or_else(|| default_value_layout(&old_pose));
        let mut value_layout = default_value_layout(&new_pose);
        let default_value = value_layout.clone();
        carry_layout(&old_value, &mut value_layout, &old_pose, &new_pose, &reset);
        edit.value = (value_layout != default_value).then_some(value_layout);
        // the user fields are text items the library footprint has none of
        if options.remove_extra_texts {
            edit.fields.clear();
        }
        // the library footprint's own record (UI-LEFT PP5): its pads' file facts in the order of `new`, its kept forms, items, margins and zones
        let library = lib.and_then(|l| LibraryRecord::of(l, &new, &self.model.board.layers));
        // the fabrication attributes: the new footprint's own (the library file's `(attr ..)`, else the ones its pads give), or the old footprint's as they stood
        edit.attrs = if options.reset_fabrication_attrs {
            let (dnp, no_bom) = self.design.symbol_bom_flags(reference);
            library.as_ref().and_then(|l| l.attrs).filter(|a| *a != FootprintAttrs::derived(&new, dnp, no_bom))
        } else {
            let (dnp, no_bom) = self.design.symbol_bom_flags(reference);
            let kept = self.design.effective_attrs(reference, old);
            (kept != FootprintAttrs::derived(&new, dnp, no_bom)).then_some(kept)
        };
        // the pads are the new footprint's (with the pin names and types a renumbered pad carries over), each with the library pad's own margins
        edit.pads.clear();
        // (a pad taken off the old footprint is not taken off the new one: KiCad's new footprint has every pad)
        edit.removed_pads.clear();
        for m in library.as_ref().map(|l| l.pad_margins.clone()).unwrap_or_default() {
            edit.set_pad(m);
        }
        // the 3D models are the new footprint's own; with "update/reset 3D models" off they are the footprint's as it stood (`new` carries them now), and a list the board had
        // set stays set -- an empty one too, which is a footprint with no model, not one that has the package's generic one
        edit.models3d = (!options.reset_3d_models && was.models3d.is_some()).then(|| new.models3d.clone());
        // the Extruded 3D Body Footprint Properties set goes with the models (`SetExtrudedBody` only with "update/reset 3D models" off), the paste margins it set with the
        // clearance overrides (`SetLocalSolderPasteMargin`, `..Ratio`)
        if options.reset_3d_models {
            edit.extruded_body = None;
        }
        if options.reset_clearance_overrides {
            edit.solder_paste_margin = None;
            edit.solder_paste_ratio = None;
        }

        // The pads' nets, pin names and pin types (`ExchangeFootprint`: `matchItemsBySimilarity<PAD>`, each new pad the old one it matched: `SetNetCode(
        // oldPad->GetNetCode() )`, `SetPinFunction`, `SetPinType`), unless the netlist gives them by number (Update PCB from Schematic). A pad matched by its own
        // number keeps what it had; one the new footprint numbers otherwise takes the old pad's, and a new pad no old one matches has none.
        let pad_matches = if options.pads_by_number { Vec::new() } else { match_pads(old, &old_pose, &new, &new_pose) };
        // the old pads' uuids as the board wrote them, and the pads matched whatever gives the nets: each matched new pad takes the old one's uuid (`newPad->SetUuid(
        // oldPad->m_Uuid )`, `crate::pad_uuids`)
        let old_pad_uuids = if placed_pose.is_some() { eda_kicad::copper_pad_uuids(&self.design, self.model, reference) } else { Vec::new() };
        let uuid_matches = if options.pads_by_number { match_pads(old, &old_pose, &new, &new_pose) } else { pad_matches.clone() };
        let renumbered: Vec<(String, String)> = pad_matches.iter().map(|&(i, j)| (old.pads[i].number.clone(), new.pads[j].number.clone())).collect();
        let moves_pins = !options.pads_by_number && (renumbered.iter().any(|(a, b)| a != b) || new.pads.iter().any(|p| !renumbered.iter().any(|(_, b)| b == &p.number)));
        // each new pad the net of the old pad it matched, pad by pad (`newPad->SetNetCode( oldPad->GetNetCode() )`, UI-LEFT-3 P3-22): a pad matched by its place
        // and shape -- an unnumbered pad, one of two pads of a number on two nets -- keeps its own net, not its number's
        let carried_nets: Option<Vec<String>> = (!options.pads_by_number).then(|| {
            let nets = self.design.nets.clone().unwrap_or_else(|| self.model.nets.clone());
            let old_nets: Vec<String> = (0..old.pads.len())
                .map(|i| {
                    let nth = old.pads[..i].iter().filter(|p| p.number == old.pads[i].number).count() as u32 + 1;
                    let key = crate::pad_nets::PadKey { reference: reference.to_string(), number: old.pads[i].number.clone(), nth };
                    self.own_pad_net(&key, Some(old)).unwrap_or_else(|| nets.iter().find(|n| n.pins.contains(&key.pin())).map(|n| n.name.clone()).unwrap_or_default())
                })
                .collect();
            (0..new.pads.len()).map(|j| pad_matches.iter().find(|(_, b)| *b == j).map(|(i, _)| old_nets[*i].clone()).unwrap_or_default()).collect()
        });
        let split_after = carried_nets.as_ref().is_some_and(|c| new.pads.iter().enumerate().any(|(j, p)| new.pads.iter().enumerate().any(|(k, q)| q.number == p.number && c[k] != c[j])));
        let own_before = self.design.drawings.as_ref().and_then(|d| d.footprint_extras.iter().find(|e| e.id == reference)).is_some_and(|e| e.pads.iter().any(|p| p.net.is_some()));
        let per_pad = carried_nets.filter(|_| moves_pins || split_after || own_before);
        // the pin name and type of a renumbered pad: the old pad's, as the board had them (its file's, else the schematic pin's), on the new pad's edit
        let link = self.model.symbol_links.get(reference).cloned();
        let old_infos = self.design.drawings.as_ref().and_then(|d| d.footprint_extras.iter().find(|e| e.id == reference)).map(|e| e.pads.clone()).filter(|p| p.len() == old.pads.len());
        let mut pin_edits: Vec<eda_model::fp_edit::PadEdit> = Vec::new();
        for &(i, j) in &pad_matches {
            let (a, b) = (&old.pads[i].number, &new.pads[j].number);
            if a == b {
                continue;
            }
            let function = old_infos.as_ref().map(|p| p[i].pin_function.clone()).filter(|f| !f.is_empty()).or_else(|| link.as_ref().and_then(|l| l.pins.get(a)).map(|(f, _)| f.clone()));
            let pin_type = old_infos.as_ref().map(|p| p[i].pin_type.clone()).filter(|t| !t.is_empty()).or_else(|| link.as_ref().and_then(|l| l.pins.get(a)).map(|(_, t)| t.clone()));
            let nth = new.pads[..j].iter().filter(|p| &p.number == b).count() as u32 + 1;
            let base = edit.pad(b, nth).cloned().unwrap_or_else(|| eda_model::fp_edit::PadEdit::none(b, nth));
            pin_edits.push(eda_model::fp_edit::PadEdit { pin_function: Some(function.unwrap_or_default()), pin_type: Some(pin_type.unwrap_or_default()), ..base });
        }

        // The footprint-level overrides stay with "update/reset clearance overrides" off; the pads' are the old pads'
        let keep_overrides = !options.reset_clearance_overrides;
        let board_part_pads: BTreeSet<String> = new.pads.iter().map(|p| p.number.clone()).collect();
        let carried_name = new.name.clone();
        let item_name = name.rsplit(':').next().unwrap_or(name).to_string();
        let old_item_name = self.part_footprint_name(reference).rsplit(':').next().unwrap_or("").to_string();

        // What the model resolves under that name already: when it is the footprint the board now has, the assignment needs no copy of its own
        let probe = self.model.part(reference).map(|p| Part { footprint: Some(name.to_string()), package: None, ..p.clone() });
        let known = probe.as_ref().and_then(|p| self.model.library_footprint_of(p));
        let definition = (known.as_ref() != Some(&new)).then(|| new.clone());

        for e in pin_edits {
            edit.set_pad(e);
        }
        // what the board file said of the footprint: what KiCad's exchange keeps of the old one, the new one's items
        let old_record = self.design.drawings.as_ref().and_then(|d| d.footprint_extras.iter().find(|e| e.id == reference)).cloned();
        let live = match (old_record.as_ref(), self.model.part(reference)) {
            (Some(e), Some(part)) => e.holds_file_form() && e.source_name == eda_model::fp_items_place::written_name(self.model, part),
            _ => false,
        };
        let written = self.model.part(reference).map(|p| eda_model::fp_items_place::written_name(self.model, &Part { footprint: Some(name.to_string()), package: None, ..p.clone() })).unwrap_or_else(|| name.to_string());
        let mut exchanged = exchanged_record(old_record.as_ref(), live, reference, options, library.as_ref(), change, &written);
        // the old footprint's pads on no copper as the board wrote them: a new one matched to one of them keeps its uuid (`matchItemsBySimilarity<PAD>`)
        let old_written = self.model.part(reference).map(|p| eda_model::fp_items_place::written_name(self.model, p)).unwrap_or_default();
        let old_apertures = eda_kicad::aperture_pads::board_aperture_pads(&self.design, old, reference, &old_written);
        if exchanged.paste_margin.is_some() || exchanged.paste_ratio.is_some() {
            edit.solder_paste_margin = exchanged.paste_margin;
            edit.solder_paste_ratio = exchanged.paste_ratio;
        }

        // (the names of the edit's fields that stay: the board writes them again)
        let staying_fields: BTreeSet<String> = edit.fields.iter().map(|f| f.name.clone()).collect();
        let dr = self.drawings_mut();
        // the edit
        dr.footprint_edits.retain(|e| e.id != reference);
        if !edit.is_empty() {
            dr.footprint_edits.push(edit);
            dr.footprint_edits.sort_by(|a, b| a.id.cmp(&b.id));
        }
        // the zone overrides and the imported mask facts
        for z in dr.zone_overrides.iter_mut().filter(|z| z.id == reference) {
            z.pads.clear();
            if !keep_overrides {
                z.footprint = None;
            }
        }
        dr.zone_overrides.retain(|z| z.footprint.is_some() || !z.pads.is_empty());
        dr.footprint_extras.retain(|e| e.id != reference);
        if let Some(record) = exchanged.record.as_mut() {
            // the old pads' own nets were the old pads' (`carry_pad_nets` gives the new ones theirs)
            for p in record.pads.iter_mut() {
                p.net = None;
            }
            // the uuids Update Footprint on Board kept were the old children's (the new footprint's are new; Update Footprint on Board puts its own back after)
            record.child_uuids.clear();
        }
        // (the new pads on no copper matched to old ones take their uuids, `ExchangeFootprint`; the others keep new ones)
        eda_kicad::aperture_pads::keep_matched_aperture_uuids(&mut exchanged.record, reference, &new, &written, &old_apertures);
        // (and the new courtyard graphics matched to old ones take theirs, `matchItemsBySimilarity<BOARD_ITEM>`)
        // (an old uuid another footprint's courtyard item has too -- copies made before Duplicate renewed them, dog-board-todo -- is not kept: the new one is unique)
        let side = self.pose_of(reference).map_or(Side::Top, |p| p.side);
        let mut old_courtyard = old_board_courtyard(old_record.as_ref(), reference, old, &old_written, side);
        let others: Vec<&FootprintExtra> = self.design.drawings.as_ref().map(|d| d.footprint_extras.iter().filter(|e| e.id != reference).collect()).unwrap_or_default();
        old_courtyard.retain(|(_, u)| !others.iter().any(|e| e.courtyard_items.iter().any(|t| t.contains(u.as_str()))));
        keep_matched_courtyard_uuids(&mut exchanged.record, reference, &new, &written, side, &old_courtyard);
        // (and its fields other than the Reference and the Value matched to old ones by name take theirs, `matchItemsBySimilarity<PCB_FIELD>`)
        let symbol_fields = self.model.symbol_links.get(reference).map(|l| l.fields.clone()).unwrap_or_default();
        let old_fields = old_fields(reference, old_record.as_ref(), &old_written, &symbol_fields, &was.fields, &old_pose);
        // (the old fields the board writes again under their own name: the edit's that stay, the symbol's while the record holds no file form)
        let mut kept = staying_fields;
        if exchanged.record.as_ref().is_none_or(|e| !e.holds_file_form()) {
            kept.extend(symbol_fields.iter().map(|(n, _)| n.clone()));
        }
        keep_matched_field_uuids(&mut exchanged.record, &written, &old_fields, &new_pose, &kept);
        // (a field of the edit that stays keeps the uuid the save of Ctrl+E gave it: the record's child uuids were the old footprint's, cleared above)
        for f in was.fields.iter().filter(|_| !options.remove_extra_texts) {
            if let Some(u) = old_record.as_ref().and_then(|e| e.child_uuids.get(&format!("field:{}", f.name))) {
                exchanged.record.get_or_insert_with(|| FootprintExtra { id: reference.to_string(), library_frame: true, ..Default::default() }).child_uuids.insert(format!("field:{}", f.name), u.clone());
            }
        }
        let dr = self.drawings_mut();
        if let Some(record) = exchanged.record {
            dr.footprint_extras.push(record);
            dr.footprint_extras.sort_by(|a, b| a.id.cmp(&b.id));
        }
        if let Some(per_pad) = &per_pad {
            self.carry_pad_nets(reference, &new, per_pad);
        }
        let dr = self.drawings_mut();
        // a footprint that exists only on the board is its own record
        if let Some(bp) = dr.board_parts.iter_mut().find(|b| b.reference == reference) {
            // "reset value text only when it is a proxy for the footprint ID"
            if bp.value.as_deref() == Some(old_item_name.as_str()) && options.reset_text_content {
                bp.value = Some(item_name.clone());
            }
            bp.footprint = name.to_string();
            let mut def = LibraryFootprint::from_engine_footprint(&new);
            def.name = carried_name;
            def.assign_missing_ids();
            bp.definition = Some(def);
            if moves_pins {
                // each new pad the net of the old pad it matched
                let old_nets = bp.pad_nets.clone();
                bp.pad_nets = renumbered.iter().filter_map(|(a, b)| old_nets.iter().find(|(p, _)| p == a).map(|(_, n)| (b.clone(), n.clone()))).collect();
                bp.pad_nets.sort();
                bp.pad_nets.dedup_by(|x, y| x.0 == y.0);
            }
            bp.pad_nets.retain(|(pad, _)| board_part_pads.contains(pad));
        }
        // the footprint the part is on
        let unchanged = self.part_footprint_name(reference) == name && definition.is_none() && self.design.footprint_assignment(reference).is_none();
        if !unchanged {
            self.drawings_mut().set_footprint_assignment(FootprintAssignment { reference: reference.to_string(), footprint: name.to_string(), definition });
        }
        // the pose
        if placed_pose.is_some() {
            if let Some(f) = self.design.placement.as_mut().and_then(|p| p.footprints.iter_mut().find(|f| f.id == reference)) {
                f.at = new_pose.at;
                f.rot = new_pose.rot;
            }
        }
        // the new pads matched to old ones keep their uuids
        if placed_pose.is_some() {
            if let Some(pose) = self.pose_of(reference).cloned() {
                self.keep_matched_pad_uuids(reference, &pose, &new, &uuid_matches, &old_pad_uuids);
            }
        }
        // the footprint's zones are the new footprint's (`aNew->Zones()`: the old footprint goes with its own), put where it now is
        let (zones, arcs) = library.map(|l| (l.zones, l.zone_arcs)).unwrap_or_default();
        self.set_footprint_zones(reference, zones, arcs);
        // the symbol names the footprint the board has
        if change {
            for screen in self.design.schematic.iter_mut().chain(self.design.sheet_contents.iter_mut().flat_map(|c| c.values_mut())) {
                for sym in screen.symbols.iter_mut().filter(|s| s.id == reference && !s.footprint.is_empty() && s.footprint != name) {
                    sym.footprint = name.to_string();
                }
            }
        }
    }

    /// The nets of `reference`'s pads once each new pad has the net of the old pad it matched (`nets[j]` for the new footprint's pad `j`, `""` for none), in the net
    /// list in force (`design.nets`, else the intent's, which becomes the design's): a number whose pads share a net is on it, one whose pads are on two keeps a net
    /// per pad (`PadMaskInfo::net`, `Board::set_pad_nets`). The board then differs from the schematic, as KiCad's does after Change Footprint, until Update PCB from
    /// Schematic. A footprint only the board has keeps its nets in its own record (`BoardPart::pad_nets`, done by the caller).
    fn carry_pad_nets(&mut self, reference: &str, new: &Footprint, nets_of_pads: &[String]) {
        if self.design.drawings.as_ref().is_some_and(|d| d.board_parts.iter().any(|b| b.reference == reference)) {
            return;
        }
        let mut nets = self.design.nets.clone().unwrap_or_else(|| self.model.nets.clone());
        let prefix = format!("{reference}.");
        for n in nets.iter_mut() {
            n.pins.retain(|p| !p.starts_with(&prefix));
        }
        let mut seen: BTreeMap<&str, u32> = BTreeMap::new();
        let moves: Vec<(crate::pad_nets::PadKey, String)> = new
            .pads
            .iter()
            .zip(nets_of_pads)
            .map(|(p, net)| {
                let n = seen.entry(p.number.as_str()).or_insert(0);
                *n += 1;
                (crate::pad_nets::PadKey { reference: reference.to_string(), number: p.number.clone(), nth: *n }, net.clone())
            })
            .collect();
        self.set_pad_nets_on(&mut nets, &moves, Some(new));
        self.design.nets = Some(nets);
    }

    /// The name of the footprint the part is on now (the model's, before this command).
    fn part_footprint_name(&self, reference: &str) -> String {
        self.design.footprint_assignment(reference).map(|a| a.footprint.clone()).or_else(|| self.model.part(reference).map(footprint_name_of)).unwrap_or_default()
    }

    /// The part's footprint before its pad edits: the copy the board keeps of it, else what the model resolves.
    pub(crate) fn unedited_footprint(&self, part: &Part) -> Option<Footprint> {
        self.design.footprint_assignment(&part.reference).and_then(|a| a.definition.clone()).or_else(|| self.model.library_footprint_of(part))
    }

    /// The footprint the part's pad edits are laid on: [`Self::unedited_footprint`] without the pads taken off it (`FootprintEdit::removed_pads`, "Allow free pads"'
    /// Delete of a pad). Its pads are the board's, in the board's order and numbering (`REF.NUM#k`); a copy of the footprint the board keeps is made from
    /// [`Self::unedited_footprint`], so that the places the removals name stay true.
    pub(crate) fn pads_footprint(&self, part: &Part) -> Option<Footprint> {
        let base = self.unedited_footprint(part)?;
        Some(match self.design.footprint_edit(&part.reference) {
            Some(e) if !e.removed_pads.is_empty() => eda_model::fp_edit::without_removed(&base, &e.removed_pads),
            _ => base,
        })
    }
}

impl Cmd {
    /// A command that puts the parts named on another footprint, the way the symbol's Footprint field says it ([`ExchangeOptions::replace`]).
    pub fn replace_footprint(reference: &str, footprint: &str) -> Cmd {
        Cmd::ExchangeFootprints { references: vec![reference.to_string()], footprint: Some(footprint.to_string()), options: ExchangeOptions::replace(), library: BTreeMap::new(), library_items: BTreeMap::new() }
    }
}

#[cfg(test)]
mod courtyard_uuid_tests {
    use super::*;

    /// `ExchangeFootprint` moves a group with its items: when an Update gives two kept courtyard items each other's uuids (the old footprint's polygon had the arc's
    /// uuid and its arc the polygon's), the group still holds both, each under its new uuid -- not one member renamed twice and the other lost (a third review of
    /// task-minors-r6).
    #[test]
    fn two_courtyard_items_that_swap_uuids_both_stay_in_their_group() {
        let (a, b) = ("aaaaaaaa-0000-4000-8000-000000000001", "bbbbbbbb-0000-4000-8000-000000000002");
        let poly = format!("(fp_poly (pts (xy -2 -2) (xy 2 -2) (xy 2 2) (xy -2 2)) (stroke (width 0.05) (type solid)) (fill no) (layer \"F.CrtYd\") (uuid \"{a}\"))");
        let arc = format!("(fp_arc (start -3 0) (mid 0 3) (end 3 0) (stroke (width 0.05) (type solid)) (layer \"F.CrtYd\") (uuid \"{b}\"))");
        let record = FootprintExtra {
            id: "U1".into(),
            source_name: "Test:Test".into(),
            courtyard_items: vec![poly, arc],
            groups: vec![eda_model::ir::FootprintGroup { name: "g".into(), locked: false, members: vec![format!("uuid:{a}"), format!("uuid:{b}"), "pad:1#0".into()] }],
            ..Default::default()
        };
        let shapes: Vec<eda_model::fp_art::FpShape> = eda_kicad::courtyard_items::courtyard_item_shapes_each(&record).into_iter().map(|s| s.unwrap().0).collect();
        // the old footprint: the same polygon and arc, with each other's uuids
        let old = vec![(shapes[0].clone(), b.to_string()), (shapes[1].clone(), a.to_string())];
        let mut rec = Some(record);
        keep_matched_courtyard_uuids(&mut rec, "U1", &Footprint::default(), "Test:Test", Side::Top, &old);
        let e = rec.unwrap();
        assert_eq!(eda_kicad::aperture_pads::text_uuid(&e.courtyard_items[0]).as_deref(), Some(b), "the polygon takes its old uuid");
        assert_eq!(eda_kicad::aperture_pads::text_uuid(&e.courtyard_items[1]).as_deref(), Some(a), "the arc takes its old uuid");
        assert_eq!(e.groups[0].members, vec![format!("uuid:{b}"), format!("uuid:{a}"), "pad:1#0".to_string()], "each member follows its own item");
    }
    /// Two record courtyard items that share one text uuid (the writer and KiCad's parser bind a group member naming it to the first item), a group naming it, updated
    /// against an old footprint whose only courtyard item is the polygon (the first) with `old_uuid`: the arc (the second) is matched to nothing.
    fn shared_uuid_case(old_uuid: &str) -> FootprintExtra {
        let x = "cccccccc-0000-4000-8000-000000000003";
        let poly = format!("(fp_poly (pts (xy -2 -2) (xy 2 -2) (xy 2 2) (xy -2 2)) (stroke (width 0.05) (type solid)) (fill no) (layer \"F.CrtYd\") (uuid \"{x}\"))");
        let arc = format!("(fp_arc (start -3 0) (mid 0 3) (end 3 0) (stroke (width 0.05) (type solid)) (layer \"F.CrtYd\") (uuid \"{x}\"))");
        let record = FootprintExtra {
            id: "U1".into(),
            source_name: "Test:Test".into(),
            courtyard_items: vec![poly, arc],
            groups: vec![eda_model::ir::FootprintGroup { name: "g".into(), locked: false, members: vec![format!("uuid:{x}")] }],
            ..Default::default()
        };
        let shapes: Vec<eda_model::fp_art::FpShape> = eda_kicad::courtyard_items::courtyard_item_shapes_each(&record).into_iter().map(|s| s.unwrap().0).collect();
        // the old footprint: the polygon only
        let old = vec![(shapes[0].clone(), old_uuid.to_string())];
        let mut rec = Some(record);
        keep_matched_courtyard_uuids(&mut rec, "U1", &Footprint::default(), "Test:Test", Side::Top, &old);
        rec.unwrap()
    }

    /// The first of two items sharing a uuid matched to an old item with another: the member follows the first (it took the old uuid), not the second (a new one).
    #[test]
    fn a_member_of_a_uuid_two_items_share_follows_the_first_when_it_is_matched() {
        let y = "dddddddd-0000-4000-8000-000000000004";
        let e = shared_uuid_case(y);
        let (first, second) = (eda_kicad::aperture_pads::text_uuid(&e.courtyard_items[0]).unwrap(), eda_kicad::aperture_pads::text_uuid(&e.courtyard_items[1]).unwrap());
        assert_eq!(first, y, "the polygon takes the old uuid");
        assert_ne!(second, y, "the arc gets one of its own");
        assert_eq!(e.groups[0].members, vec![format!("uuid:{y}")], "the member stays on the polygon");
    }

    /// The first of two items sharing a uuid keeps it (matched to the old item that had it): the member stays on the first; the second gets a new uuid.
    #[test]
    fn a_member_of_a_uuid_two_items_share_stays_on_the_first_when_it_keeps_it() {
        let x = "cccccccc-0000-4000-8000-000000000003";
        let e = shared_uuid_case(x);
        assert_eq!(eda_kicad::aperture_pads::text_uuid(&e.courtyard_items[0]).as_deref(), Some(x), "the polygon keeps its uuid");
        assert_ne!(eda_kicad::aperture_pads::text_uuid(&e.courtyard_items[1]).as_deref(), Some(x), "the arc gets one of its own");
        assert_eq!(e.groups[0].members, vec![format!("uuid:{x}")], "the member stays on the polygon");
    }

    /// A chain of renames (the polygon A -> B, the arc B -> C): each member is renamed once, so each stays on its own item.
    #[test]
    fn a_chain_of_courtyard_uuid_renames_keeps_every_member_on_its_item() {
        let (a, b, c) = ("aaaaaaaa-0000-4000-8000-000000000001", "bbbbbbbb-0000-4000-8000-000000000002", "eeeeeeee-0000-4000-8000-000000000005");
        let poly = format!("(fp_poly (pts (xy -2 -2) (xy 2 -2) (xy 2 2) (xy -2 2)) (stroke (width 0.05) (type solid)) (fill no) (layer \"F.CrtYd\") (uuid \"{a}\"))");
        let arc = format!("(fp_arc (start -3 0) (mid 0 3) (end 3 0) (stroke (width 0.05) (type solid)) (layer \"F.CrtYd\") (uuid \"{b}\"))");
        let record = FootprintExtra {
            id: "U1".into(),
            source_name: "Test:Test".into(),
            courtyard_items: vec![poly, arc],
            groups: vec![eda_model::ir::FootprintGroup { name: "g".into(), locked: false, members: vec![format!("uuid:{a}"), format!("uuid:{b}")] }],
            ..Default::default()
        };
        let shapes: Vec<eda_model::fp_art::FpShape> = eda_kicad::courtyard_items::courtyard_item_shapes_each(&record).into_iter().map(|s| s.unwrap().0).collect();
        let old = vec![(shapes[0].clone(), b.to_string()), (shapes[1].clone(), c.to_string())];
        let mut rec = Some(record);
        keep_matched_courtyard_uuids(&mut rec, "U1", &Footprint::default(), "Test:Test", Side::Top, &old);
        let e = rec.unwrap();
        assert_eq!(eda_kicad::aperture_pads::text_uuid(&e.courtyard_items[0]).as_deref(), Some(b));
        assert_eq!(eda_kicad::aperture_pads::text_uuid(&e.courtyard_items[1]).as_deref(), Some(c));
        assert_eq!(e.groups[0].members, vec![format!("uuid:{b}"), format!("uuid:{c}")], "each member follows its own item");
    }
}

#[cfg(test)]
mod field_uuid_tests {
    use super::*;

    const MPN_UUID: &str = "aaaaaaaa-0000-4000-8000-0000000000a1";
    const LIB_UUID: &str = "bbbbbbbb-0000-4000-8000-0000000000b2";

    /// A record (a library footprint's, on `Test:Test`) holding the Datasheet and a user field "Mfr PN" with the text "IPC-1234", hidden on F.Fab at the origin.
    fn record_with_user_field() -> Option<FootprintExtra> {
        Some(FootprintExtra {
            id: "U1".into(),
            source_name: "Test:Test".into(),
            from_library: true,
            library_frame: true,
            tokens: vec![
                "(property \"Datasheet\" \"\" (at 0 0 0) (layer \"F.Fab\") (hide yes) (uuid \"cccccccc-0000-4000-8000-0000000000c3\") (effects (font (size 1.27 1.27) (thickness 0.15))))".into(),
                format!("(property \"Mfr PN\" \"IPC-1234\" (at 0 0 0) (layer \"F.Fab\") (hide yes) (uuid \"{LIB_UUID}\") (effects (font (size 1 1) (thickness 0.15))))"),
                "(property \"ki_fp_filters\" \"IPC*\" (at 0 0 0) (layer \"F.Fab\") (hide yes) (uuid \"dddddddd-0000-4000-8000-0000000000d4\") (effects (font (size 1 1) (thickness 0.15))))".into(),
            ],
            ..Default::default()
        })
    }

    fn pose() -> FootprintInstance {
        FootprintInstance { id: "U1".into(), at: Point { x: Nm::from_mm(10.0), y: Nm::from_mm(5.0) }, rot: 90_000, side: Side::Top, label: LabelSide::default() }
    }

    /// The old footprint's user field "MPN" (its Footprint Properties edit's), the same text as the library's "Mfr PN", hidden on F.Fab at the origin.
    fn old_mpn() -> Vec<OldField> {
        let mut layout = eda_model::fp_edit::FieldLayout::new(Point { x: Nm::ZERO, y: Nm::ZERO }, "F.Fab");
        layout.visible = false;
        vec![OldField { name: "MPN".into(), uuid: MPN_UUID.into(), text: "IPC-1234".into(), layout, pose: pose() }]
    }

    fn uuid_of(e: &FootprintExtra, name: &str) -> Option<String> {
        e.tokens.iter().find(|t| property_name(t).as_deref() == Some(name)).and_then(|t| eda_kicad::aperture_pads::text_uuid(t))
    }

    /// `PCB_FIELD::Similarity` falls back to `EDA_TEXT::Similarity` for two user fields of different names (pcb_field.cpp at KiCad 8303b2ad): the old "MPN" and the
    /// new "Mfr PN" have the same text, look and place -- the library's `(at 0 0 0)` is in the library's frame, turned with `aNew` to the footprint's quarter turn
    /// as the old field is -- so they score 1, and the new field takes the old one's uuid; the Datasheet (a mandatory field: by its id) and the footprint filters (no
    /// field: by their name) are matched to no field of another name.
    #[test]
    fn a_renamed_user_field_keeps_its_uuid() {
        let mut rec = record_with_user_field();
        let old = old_mpn();
        let (name, text, layout, at) = record_field(&rec.as_ref().unwrap().tokens[1], rec.as_ref().unwrap(), &pose()).unwrap();
        let new = eda_model::fp_exchange::FieldItem { name: &name, uuid: LIB_UUID, text: &text, layout: &layout, pose: &at };
        let o = eda_model::fp_exchange::FieldItem { name: &old[0].name, uuid: &old[0].uuid, text: &old[0].text, layout: &old[0].layout, pose: &old[0].pose };
        assert_eq!(eda_model::fp_exchange::field_similarity(&o, &new), 1.0);
        keep_matched_field_uuids(&mut rec, "Test:Test", &old_mpn(), &pose(), &BTreeSet::new());
        let e = rec.unwrap();
        assert_eq!(uuid_of(&e, "Mfr PN").as_deref(), Some(MPN_UUID), "{:#?}", e.tokens);
        assert_eq!(uuid_of(&e, "Datasheet").as_deref(), Some("cccccccc-0000-4000-8000-0000000000c3"));
        assert_eq!(uuid_of(&e, "ki_fp_filters").as_deref(), Some("dddddddd-0000-4000-8000-0000000000d4"));
    }

    /// A library footprint's record (`from_library`) holds its `.kicad_mod`'s fields, at orientation 0: `ExchangeFootprint` turns `aNew` to the footprint's orientation
    /// before it matches (pcb_edit_frame.cpp 2735-2742). On a footprint turned a quarter, the library's "Mfr PN" at `(at 0 0 0)` is then at the old "MPN"'s angle
    /// (1) and a "Part PN" at `(at 0 0 270)` half a turn from it (0.9): the old uuid goes to "Mfr PN". Read as a board file's tokens (absolute angles), "Part PN"
    /// would have looked like the old field.
    #[test]
    fn a_library_records_fields_are_read_in_the_librarys_frame() {
        let mut rec = record_with_user_field();
        rec.as_mut().unwrap().tokens.push(
            "(property \"Part PN\" \"IPC-1234\" (at 0 0 270) (layer \"F.Fab\") (hide yes) (uuid \"eeeeeeee-0000-4000-8000-0000000000e5\") (effects (font (size 1 1) (thickness 0.15))))".into(),
        );
        keep_matched_field_uuids(&mut rec, "Test:Test", &old_mpn(), &pose(), &BTreeSet::new());
        let e = rec.unwrap();
        assert_eq!(uuid_of(&e, "Mfr PN").as_deref(), Some(MPN_UUID), "{:#?}", e.tokens);
        assert_eq!(uuid_of(&e, "Part PN").as_deref(), Some("eeeeeeee-0000-4000-8000-0000000000e5"));
    }

    /// The old field is still written under its name after the exchange (a field of the edit that stays, "remove extra texts" off): it keeps its uuid, and the
    /// library's field keeps its own -- no uuid written twice.
    #[test]
    fn a_user_field_written_again_keeps_its_uuid_to_itself() {
        let mut rec = record_with_user_field();
        keep_matched_field_uuids(&mut rec, "Test:Test", &old_mpn(), &pose(), &BTreeSet::from(["MPN".to_string()]));
        assert_eq!(uuid_of(rec.as_ref().unwrap(), "Mfr PN").as_deref(), Some(LIB_UUID));
    }

    /// `EDA_TEXT::Similarity`'s factors: the same text, look and place 1; another place 0.9; another look as well 0.81; the Levenshtein ratio of the texts; and two
    /// fields of one name 1 whatever they hold.
    #[test]
    fn field_similarity_is_kicads() {
        use eda_model::fp_exchange::{field_similarity, FieldItem};
        let p = pose();
        let l = eda_model::fp_edit::FieldLayout::new(Point { x: Nm::ZERO, y: Nm::ZERO }, "F.Fab");
        let mut moved = l.clone();
        moved.at.x = Nm::from_mm(1.0);
        let mut bigger = moved.clone();
        bigger.size = (Nm::from_mm(2.0), Nm::from_mm(2.0));
        fn f<'a>(name: &'a str, text: &'a str, layout: &'a eda_model::fp_edit::FieldLayout, pose: &'a FootprintInstance) -> FieldItem<'a> {
            FieldItem { name, uuid: "", text, layout, pose }
        }
        let (l, moved, bigger, p) = (&l, &moved, &bigger, &p);
        let near = |a: f64, b: f64| (a - b).abs() < 1e-12;
        assert_eq!(field_similarity(&f("MPN", "IPC-1234", l, p), &f("Mfr PN", "IPC-1234", l, p)), 1.0);
        assert!(near(field_similarity(&f("MPN", "IPC-1234", l, p), &f("Mfr PN", "IPC-1234", moved, p)), 0.9));
        assert!(near(field_similarity(&f("MPN", "IPC-1234", l, p), &f("Mfr PN", "IPC-1234", bigger, p)), 0.81));
        assert!(near(field_similarity(&f("MPN", "IPC-1234", l, p), &f("Mfr PN", "IPC-1235", l, p)), 1.0 - 1.0 / 8.0));
        assert_eq!(field_similarity(&f("MPN", "IPC-1234", l, p), &f("Mfr PN", "", l, p)), 0.0);
        assert_eq!(field_similarity(&f("MPN", "a", l, p), &f("MPN", "b", bigger, p)), 1.0);
        assert_eq!(field_similarity(&f("Datasheet", "x", l, p), &f("MPN", "x", l, p)), 0.0);
    }
}
