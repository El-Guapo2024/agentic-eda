//! Constraint model — the SOURCE OF TRUTH for a design.
//! Coordinates never appear here; they are derived by the engine.
//! JSON internally, YAML at LLM-facing edges.

pub mod annotate;
pub mod barcode;
pub mod bezier;
pub mod board;
pub mod board_text;
pub mod bus_pattern;
pub mod component_classes;
pub mod cvpcb_equ;
pub mod embedded_files;
pub mod extruded_body;
mod drc_checks;
pub mod erc_checks;
pub mod floorplan;
pub mod fontconfig;
pub mod footprint;
pub mod fp_art;
pub mod fp_assign;
pub mod fp_items;
pub mod fp_items_place;
pub mod fp_compare;
pub mod fp_edit;
pub mod fp_units;
pub mod fp_exchange;
pub mod fp_models;
pub mod fp_settings;
pub mod gensym;
pub mod grid_item;
pub mod groups;
pub mod image_info;
pub mod tuning;
pub mod ir;
pub mod kicad_font;
pub mod kicad_geom;
pub mod layers;
pub mod lib_keep;
pub mod line_ending;
pub mod model_subst;
pub mod modules;
pub mod multichannel;
pub mod net_pattern;
pub mod netlist_import;
pub mod wx_regex;
mod wx_regex_unicode;
pub mod outline;
pub mod outline_font;
pub mod pad_geom;
pub mod padstack;
pub mod page;
pub mod pcb_items;
pub mod plot_params;
pub mod reannotate;
pub mod rules;
pub mod sch_clipboard;
pub mod sch_extras;
pub mod sch_setup;
pub mod setup_pages;
pub mod sheet_file;
pub mod sheet_list;
pub mod symbol;
pub mod sym_fields;
pub mod sym_textbox;
pub mod table;
pub mod table_edit;
pub mod table_paste;
pub mod cross_refs;
pub mod table_text;
pub mod text_shape;
pub mod teardrop_params;
pub mod text_vars;
pub mod text_eval;
pub mod topo_match;
pub mod units;
pub mod variants;
pub mod variant_symbol;
pub mod track_mask;
pub mod via_extra;
pub mod via_stitch;
pub mod via_stack;
pub mod drill_chart;

use crate::units::Nm;
pub use footprint::{Footprint, Pad, PadKind, PadShape};
pub use symbol::{is_synthetic_lib_id, resolve_lib_id, LibPin, LibSymbol, SymbolGraphic};

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// The version of the intent this code writes: 2, every length in nanometres, as the design file's ([`ir::SCHEMA_VERSION`]). An intent without `schema`
/// -- every intent written by hand, `examples/*.yaml` -- is version 1, whose lengths (`board.grid: 254`, `track_width: 200`, an `outline`'s points) are
/// micrometres, and is read with every length x1000, every time it is read: the intent is an input, never rewritten by the code that reads it.
pub const INTENT_SCHEMA_VERSION: u32 = 2;

// `remote = "Self"`: the derived reader and writer are inherent functions, wrapped by the trait impls below (the reader to read a version 1 intent's
// micrometres).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(remote = "Self")]
#[serde(deny_unknown_fields)]
pub struct ConstraintModel {
    /// The intent's version ([`INTENT_SCHEMA_VERSION`]), which says what unit its lengths are in. Always written as the current one; absent is 1.
    #[serde(default, serialize_with = "write_intent_schema")]
    pub schema: u32,
    #[serde(default)]
    pub parts: Vec<Part>,
    #[serde(default)]
    pub nets: Vec<Net>,
    /// The intent's own name of each net the board loader gave KiCad's name (`/LED channels/PA7` -> `PA7`, `Net-(D1-Pad1)` -> `LED1`): [`Self::nets`] carry
    /// the names KiCad gives the derived schematic's nets (the user's decision of 2026-10-23, `crates/cli/src/net_names.rs`), and the schematic is derived
    /// from the names the intent wrote, which its labels show (`eda_engine::derive_schematic` reads them from here). Never part of an intent.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub intent_net_names: BTreeMap<String, String>,
    /// The symbol lib_ids and footprint names the intent defines itself ([`Self::symbols`], [`Self::footprints`] as the intent file gave them, before the
    /// board loader resolved anything from the libraries): such a definition is the design's own, which wins over a library's -- also over a library item of the
    /// same name Delete marked (`crates/cli/src/library_place.rs`). Filled by the board loader. Never part of an intent.
    #[serde(skip)]
    pub intent_definitions: std::collections::BTreeSet<String>,
    /// What the board's schematic says of the symbol each footprint stands for, by reference ([`SymbolLink`]): what KiCad's Update PCB from Schematic writes
    /// onto the footprint, so the board writer writes it too. Filled by the board loader from the stored or derived schematic. Never part of an intent.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub symbol_links: BTreeMap<String, SymbolLink>,
    #[serde(default)]
    pub clusters: Vec<Cluster>,
    #[serde(default)]
    pub placement_rules: Vec<PlacementRule>,
    #[serde(default)]
    pub stackup: Option<Stackup>,
    #[serde(default)]
    pub impedance_targets: Vec<ImpedanceTarget>,
    /// Explicit footprint definitions; anything not listed here falls to
    /// the built-in package library (`footprint::builtin`).
    #[serde(default)]
    pub footprints: Vec<Footprint>,
    /// A placed footprint's own pads, when the board edited them (Pad Properties): reference -> the footprint as that instance has it
    /// ([`fp_edit::patched_footprint`]). Filled by the board's loader from `DrawingsSection::footprint_edits`; [`ConstraintModel::footprint_of`]
    /// answers with it first, so the gates, the router and the exports all see the edited pad. Never part of an intent.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub instance_footprints: BTreeMap<String, Footprint>,
    /// The references of the footprints whose 3D models the board edited (the 3D Models tab: `FootprintEdit::models3d`). The list is then the footprint's own in
    /// `instance_footprints`, whole, and an empty one means no model at all -- not the generic model of the package, which a footprint with no list of its own
    /// is shown with (`eda_kicad::part_models`). Filled by the board's loader beside `instance_footprints`. Never part of an intent.
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub edited_models: std::collections::BTreeSet<String>,
    /// The silkscreen, fab body and texts of the installed KiCad footprint a part's *built-in* package stands for, fitted onto the built-in pads
    /// (reference -> [`fp_art::FpArt`]): `0603` on an `R` is `Resistor_SMD:R_0603_1608Metric`, and the built-in pads have no outline of their own. Filled by the
    /// library loader (`eda_kicad::resolve_library_footprints_with`), the way the 3D model of such a part is found; [`ConstraintModel::library_footprint_of`]
    /// puts it on the built-in footprint it returns. Never part of an intent.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub installed_art: BTreeMap<String, fp_art::FpArt>,
    /// The installed KiCad footprint a part's *built-in* package stands for, whole -- its pads, art, courtyard and models (reference -> footprint): the one
    /// the board names (`footprint::footprint_lib_id`), so the board carries that footprint's pads and not the built-in approximation of them (KiCad's Update
    /// Footprints from Library then changes nothing). Filled by the library loader when the installed library has the footprint and it has the built-in's pad
    /// numbers; [`ConstraintModel::library_footprint_of`] answers with it before the built-in. Never part of an intent.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub installed_footprints: BTreeMap<String, Footprint>,
    /// Resolved library symbols, keyed by their own `lib_id`: filled in by
    /// `eda-kicad`'s symbol-library loader (real installed `.kicad_sym`
    /// files, falling back to `symbol::builtin`) before the schematic is
    /// exported, exactly the way `footprints` is filled in by
    /// `resolve_library_footprints` before placement. A part not covered
    /// here falls back to a synthesized generic box at export time.
    #[serde(default)]
    pub symbols: Vec<LibSymbol>,
    /// The simulation fields (`Sim.Device`, `Sim.Type`, `Sim.Pins`, `Sim.Params`, `Sim.Library`, `Sim.Name`, ...) a resolved library symbol carries, by `lib_id`, as
    /// its `.kicad_sym` has them (`Simulation_SPICE:VSIN` has `Sim.Device V`, `Sim.Type SIN`, ...). KiCad copies a library symbol's fields onto a symbol it places;
    /// the schematic writer gives a symbol the ones it has none of, so kicad-cli's SPICE netlist (`SIM_LIB_MGR::CreateModel` reads the instance's fields) models
    /// it. Filled by the symbol-library loader. Never part of an intent.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub symbol_sim_fields: BTreeMap<String, Vec<(String, String)>>,
    /// The library symbols of [`Self::symbols`] as their library has them, whole and flattened (`LIB_SYMBOL::Flatten`), by `lib_id`: every field with its
    /// place and look, the flags, the graphics and pins in the library's own frame. The schematic writer embeds them in the sheet's `(lib_symbols ..)` cache
    /// as they are, as `SCH_SCREEN::Append` caches a placed symbol's library symbol (`SCH_IO_KICAD_SEXPR_LIB_CACHE::SaveSymbol`), so kicad-cli's ERC finds
    /// the copy equal to the library's (`ERCE_LIB_SYMBOL_MISMATCH`). Filled beside [`Self::symbols`] by the symbol-library loader and by the project
    /// library's published entries; a symbol with no entry here (a built-in, a generated one) is written from [`Self::symbols`]. Never part of an intent.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub library_symbols: BTreeMap<String, ir::LibrarySymbol>,
    /// Board rules consumed by the placer, router and routing gates.
    #[serde(default)]
    pub board: BoardRules,
    /// What the solver may change on its own when the rules as written do
    /// not route (see `eda solve`). Absent = nothing: the board is built
    /// exactly as specified or fails.
    #[serde(default)]
    pub allow: Allowances,
    /// Stage choices and placement tuning (see [`SolverSettings`]); router
    /// tuning lives in `board.tuning`.
    #[serde(default)]
    pub solver: SolverSettings,
}

fn write_intent_schema<S: serde::Serializer>(_: &u32, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_u32(INTENT_SCHEMA_VERSION)
}

impl Serialize for ConstraintModel {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        ConstraintModel::serialize(self, s)
    }
}

/// Reads an intent of either version: a version 1 one (no `schema`) has every length x1000 as it is read (`crate::units::read_versioned`), as
/// `ir::Design`'s reader does for a design file.
impl<'de> crate::units::Versioned<'de> for ConstraintModel {
    fn derived<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        ConstraintModel::deserialize(d)
    }
}

impl<'de> Deserialize<'de> for ConstraintModel {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let (mut model, stated): (ConstraintModel, _) = crate::units::read_versioned(d, INTENT_SCHEMA_VERSION, false)?;
        if stated.is_none() && model.schema >= INTENT_SCHEMA_VERSION {
            return Err(serde::de::Error::custom("`schema` has to be the first key of an intent: what came before it was read as micrometres"));
        }
        model.schema = INTENT_SCHEMA_VERSION;
        Ok(model)
    }
}

/// Design-rule latitude granted to the solver. Every field is an upper or
/// lower bound the user is willing to accept; the solver walks the
/// cheapest-first ladder of variants inside these bounds and takes the
/// first one that passes every gate, logging each attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Allowances {
    /// Most copper layers the solver may go to (2 or 4). None = as written.
    #[serde(default)]
    pub max_layers: Option<usize>,
    /// Narrowest track the solver may fall back to, nm. None = as written.
    #[serde(default)]
    #[serde(deserialize_with = "crate::units::de")]
    pub min_track: Option<ir::Nm>,
    /// Smallest clearance the solver may fall back to, nm. None = as written.
    #[serde(default)]
    #[serde(deserialize_with = "crate::units::de")]
    pub min_clearance: Option<ir::Nm>,
    /// Placers the solver may try, in preference order (`anneal`, `cypress`).
    /// Empty = only the one given on the command line.
    #[serde(default)]
    pub placers: Vec<String>,
}

/// Physical design rules. Integer nanometres throughout.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoardRules {
    /// Routing grid pitch.
    #[serde(default = "d_grid")]
    #[serde(deserialize_with = "crate::units::de")]
    pub grid: ir::Nm,
    #[serde(default = "d_track")]
    #[serde(deserialize_with = "crate::units::de")]
    pub track_width: ir::Nm,
    #[serde(default = "d_clearance")]
    #[serde(deserialize_with = "crate::units::de")]
    pub clearance: ir::Nm,
    #[serde(default = "d_via_drill")]
    #[serde(deserialize_with = "crate::units::de")]
    pub via_drill: ir::Nm,
    #[serde(default = "d_via_dia")]
    #[serde(deserialize_with = "crate::units::de")]
    pub via_diameter: ir::Nm,
    /// Copper layer names, outer first: `["F.Cu", "B.Cu"]`.
    #[serde(default = "d_layers")]
    pub layers: Vec<String>,
    /// Per-class track width and routing order. A board without classes
    /// routes every net at `track_width` in one undifferentiated pass,
    /// which is not how anyone lays out a board: power wants copper, and
    /// wants it before the signals have taken the channels.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub net_classes: Vec<NetClass>,
    /// Board outline override, nm. When absent the placer sizes a rectangle.
    #[serde(default)]
    pub outline: Option<Vec<ir::Point>>,
    /// Refdes silkscreen font size override, nm. None = 1/40 of the shorter
    /// board side, clamped to 0.6..=1 mm (KiCad's default text is 1 mm; on
    /// a 100 mm board the unclamped rule gave 2.5 mm labels that dwarfed
    /// every passive and sealed their pads).
    #[serde(default)]
    #[serde(alias = "refdes_font_um", deserialize_with = "crate::units::de")]
    pub refdes_font_nm: Option<ir::Nm>,
    /// Copper pours. A poured net is not track-routed at all: its pads
    /// reach each other through the plane, which is how every real board
    /// carries GND. Declaring one is a claim the gates then have to check
    /// -- an unreachable pad is a hard fail, not a silent island.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pours: Vec<Pour>,
    /// Routing tuning. Every value has a default; all are settable here.
    #[serde(default)]
    pub tuning: RoutingTuning,
    /// Minimum edge-to-edge gap between two drilled holes (KiCad's
    /// `hole_to_hole_min`, default 0.25 mm) — mechanical, not electrical:
    /// applies between any two round-drilled pads/vias regardless of net.
    #[serde(default = "d_hole_to_hole_min")]
    #[serde(alias = "hole_to_hole_min_um", deserialize_with = "crate::units::de")]
    pub hole_to_hole_min_nm: ir::Nm,
    /// Minimum clearance from a drilled hole's edge to other copper (KiCad's
    /// `hole_clearance`, default 0.25 mm).
    #[serde(default = "d_hole_clearance")]
    #[serde(alias = "hole_clearance_um", deserialize_with = "crate::units::de")]
    pub hole_clearance_nm: ir::Nm,
    /// `BOARD_DESIGN_SETTINGS::m_CopperEdgeClearance` as DRC checks it
    /// (`rules.min_copper_edge_clearance` in the `.kicad_pro`, or a legacy
    /// board's `(setup (edge_clearance ..))`); `None` = KiCad's 0.5 mm
    /// default. Separate from `tuning.edge_clearance_nm`, which is the
    /// placer/router's own keep-back and stays floored at 0.5 mm.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(alias = "copper_edge_clearance_um", deserialize_with = "crate::units::de")]
    pub copper_edge_clearance_nm: Option<ir::Nm>,
    /// Minimum silkscreen-to-silkscreen (and silk-to-exposed-copper)
    /// clearance (KiCad's `silk_clearance`, default 0).
    #[serde(default = "d_silk_clearance")]
    #[serde(alias = "silk_clearance_um", deserialize_with = "crate::units::de")]
    pub silk_clearance_nm: ir::Nm,
    /// Minimum copper annular ring width on a via or plated through-hole pad
    /// (KiCad's `via_min_annular_width`; factory default derives from
    /// `(via_diameter - via_drill) / 2`, i.e. exactly the via's own nominal
    /// ring, so a via routed at the board's own default via size never
    /// trips it).
    #[serde(default = "d_annular_width_min")]
    #[serde(alias = "annular_width_min_um", deserialize_with = "crate::units::de")]
    pub annular_width_min_nm: ir::Nm,
    /// Minimum silkscreen text height (KiCad's `min_silk_text_height`,
    /// factory default 0.8 mm = 80% of the 1 mm default silk text size).
    #[serde(default = "d_min_silk_text_height")]
    #[serde(alias = "min_silk_text_height_um", deserialize_with = "crate::units::de")]
    pub min_silk_text_height_nm: ir::Nm,
    /// Minimum silkscreen text stroke thickness (KiCad's
    /// `min_silk_text_thickness`, factory default 0.08 mm = 80% of the
    /// 0.1 mm default silk text width).
    #[serde(default = "d_min_silk_text_thickness")]
    #[serde(alias = "min_silk_text_thickness_um", deserialize_with = "crate::units::de")]
    pub min_silk_text_thickness_nm: ir::Nm,
    /// `bds.m_TrackMinWidth`: the board-wide absolute track-width floor
    /// (KiCad's `rules.min_track_width` in a `.kicad_pro`, or the legacy
    /// `(setup (trace_min ...))` token in a bare `.kicad_pcb`), factory
    /// default 0.2 mm. Independent of any net class: a net class's own
    /// `track_width` (on [`NetClass`], falling back to this struct's own
    /// [`track_width`](Self::track_width)) is only ever the *nominal*
    /// width a new route is drawn at -- `nc->GetTrackWidth()` becomes a
    /// constraint's advisory `Opt`, never its `Min`, in
    /// `DRC_ENGINE::loadImplicitRules` (`pcbnew/drc/drc_engine.cpp`, read
    /// directly from the source: every per-netclass `TRACK_WIDTH_CONSTRAINT`
    /// rule sets `Min` to this same board-wide floor, never to the class's
    /// own width). Conflating the two -- checking every track against its
    /// net class's nominal width as if it were this floor -- was GAPS.md
    /// #10, responsible for ~2900 false positives on a single QA board
    /// (`issue11814`) alone; see `eda_drc::constraints::track_width_min`.
    #[serde(default = "d_track_width_min")]
    #[serde(alias = "track_width_min_um", deserialize_with = "crate::units::de")]
    pub track_width_min_nm: ir::Nm,
    /// `bds.m_MinClearance`: an absolute board-wide copper clearance floor
    /// that applies on top of every net-class clearance value (KiCad's
    /// `rules.min_clearance`; factory default 0, a no-op on most boards,
    /// but real projects do raise it). Distinct from
    /// [`clearance`](Self::clearance), which is the *netclass* default/
    /// fallback value (itself a real `CLEARANCE_CONSTRAINT`, not merely
    /// advisory, unlike track width) -- see `eda_drc::constraints::clearance`.
    #[serde(default)]
    #[serde(alias = "min_clearance_um", deserialize_with = "crate::units::de")]
    pub min_clearance_nm: ir::Nm,
    /// `bds.m_ViasMinSize`: the absolute via-diameter floor (KiCad's
    /// `rules.min_via_diameter`), independent of any net class's own
    /// nominal via size ([`via_diameter`](Self::via_diameter)/
    /// `NetClass::via_diameter`) -- same nominal-vs-minimum distinction as
    /// [`track_width_min_nm`](Self::track_width_min_nm).
    #[serde(default = "d_via_diameter_min")]
    #[serde(alias = "via_diameter_min_um", deserialize_with = "crate::units::de")]
    pub via_diameter_min_nm: ir::Nm,
    /// `bds.m_MinThroughDrill`: the absolute through-hole/via-drill floor
    /// (KiCad's `rules.min_through_hole_diameter`), independent of any net
    /// class's own nominal drill ([`via_drill`](Self::via_drill)/
    /// `NetClass::via_drill`).
    #[serde(default = "d_via_drill_min")]
    #[serde(alias = "via_drill_min_um", deserialize_with = "crate::units::de")]
    pub via_drill_min_nm: ir::Nm,
    /// Per-DRC-type severity overrides, imported from a `.kicad_pro`'s
    /// `board.design_settings.rule_severities` (KiCad 7+ JSON project
    /// settings -- `BOARD_DESIGN_SETTINGS`'s `rule_severities` `PARAM_LAMBDA`,
    /// `pcbnew/board_design_settings.cpp`). Keyed by the same settings-key
    /// string as `eda_drc::ErrorType::key()`; valued `"error"`/`"warning"`/
    /// `"ignore"` exactly as `SeverityToString`/`SeverityFromString`
    /// (`common/widgets/ui_common.cpp`) round-trip them. Empty = every type
    /// keeps this port's own `ErrorType::default_severity()`, matching a
    /// board with no sidecar project. KiCad always writes the *complete*
    /// resolved table on save (every known type, not just user-touched
    /// ones), so this is populated wholesale from the project file, never
    /// merged key-by-key -- see `eda_kicad::merge_project_rule_severities`.
    /// A type set to `"ignore"` here means KiCad never even runs that
    /// check: kicad-cli (which gets these in the exported project file)
    /// reports nothing of that type at all, not a de-prioritized version
    /// of it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub rule_severities: BTreeMap<String, String>,
    /// A `.kicad_dru` custom-rule file found next to an imported board
    /// (`eda_kicad::parse_custom_rules`, ported from `drc_rule_parser.cpp`),
    /// kept verbatim (task item 4: "Store rules in the IR (text plus
    /// parsed); KiCad files stay derived") so a rule this port's evaluator
    /// subset does not understand is still visible on the model rather than
    /// silently dropped, even though only [`custom_rules`](Self::custom_rules)
    /// is actually evaluated. `None` = no sidecar `.kicad_dru` (the
    /// overwhelming majority of boards).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_rules_text: Option<String>,
    /// The parsed subset of `custom_rules_text`'s rules -- see
    /// [`CustomRule`] and `eda_drc::pcbexpr` (the PCBEXPR condition
    /// evaluator subset that reads `condition` back out at DRC time).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub custom_rules: Vec<CustomRule>,
    /// Whether `eda_kicad::import_kicad_pcb` found the board outline's
    /// Edge.Cuts graphics chained into a genuinely closed loop
    /// (`ImportNotes::outline_open`, negated, carried forward here since
    /// that struct itself is import-time-only and does not reach
    /// the checks). `None` = not applicable/not tracked -- a board
    /// this workspace's own pipeline produced (always a clean closed
    /// rectangle by construction), an outline reconstructed from a single
    /// `gr_poly`/`gr_circle` (inherently closed), or a `design.json`
    /// written before this field existed. Lives on `BoardRules` rather
    /// than `PlacementSection` (the more obvious home for an outline-shape
    /// fact) because the latter has no `Default` impl and is built via a
    /// full field literal in several `crates/pns`/`crates/freeroute`
    /// router files this task was told to leave alone -- adding a
    /// required field there would have forced edits across all of them
    /// for one DRC check. See `providers::outline`'s doc comment for why
    /// this -- not a guess from the point list alone -- is the only
    /// faithful way to know this at DRC time: an implicitly-closed polygon
    /// (first point not repeated as the last, this model's own convention
    /// for *every* board) and a genuinely broken import-time chain are
    /// geometrically indistinguishable from the point list by itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outline_closed: Option<bool>,
    /// Board-level solder-mask settings (`BOARD_DESIGN_SETTINGS`'s
    /// `m_SolderMaskExpansion`/`m_SolderMaskMinWidth`/
    /// `m_SolderMaskToCopperClearance`/`m_AllowSoldermaskBridgesInFPs`/
    /// `m_TentVias*`), read by `eda_drc`'s solder-mask provider.
    #[serde(default, skip_serializing_if = "SolderMaskRules::is_default")]
    pub solder_mask: SolderMaskRules,

    // ---- the rest of Board Setup (`rules::RulesOverlay` edits these; the defaults are KiCad's own) ----
    /// `rules.min_connection`: the narrowest copper neck a connection may have. KiCad's default is 0.
    #[serde(default, skip_serializing_if = "is_zero_nm")]
    #[serde(alias = "min_connection_um", deserialize_with = "crate::units::de")]
    pub min_connection_nm: ir::Nm,
    /// `rules.min_microvia_diameter`.
    #[serde(default = "d_microvia_diameter_min")]
    #[serde(alias = "microvia_diameter_min_um", deserialize_with = "crate::units::de")]
    pub microvia_diameter_min_nm: ir::Nm,
    /// `rules.min_microvia_drill`.
    #[serde(default = "d_microvia_drill_min")]
    #[serde(alias = "microvia_drill_min_um", deserialize_with = "crate::units::de")]
    pub microvia_drill_min_nm: ir::Nm,
    /// `rules.min_groove_width`.
    #[serde(default, skip_serializing_if = "is_zero_nm")]
    #[serde(alias = "min_groove_width_um", deserialize_with = "crate::units::de")]
    pub min_groove_width_nm: ir::Nm,
    /// `rules.min_resolved_spokes`: fewer connected thermal spokes than this is a starved thermal.
    #[serde(default = "d_min_resolved_spokes")]
    pub min_resolved_spokes: u32,
    /// `rules.max_error`: how closely arcs are approximated by segments (`ARC_HIGH_DEF`, 5 um).
    #[serde(default = "d_max_error")]
    #[serde(alias = "max_error_um", deserialize_with = "crate::units::de")]
    pub max_error_nm: ir::Nm,
    /// `rules.use_height_for_length_calcs`.
    #[serde(default = "d_true")]
    pub use_height_for_length_calcs: bool,
    /// `zones_allow_external_fillets`.
    #[serde(default)]
    pub zones_allow_external_fillets: bool,
    /// Whether the `*_min_nm` constraints above were stated -- by a `.kicad_pro` the board came with or by Board
    /// Setup -- rather than left at KiCad's factory values. A board built from an intent never states them, and
    /// its derived `.kicad_pro` lowers them to the narrowest class it uses (an escape class routed under the
    /// default 0.2 mm is not a violation of rules nobody wrote); a stated floor is written exactly.
    #[serde(default, skip_serializing_if = "is_false")]
    pub constraints_explicit: bool,
    /// `BOARD_DESIGN_SETTINGS::GetBoardThickness()`, nm: the board's thickness in the `.kicad_pcb`'s
    /// `(general (thickness ..))` and the 3D export. KiCad's default is 1.6 mm.
    #[serde(default = "d_board_thickness")]
    #[serde(alias = "board_thickness_um", deserialize_with = "crate::units::de")]
    pub board_thickness_nm: ir::Nm,
    /// Text & Graphics > Defaults: the line widths and text the layer classes start from.
    #[serde(default, skip_serializing_if = "rules::TextGraphicsDefaults::is_default")]
    pub text_graphics: rules::TextGraphicsDefaults,
    /// The Default net class as Board Setup shows it: its microvia and differential-pair sizes, which have no
    /// board-wide field of their own. Its track width, clearance and via size are `track_width`, `clearance`,
    /// `via_diameter` and `via_drill` above.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_class: Option<NetClass>,
    /// Board Editor Layers: the non-copper layers the board has, the names the user gave its layers and their types (`layers`, above, is the copper stack).
    /// KiCad's own start (every standard technical layer, nothing renamed) when nobody opened the page.
    #[serde(default, skip_serializing_if = "layers::LayerSetup::is_default")]
    pub layer_setup: layers::LayerSetup,
    /// Text & Graphics > Formatting: the dash and gap ratios of dashed lines and the "apply board defaults to footprint .." boxes.
    #[serde(default, skip_serializing_if = "setup_pages::FormattingSettings::is_default")]
    pub formatting: setup_pages::FormattingSettings,
    /// Board Stackup > Zone Hatch Offsets: per copper layer, how far a hatched zone's pattern is moved. Only the layers that have an offset.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub hatch_offsets: setup_pages::HatchOffsets,
    /// Design Rules > Length-tuning Patterns: what a tuning pattern of each kind starts from.
    #[serde(default, skip_serializing_if = "setup_pages::TuningPatterns::is_default")]
    pub tuning_patterns: setup_pages::TuningPatterns,
    /// Design Rules > Tuning Profiles: the profiles and the profile each net class names.
    #[serde(default, skip_serializing_if = "setup_pages::TuningProfiles::is_empty")]
    pub tuning_profiles: setup_pages::TuningProfiles,
    /// Component Classes (`COMPONENT_CLASS_SETTINGS`): the project's rules that give footprints a class, and whether sheets do. The classes a board file gives its own
    /// footprints are `FootprintExtra::component_classes`. Read from and written to the project; Board Setup > Component Classes edits it (`RulesOverlay::component_classes`).
    #[serde(default, skip_serializing_if = "component_classes::ComponentClassSettings::is_default")]
    pub component_classes: component_classes::ComponentClassSettings,
    /// The schematic's share of each net class, by class name (`Default` for the Default class): the wire and bus widths, the colour and the line style
    /// Schematic Setup > Net Classes edits (`PANEL_SETUP_NETCLASSES` with `aIsEEschema`; `NETCLASS::GetWireWidth` ...). A class with no entry sets none of
    /// them. Read from a project's `net_settings.classes[]`, written back to the derived project, and drawn on the sheet ([`Self::sch_look_of`]). Additive.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub net_class_schematic: BTreeMap<String, sch_setup::NetClassSchematic>,
    /// Each class's PCB colour (`NETCLASS::GetPcbColor`, the project's `net_settings.classes[].pcb_color`) once Board Setup's Net Classes page or the Appearance
    /// panel set it in the design (`RulesOverlay::net_classes`' `pcb_colors`); `None` leaves the colours of `appearance.json` in force. Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub net_class_pcb_colors: Option<BTreeMap<String, String>>,
}

fn is_zero_nm(v: &ir::Nm) -> bool {
    *v == Nm::ZERO
}

fn is_false(v: &bool) -> bool {
    !*v
}

/// The board-wide solder-mask settings `drc_test_provider_solder_mask.cpp`
/// consumes. Defaults are KiCad's factory values (all margins 0, vias
/// tented on both sides -- `BOARD_DESIGN_SETTINGS::BOARD_DESIGN_SETTINGS`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SolderMaskRules {
    /// `m_SolderMaskExpansion`: `(setup (pad_to_mask_clearance ..))`.
    #[serde(default)]
    #[serde(alias = "expansion_um", deserialize_with = "crate::units::de")]
    pub expansion_nm: ir::Nm,
    /// `m_SolderMaskMinWidth`: `(setup (solder_mask_min_width ..))` -- the
    /// "web width" the bridge test and whole-board-mask silk test use.
    #[serde(default)]
    #[serde(alias = "min_width_um", deserialize_with = "crate::units::de")]
    pub min_width_nm: ir::Nm,
    /// `m_SolderMaskToCopperClearance`: `.kicad_pro`
    /// `rules.solder_mask_to_copper_clearance`.
    #[serde(default)]
    #[serde(alias = "to_copper_clearance_um", deserialize_with = "crate::units::de")]
    pub to_copper_clearance_nm: ir::Nm,
    /// `m_AllowSoldermaskBridgesInFPs`.
    #[serde(default)]
    pub allow_bridges_in_footprints: bool,
    /// `m_TentViasFront` / `m_TentViasBack` (default true).
    #[serde(default = "d_true")]
    pub tent_vias_front: bool,
    #[serde(default = "d_true")]
    pub tent_vias_back: bool,
    /// `m_SolderPasteMargin`: `(setup (pad_to_paste_clearance ..))`, the absolute paste margin, nm.
    #[serde(default)]
    #[serde(alias = "paste_margin_um", deserialize_with = "crate::units::de")]
    pub paste_margin_nm: ir::Nm,
    /// `m_SolderPasteMarginRatio`: `(setup (pad_to_paste_clearance_ratio ..))`, the margin as a fraction of the pad.
    #[serde(default)]
    pub paste_margin_ratio: f64,
}

fn d_true() -> bool {
    true
}

impl Default for SolderMaskRules {
    fn default() -> Self {
        SolderMaskRules { expansion_nm: Nm::ZERO, min_width_nm: Nm::ZERO, to_copper_clearance_nm: Nm::ZERO, allow_bridges_in_footprints: false, tent_vias_front: true, tent_vias_back: true, paste_margin_nm: Nm::ZERO, paste_margin_ratio: 0.0 }
    }
}

impl SolderMaskRules {
    pub fn is_default(&self) -> bool {
        *self == SolderMaskRules::default()
    }
}

/// One `(rule ...)` block from a `.kicad_dru` file
/// (`pcbnew/drc/drc_rule_parser.cpp`'s `DRC_RULE`), reduced to the fields
/// this port can actually apply. `condition`/`layer` are kept as the raw
/// PCBEXPR text KiCad itself would store there; `eda_drc::pcbexpr` parses
/// and evaluates `condition` against a specific item pair at DRC time
/// (parsed once per rule per run today, not cached -- real `.kicad_dru`
/// files are a handful of rules, not thousands). A field this parser could
/// not find in the file is `None`/empty, never a guessed default -- a rule
/// with no recognized `constraint` type, in particular, is kept (so it is
/// still visible in `custom_rules_text`) but never matches anything in
/// `eda_drc`'s application of it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct CustomRule {
    pub name: String,
    /// KiCad's own constraint-type keyword: `"clearance"`, `"hole_clearance"`,
    /// `"track_width"`, `"hole_to_hole"`, `"silk_clearance"`,
    /// `"edge_clearance"`, `"annular_width"`, `"disallow"`, `"assertion"`,
    /// and others this crate's evaluator does not act on (see
    /// `eda_drc::custom_rules`'s doc comment for exactly which do).
    pub constraint_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "crate::units::de")]
    pub min: Option<ir::Nm>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "crate::units::de")]
    pub max: Option<ir::Nm>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "crate::units::de")]
    pub opt: Option<ir::Nm>,
    /// `(layer "...")`, when the rule restricts itself to one layer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub severity: Option<String>,
    /// The raw PCBEXPR text of `(condition "...")`, unevaluated -- `None`
    /// means the rule applies unconditionally (matches every pair).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub condition: Option<String>,
}

/// One copper plane: a net flooded across a whole layer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pour {
    pub net: String,
    /// Stackup layer name ("B.Cu").
    pub layer: String,
}

impl BoardRules {
    /// Reject a board that cannot exist, at the door.
    ///
    /// Every value here is divided by, measured against, or indexed with
    /// somewhere downstream. A zero grid divides by zero; an empty stackup
    /// leaves the outer layers undefined; a via whose drill is wider than
    /// its pad has no annular ring to solder to. The readers used to cope
    /// -- `grid_nm.max(1)`, `layers.first().unwrap_or("F.Cu")` -- and
    /// coping means inventing a number nobody wrote down, then measuring
    /// the board against it and reporting the result as fact.
    ///
    /// Validating once at parse time is what makes those guesses
    /// unnecessary rather than merely discouraged. Every problem is
    /// reported, not just the first: an agent fixing one value at a time
    /// across a dozen runs learns nothing a single list would not tell it.
    pub fn validate(&self) -> Vec<CheckResult> {
        let mut out = Vec::new();
        let mut bad = |what: &str, why: String| {
            out.push(CheckResult::fail("board_rules", format!("board.{what}"), why));
        };
        if self.grid <= Nm::ZERO {
            bad("grid", format!("routing grid is {} nm; it is the divisor for every cell index on the board", self.grid));
        }
        if self.track_width <= Nm::ZERO {
            bad("track_width", format!("track width is {} nm; copper with no width has no clearance either", self.track_width));
        }
        if self.clearance < Nm::ZERO {
            bad("clearance", format!("clearance is {} nm; a negative gap is copper overlapping on purpose", self.clearance));
        }
        if self.layers.is_empty() {
            bad("layers", "board declares no copper layers; there is no such thing as a default stackup".into());
        }
        {
            let mut seen = std::collections::HashSet::new();
            for l in &self.layers {
                if !seen.insert(l) {
                    bad("layers", format!("copper layer {l:?} is listed twice; layer order is the stackup"));
                }
            }
        }
        if self.via_diameter <= Nm::ZERO || self.via_drill <= Nm::ZERO {
            bad("via", format!("via is {} nm across a {} nm drill; both have to be positive", self.via_diameter, self.via_drill));
        } else if self.via_drill >= self.via_diameter {
            bad(
                "via_drill",
                format!(
                    "via drill {} nm is not smaller than the {} nm pad, so the via has no annular ring: \
                     nothing for the plating to land on",
                    self.via_drill, self.via_diameter
                ),
            );
        }
        if let Some(o) = &self.outline {
            if o.len() < 3 {
                bad("outline", format!("board outline has {} point(s); a board is at least a triangle", o.len()));
            }
        }
        for c in &self.net_classes {
            if let Some(w) = c.track_width {
                if w <= Nm::ZERO {
                    bad("net_classes", format!("net class {:?} sets a track width of {w} nm", c.name));
                }
            }
            if let Some(cl) = c.clearance {
                if cl < Nm::ZERO {
                    bad("net_classes", format!("net class {:?} sets a clearance of {cl} nm", c.name));
                }
            }
        }
        for p in &self.pours {
            if !self.layers.contains(&p.layer) {
                bad(
                    "pours",
                    format!("pour on net {:?} names layer {:?}, which is not in the stackup {:?}", p.net, p.layer, self.layers),
                );
            }
        }
        self.tuning.validate(&mut out);
        out
    }

    /// Refdes font for this board: the override, else 1/40 of the shorter
    /// rendered side (outline bbox + 2 mm margin), clamped to 0.6..=1 mm.
    pub fn refdes_font(&self, outline: &[ir::Point]) -> ir::Nm {
        if let Some(f) = self.refdes_font_nm {
            return f;
        }
        let (mut x0, mut y0, mut x1, mut y1) = (ir::Nm::MAX, ir::Nm::MAX, ir::Nm::MIN, ir::Nm::MIN);
        for p in outline {
            x0 = x0.min(p.x);
            y0 = y0.min(p.y);
            x1 = x1.max(p.x);
            y1 = y1.max(p.y);
        }
        if outline.is_empty() {
            return Nm::new(600_000);
        }
        let m = 2_000_000;
        let (vw, vh) = (x1 - x0 + Nm::new(2 * m), y1 - y0 + Nm::new(2 * m));
        (vw.min(vh) / 40).clamp(Nm::new(600_000), Nm::new(1_000_000))
    }
}

/// The routing rules' tunable distances, with defaults. nm, and cells of
/// the board's routing grid for the placement preflight.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct RoutingTuning {
    /// Copper-to-board-edge clearance (KiCad's default 0.5 mm).
    #[serde(alias = "edge_clearance_um", deserialize_with = "crate::units::de")]
    pub edge_clearance_nm: ir::Nm,
    /// Same-footprint SMD pad gaps narrower than this are kept clear of
    /// tracks.
    #[serde(alias = "between_pads_max_gap_um", deserialize_with = "crate::units::de")]
    pub between_pads_max_gap_nm: ir::Nm,
    /// Cells a pad's free pocket must reach (or a via site / own pad) to
    /// pass the placement preflight.
    pub preflight_reach_cells: usize,
    /// Passes the post-route optimizer may make, rerouting each via and
    /// trace for fewer vias and less copper; it stops sooner once a pass
    /// improves the board too little. 0 skips it.
    pub optimizer_passes: u32,
    /// The autoroute treats each copper zone of the design as an obstacle
    /// to the other nets, which then keep their clearance from it instead
    /// of crossing it; the zone's own net still connects to it. This is
    /// FreeRouting's Route Parameter "ignore conduction areas" switched off
    /// (`RoutingBoard.change_conduction_is_obstacle`), for the design's
    /// zones only: the intent's whole-board pours (`BoardRules::pours`) stay
    /// crossable, as their backbone pass expects, and so does a plane (a
    /// zone on a layer typed `power`), whose layer is out of routing and
    /// which the other nets' vias pass through.
    ///
    /// On by default, unlike FreeRouting (whose CLI always lets other nets
    /// cross a zone, `BoardRules.ignoreConduction`): on a real board
    /// (`docs/parity/findings/dog-board-todo.md` item 12) signals routed
    /// across power pours cut them into islands -- an I2C line across the
    /// only copper between a servo shunt and its buck output. KiCad has no
    /// such switch: its Specctra export leaves the choice to FreeRouting.
    /// Off: other nets cross a zone and the refill flows round them.
    /// Written only when off, so an intent written before it reads and
    /// writes back the same.
    #[serde(skip_serializing_if = "routing_tuning_is_true")]
    pub zones_are_obstacles: bool,
}

fn routing_tuning_is_true(b: &bool) -> bool {
    *b
}

/// KiCad's default board-setup copper-to-edge clearance, which
/// `kicad-cli pcb drc` holds every pad, track and via to against Edge.Cuts.
pub const KICAD_EDGE_CLEARANCE_NM: ir::Nm = Nm::new(500_000);

impl RoutingTuning {
    /// How far copper keeps from the board edge: the tuning's clearance,
    /// never under KiCad's own.
    pub fn copper_edge_clearance(&self) -> ir::Nm {
        self.edge_clearance_nm.max(KICAD_EDGE_CLEARANCE_NM)
    }

    /// Reject a tuning that cannot describe a board: a zero here is a loop
    /// bound downstream. Checking once at the boundary is what lets every
    /// consumer use it without a guard.
    pub fn validate(&self, out: &mut Vec<CheckResult>) {
        if self.preflight_reach_cells == 0 {
            out.push(CheckResult::fail("board_rules", "board.tuning.preflight_reach_cells", "a pad pocket must reach 0 cells, which every buried pad satisfies"));
        }
    }
}
impl Default for RoutingTuning {
    fn default() -> Self {
        RoutingTuning { edge_clearance_nm: Nm::new(500_000), between_pads_max_gap_nm: Nm::new(2_000_000), preflight_reach_cells: 2000, optimizer_passes: 10, zones_are_obstacles: true }
    }
}

/// Stage choices and placement tuning the intent may set. Defaults apply
/// when absent; the CLI flags override when given explicitly.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct SolverSettings {
    /// `anneal` (default) or `cypress`.
    /// Which placer runs. Defaults to `build`, the gradual constructive
    /// placer: one part at a time, gates checked after each, so a
    /// failure is attributable to the step that caused it.
    ///
    /// `anneal` currently clears more of the ladder, but it clears it by
    /// shuffling a whole board until the score improves, which makes a
    /// remaining failure a property of the run rather than of any
    /// decision. Defaulting to `build` keeps the open failures in front
    /// of us instead of behind a placer that happens to pass.
    pub placer: String,
    /// Anneal placer: keep-apart margin around courtyards (routing channel
    /// space), moves per part, placement snap grid, all nm / counts.
    #[serde(alias = "place_spacing_um", deserialize_with = "crate::units::de")]
    pub place_spacing_nm: ir::Nm,
    pub place_moves_per_part: usize,
    #[serde(alias = "place_snap_um", deserialize_with = "crate::units::de")]
    pub place_snap_nm: ir::Nm,
    /// Cypress: weight of the synthetic proximity-rule nets.
    pub cypress_proximity_weight: f64,
    /// Cypress: shrink a rectangular `board.outline` (treated as the
    /// largest allowed board) until the parts' keep-out area is this
    /// fraction of the board, so a small design does not float in a big
    /// blank rectangle. 0 = keep the outline as written.
    pub fit_board_utilization: f64,
    /// How many placement seeds one rung of the solver's ladder may try
    /// before escalating. Placement is the cheap stage to repeat and most
    /// of its failures are near misses that a different arrangement
    /// clears; escalating re-places anyway, under coarser settings. 1 =
    /// the old single-shot behaviour.
    pub place_attempts: usize,
    /// Cut the board into functional modules and give each one a region
    /// before placing any part (see [`floorplan`]). This is how a human
    /// team lays out a board; on a hundred-part design it turns one large
    /// placement into a dozen small ones. Off by default: it changes the
    /// shape of every placement, so an intent opts in.
    #[serde(default)]
    pub floorplan: bool,
}
impl Default for SolverSettings {
    fn default() -> Self {
        SolverSettings { placer: "build".into(), place_spacing_nm: Nm::new(600_000), place_moves_per_part: 4000, place_snap_nm: Nm::new(100_000), cypress_proximity_weight: 50.0, fit_board_utilization: 0.25, place_attempts: 3, floorplan: false }
    }
}

/// Max courtyard gap, nm, from a decoupling capacitor to the IC it
/// decouples (shares both of its nets with). The placement gate judges it;
/// the placers pull toward it.
pub const DECOUPLING_MAX_GAP_NM: ir::Nm = Nm::new(3_000_000);

/// A part the placer can freely move or swap to uncross a stub: two pins,
/// not a connector or an IC.
pub fn is_free_two_pin(part: &Part) -> bool {
    part.pins.len() == 2 && !part.reference.starts_with('J') && !part.reference.starts_with('U')
}

/// Decoupling pairs: a 2-pin `C…` part between a power net and a ground
/// net (judged by the pin kinds on those nets), and a `U…` part that has
/// pins on both. A cap from a signal net to ground is a filter, not
/// decoupling. Shared by the gate and the placers.
pub fn decoupling_pairs(model: &ConstraintModel) -> Vec<(String, String)> {
    let net_of_pin: std::collections::HashMap<&str, &str> =
        model.nets.iter().flat_map(|n| n.pins.iter().map(move |p| (p.as_str(), n.name.as_str()))).collect();
    let kind_of_pin: std::collections::HashMap<String, PinKind> =
        model.parts.iter().flat_map(|p| p.pins.iter().map(move |pin| (format!("{}.{}", p.reference, pin.number), pin.kind))).collect();
    let net_kind = |name: &str| -> (bool, bool) {
        let Some(n) = model.nets.iter().find(|n| n.name == name) else { return (false, false) };
        let kinds: Vec<PinKind> = n.pins.iter().filter_map(|p| kind_of_pin.get(p).copied()).collect();
        (kinds.contains(&PinKind::Power), kinds.contains(&PinKind::Ground))
    };
    let mut pairs = Vec::new();
    for c in &model.parts {
        if !c.reference.starts_with('C') || c.pins.len() != 2 {
            continue;
        }
        let nets: Vec<&str> = c.pins.iter().filter_map(|p| net_of_pin.get(format!("{}.{}", c.reference, p.number).as_str()).copied()).collect();
        if nets.len() != 2 || nets[0] == nets[1] {
            continue;
        }
        let (k0, k1) = (net_kind(nets[0]), net_kind(nets[1]));
        let rail_to_ground = (k0.0 && k1.1) || (k1.0 && k0.1);
        if !rail_to_ground {
            continue;
        }
        for u in &model.parts {
            if !u.reference.starts_with('U') {
                continue;
            }
            let has = |net: &str| u.pins.iter().any(|p| net_of_pin.get(format!("{}.{}", u.reference, p.number).as_str()) == Some(&net));
            if has(nets[0]) && has(nets[1]) {
                pairs.push((c.reference.clone(), u.reference.clone()));
            }
        }
    }
    pairs
}
fn d_grid() -> ir::Nm { Nm::new(254_000) }
fn d_track() -> ir::Nm { Nm::new(200_000) }
fn d_clearance() -> ir::Nm { Nm::new(200_000) }
fn d_via_drill() -> ir::Nm { Nm::new(300_000) }
fn d_via_dia() -> ir::Nm { Nm::new(600_000) }
fn d_layers() -> Vec<String> { vec!["F.Cu".into(), "B.Cu".into()] }
fn d_hole_to_hole_min() -> ir::Nm { Nm::new(250_000) }
fn d_hole_clearance() -> ir::Nm { Nm::new(250_000) }
fn d_silk_clearance() -> ir::Nm { Nm::ZERO }
fn d_annular_width_min() -> ir::Nm { Nm::new(100_000) }
fn d_min_silk_text_height() -> ir::Nm { Nm::new(800_000) }
fn d_min_silk_text_thickness() -> ir::Nm { Nm::new(80_000) }
fn d_track_width_min() -> ir::Nm { Nm::new(200_000) }
fn d_via_diameter_min() -> ir::Nm { Nm::new(500_000) }
fn d_via_drill_min() -> ir::Nm { Nm::new(300_000) }
fn d_microvia_diameter_min() -> ir::Nm { Nm::new(200_000) }
fn d_microvia_drill_min() -> ir::Nm { Nm::new(100_000) }
fn d_min_resolved_spokes() -> u32 { 2 }
fn d_max_error() -> ir::Nm { Nm::new(5_000) }
fn d_board_thickness() -> ir::Nm { Nm::new(1_600_000) }
impl BoardRules {
    /// Every class whose pattern matches `net`, the one that takes precedence first. A class's place in the list is its priority (`panel_setup_netclasses.cpp` gives each class its row
    /// as `SetPriority( row )`, the Default class the lowest), and `NET_SETTINGS::makeEffectiveNetclass` sorts the matching ones by it.
    pub fn matching_classes(&self, net: &str) -> Vec<&NetClass> {
        self.net_classes.iter().filter(|c| c.matches(net)).collect()
    }

    /// The schematic look of `net` (`NET_SETTINGS::makeEffectiveNetclass` for the Eeschema settings): each of the wire width, bus width, colour and line
    /// style from the first class, in precedence order, that sets it, else from the Default class, whose unset ones are KiCad's defaults (6 and 12 mils, solid,
    /// no colour of its own). `SCH_LINE::GetPenWidth` / `GetLineColor` / `GetEffectiveLineStyle` draw a wire whose own stroke says nothing by it.
    pub fn sch_look_of(&self, net: &str) -> sch_setup::NetClassSchematic {
        let mut look = sch_setup::NetClassSchematic::default();
        for c in self.matching_classes(net) {
            if let Some(own) = self.net_class_schematic.get(&c.name) {
                look = look.or(own);
            }
        }
        look.or(&sch_setup::NetClassSchematic::default_class(self.net_class_schematic.get("Default")))
    }

    /// The class that owns `net` -- the one that takes precedence of those that match it -- if any. A net several classes match has the settings of all of them
    /// ([`Self::effective_class`]); this is the class it is listed under.
    pub fn class_of(&self, net: &str) -> Option<&NetClass> {
        self.net_classes.iter().find(|c| c.matches(net))
    }

    /// `NET_SETTINGS::GetEffectiveNetClass`: the classes `net` is in, highest priority first, with the Default class last when some setting of `net` comes from it. A net no
    /// class matches is in the Default class alone. `name` is `NETCLASS::GetName()` of the class KiCad makes of them: the names joined by a comma (one class: its own name).
    pub fn effective_class(&self, net: &str) -> EffectiveClass {
        let matching = self.matching_classes(net);
        let mut constituents: Vec<String> = matching.iter().map(|c| c.name.clone()).collect();
        // `addMissingDefaults`: the Default class joins when a setting is left that none of them sets (clearance, track width and the via sizes are always the Default's to give).
        let sets_all = |get: &dyn Fn(&NetClass) -> bool| matching.iter().any(|c| get(c));
        let needs_default = matching.is_empty()
            || !sets_all(&|c| c.clearance.is_some())
            || !sets_all(&|c| c.track_width.is_some())
            || !sets_all(&|c| c.via_diameter.is_some())
            || !sets_all(&|c| c.via_drill.is_some())
            || !sets_all(&|c| c.microvia_diameter.is_some())
            || !sets_all(&|c| c.microvia_drill.is_some())
            || !sets_all(&|c| c.diff_pair_width.is_some())
            || !sets_all(&|c| c.diff_pair_gap.is_some());
        if needs_default {
            constituents.push("Default".to_string());
        }
        let name = constituents.join(",");
        EffectiveClass { name, constituents }
    }

    /// `NETCLASS::GetTuningProfile` of the effective net class of `net` (`NET_SETTINGS::makeEffectiveNetclass`: the first of the classes in precedence order,
    /// the Default class last, that names one), and the profile of that name if the project has it (`TUNING_PROFILE_PARAMETERS_USER_DEFINED::GetTuningProfile`).
    pub fn tuning_profile_of(&self, net: &str) -> Option<&setup_pages::TuningProfile> {
        let effective = self.effective_class(net);
        let name = effective.constituents.iter().find_map(|c| self.tuning_profiles.class_profiles.get(c).filter(|n| !n.is_empty()))?;
        self.tuning_profiles.profiles.iter().find(|p| &p.name == name)
    }

    /// The value of a class setting for `net`: the first class in precedence order that sets it, else the Default class's.
    fn class_setting<T>(&self, net: &str, get: impl Fn(&NetClass) -> Option<T>) -> Option<T> {
        self.net_classes.iter().filter(|c| c.matches(net)).find_map(&get).or_else(|| self.default_class.as_ref().and_then(&get))
    }

    /// Track width `net` must be routed at.
    pub fn width_of(&self, net: &str) -> ir::Nm {
        self.class_setting(net, |c| c.track_width).unwrap_or(self.track_width)
    }

    /// Clearance `net`'s own copper keeps, to itself and to everything
    /// else. Absent from the net's class (or no class) = the board default.
    pub fn clearance_of(&self, net: &str) -> ir::Nm {
        self.class_setting(net, |c| c.clearance).unwrap_or(self.clearance)
    }

    /// Via copper diameter `net`'s vias should use. Absent from the net's
    /// class (or no class) = the board default.
    pub fn via_diameter_of(&self, net: &str) -> ir::Nm {
        self.class_setting(net, |c| c.via_diameter).unwrap_or(self.via_diameter)
    }

    /// Via drill diameter `net`'s vias should use. Absent from the net's
    /// class (or no class) = the board default.
    pub fn via_drill_of(&self, net: &str) -> ir::Nm {
        self.class_setting(net, |c| c.via_drill).unwrap_or(self.via_drill)
    }

    /// The microvia diameter and drill `net`'s class gives (`NETCLASS::HasuViaDiameter` / `GetuViaDiameter`, `HasuViaDrill` / `GetuViaDrill`): the first class in
    /// precedence order that sets each, else the Default class's; `None` where none does. KiCad 25ec2335 `PCB_VIA_STACK::GetNetclassViaSize` (UI-LEFT-3 X3-1).
    pub fn microvia_of(&self, net: &str) -> (Option<ir::Nm>, Option<ir::Nm>) {
        (self.class_setting(net, |c| c.microvia_diameter), self.class_setting(net, |c| c.microvia_drill))
    }

    /// Differential-pair trace width for `net`'s class. Unlike every
    /// resolver above, there is no board-wide `diff_pair_width` default
    /// field to fall back to (`NetClass::diff_pair_width` was carried
    /// additively on import with nothing reading it until now -- see that
    /// field's own doc comment); absent a class value (the Default class's
    /// included), this falls back to what KiCad's Default class always has
    /// (`netclass.cpp::NETCLASS::NETCLASS( .., aInitWithDefaults )`:
    /// `DEFAULT_DIFF_PAIR_WIDTH = pcbIUScale.mmToIU( 0.2 )`), since a KiCad
    /// board never lacks one. (`SIZES_SETTINGS`' constructor's 125 um only
    /// applies before there is a board; findings p5 F3-7.)
    pub fn diff_pair_width_of(&self, net: &str) -> ir::Nm {
        self.class_setting(net, |c| c.diff_pair_width).unwrap_or(Nm::new(200_000))
    }

    /// Differential-pair gap for `net`'s class -- see
    /// `diff_pair_width_of`'s own doc comment; KiCad's Default class has
    /// `DEFAULT_DIFF_PAIR_GAP = pcbIUScale.mmToIU( 0.25 )`.
    pub fn diff_pair_gap_of(&self, net: &str) -> ir::Nm {
        self.class_setting(net, |c| c.diff_pair_gap).unwrap_or(Nm::new(250_000))
    }

    /// Differential-pair via-to-via gap for `net`'s class -- upstream's
    /// `SIZES_SETTINGS::DiffPairViaGap()` defaults to "same as the trace
    /// gap" (`m_diffPairViaGapSameAsTraceGap(true)`), so this falls back to
    /// [`Self::diff_pair_gap_of`] when the class doesn't set one either (the
    /// Default class's `DEFAULT_DIFF_PAIR_VIAGAP` is 0.25 mm, its gap too).
    pub fn diff_pair_via_gap_of(&self, net: &str) -> ir::Nm {
        self.class_setting(net, |c| c.diff_pair_via_gap).unwrap_or_else(|| self.diff_pair_gap_of(net))
    }

    /// Widest track any net on this board can take. The router's clearance
    /// summaries are precomputed for one querying width, so they are built
    /// at this one: conservative for narrow nets, correct for every net.
    pub fn widest_track(&self) -> ir::Nm {
        self.net_classes.iter().filter_map(|c| c.track_width).fold(self.track_width, ir::Nm::max)
    }

    /// Routing order key: higher priority first. Power before signals.
    pub fn priority_of(&self, net: &str) -> i32 {
        self.class_of(net).map_or(0, |c| c.priority)
    }
}

impl Default for BoardRules {
    fn default() -> Self {
        BoardRules {
            grid: d_grid(), track_width: d_track(), clearance: d_clearance(), via_drill: d_via_drill(), via_diameter: d_via_dia(), layers: d_layers(),
            net_classes: Vec::new(), outline: None, refdes_font_nm: None, pours: Vec::new(), tuning: RoutingTuning::default(),
            hole_to_hole_min_nm: d_hole_to_hole_min(), hole_clearance_nm: d_hole_clearance(), silk_clearance_nm: d_silk_clearance(),
            annular_width_min_nm: d_annular_width_min(), min_silk_text_height_nm: d_min_silk_text_height(), min_silk_text_thickness_nm: d_min_silk_text_thickness(),
            track_width_min_nm: d_track_width_min(), min_clearance_nm: Nm::ZERO, via_diameter_min_nm: d_via_diameter_min(), via_drill_min_nm: d_via_drill_min(),
            rule_severities: BTreeMap::new(), custom_rules_text: None, custom_rules: Vec::new(), outline_closed: None,
            copper_edge_clearance_nm: None, solder_mask: SolderMaskRules::default(),
            min_connection_nm: Nm::ZERO, microvia_diameter_min_nm: d_microvia_diameter_min(), microvia_drill_min_nm: d_microvia_drill_min(), min_groove_width_nm: Nm::ZERO,
            min_resolved_spokes: d_min_resolved_spokes(), max_error_nm: d_max_error(), use_height_for_length_calcs: true, zones_allow_external_fillets: false,
            constraints_explicit: false, board_thickness_nm: d_board_thickness(), text_graphics: rules::TextGraphicsDefaults::default(), default_class: None,
            layer_setup: layers::LayerSetup::default(),
            formatting: setup_pages::FormattingSettings::default(), hatch_offsets: Default::default(), tuning_patterns: setup_pages::TuningPatterns::default(), tuning_profiles: Default::default(),
            component_classes: Default::default(),
            net_class_schematic: BTreeMap::new(),
            net_class_pcb_colors: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Part {
    /// Reference designator, unique: "U1", "C3".
    pub reference: String,
    #[serde(default)]
    pub mpn: Option<String>,
    /// LCSC catalog number ("C123456"), JLCPCB's own distributor key.
    /// Distinct from `mpn` -- a manufacturer part number is not what a
    /// specific distributor calls it -- and what a JLCPCB-format BOM/CPL
    /// actually keys the assembler's reels by. `None` prints as a blank
    /// "LCSC Part #" cell rather than a guess: an assembler cannot fill a
    /// missing part number from a value string, and a wrong one places the
    /// wrong part.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lcsc: Option<String>,
    #[serde(default)]
    pub value: Option<String>,
    #[serde(default)]
    pub package: Option<String>,
    /// KiCad footprint id, e.g. "Capacitor_SMD:C_0402_1005Metric".
    #[serde(default)]
    pub footprint: Option<String>,
    /// KiCad library symbol id, e.g. "Device:R" or "Regulator_Linear:AMS1117-3.3"
    /// -- overrides the by-kind default [`symbol::resolve_lib_id`] would
    /// otherwise pick.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
    /// Datasheet URL, carried onto the exported symbol instance's
    /// `Datasheet` field. Unset falls back to the resolved library
    /// symbol's own Datasheet property, when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub datasheet: Option<String>,
    #[serde(default)]
    pub pins: Vec<Pin>,
    /// Physical body size (width, height) in nm, as the distributor
    /// reports it for this exact MPN -- not the package name's nominal
    /// size. Set when the part is sourced; it is the only thing that
    /// lets a gate check the land pattern against the part rather than
    /// against a string. See `source_footprint_body_mismatch`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(alias = "body_um", deserialize_with = "crate::units::de")]
    pub body_nm: Option<(ir::Nm, ir::Nm)>,
    /// Cable comes in from outside: the part must sit on a board edge
    /// (`placement_edge_connector`). Unset = decided from the value/mpn
    /// (USB, jack, terminal block, receptacle…); a bare `J` header is
    /// *not* an edge part by itself — in real boards most `J` headers are
    /// interior (programming, jumpers), so say `edge: true` for the ones
    /// a cable plugs into.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edge: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pin {
    pub number: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub kind: PinKind,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PinKind {
    Power,
    Ground,
    #[default]
    Signal,
    Passive,
    Nc,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Net {
    pub name: String,
    /// Pin refs as "U1.3".
    #[serde(default)]
    pub pins: Vec<String>,
}

/// What a footprint takes from its symbol when KiCad updates the board from the schematic (`BOARD_NETLIST_UPDATER::updateFootprintParameters`,
/// `updateComponentPadConnections`), as the schematic written beside the board gives it to kicad-cli's netlist.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SymbolLink {
    /// `FOOTPRINT::GetPath`: the uuids of the sheets from the root down (the root's own left out, `SCH_SHEET_PATH::Path` with the virtual root) and the
    /// symbol's, `/<sheet>/<symbol>`; `/<symbol>` for a symbol on the root.
    pub path: String,
    /// `FOOTPRINT::GetSheetname`: the sheet's human-readable path (`SCH_SHEET_PATH::PathHumanReadable`), `/` for the root, `/LED channels/` below it.
    pub sheetname: String,
    /// `FOOTPRINT::GetSheetfile`: the file of the sheet's screen; empty for the root sheet, whose file is named after the board.
    pub sheetfile: String,
    /// The symbol's fields but the Reference, the Value and the Footprint (`compFields`), by name, in its order: Datasheet, Description, the
    /// simulation fields, the user's.
    pub fields: Vec<(String, String)>,
    /// Pad number -> (`pinfunction`, `pintype`) as the netlist gives them (`NETLIST_EXPORTER_XML::makeListOfNets`): the pin's shown name and its
    /// number (`PA0_3`; empty for a pin with no name), and its electrical type (`+no_connect` for a pin on a no-connect flag).
    pub pins: BTreeMap<String, (String, String)>,
    /// Pad number -> the reference with the unit the pin is drawn on, for a symbol of several units (`SCH_SYMBOL::GetRef( &path, true )`: `U1A`), which
    /// KiCad's default name of a named pin's net has (`unconnected-(U1A-NC-Pad5)`). Empty for a symbol of one unit.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub units: BTreeMap<String, String>,
    /// The component's classes as the netlist gives them (`NETLIST_EXPORTER_XML::getComponentClassNamesForAllSymbolUnits`: the `Component Class` fields of
    /// every unit of the symbol, those of the directive labels on the rule areas around each unit and around the sheets it is under; sorted, each once), which
    /// Update PCB from Schematic makes the footprint's static class (`BOARD_NETLIST_UPDATER::updateComponentClass`). `Some` for a link the schematic gives
    /// (empty when it gives no class: the footprint then has none, whatever its file said); `None` for one that says nothing of classes (an imported netlist's
    /// record, whose classes are the footprint's `FootprintExtra::component_classes`). [`component_classes::static_classes`] reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub component_classes: Option<Vec<String>>,
    /// Pad number -> the name the symbol draws the pin with (`SCH_PIN::GetShownName`; empty for none): the library pin's when the symbol is cached whole
    /// ([`ConstraintModel::drawn_pin_names`]), which KiCad's default net names have (`unconnected-(J1-Pin_4-Pad4)`). Empty for a link that says nothing of
    /// them (an imported netlist's record): the part's pin names then stand.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub pin_names: BTreeMap<String, String>,
}

impl SymbolLink {
    /// The shown name of the pin `number` (`None` for none): the one the link records, else `part_name`, the part's.
    pub fn shown_pin_name<'a>(link: Option<&'a SymbolLink>, number: &str, part_name: Option<&'a str>) -> Option<&'a str> {
        match link.and_then(|l| l.pin_names.get(number)) {
            Some(name) => Some(name.as_str()).filter(|n| !n.is_empty()),
            None => part_name.filter(|n| !n.is_empty()),
        }
    }
}

/// The atomic unit for both schematic and PCB.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cluster {
    pub anchor: String,
    #[serde(default)]
    pub members: Vec<String>,
    #[serde(default)]
    pub orientation: Orientation,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Orientation {
    #[default]
    Up,
    Down,
    Left,
    Right,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PlacementRule {
    /// Two parts must end up within `max_mm` of each other, measured
    /// courtyard gap to courtyard gap.
    Proximity {
        a: String,
        b: String,
        max_mm: f64,
        /// Why the rule exists, in the author's own words. Carried into
        /// the gate's failure detail, so a rule can be judged without
        /// reading whatever produced it. A rule proposed from circuit
        /// intuition rather than a datasheet says so here.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// Two parts must end up at least `min_mm` apart. The mirror of
    /// `Proximity`, and the reason it exists: heat, noise coupling and
    /// high-voltage clearance are all repulsive, and until this variant
    /// the intent could only ever ask for parts to be *closer*. Note that
    /// the Cypress placer cannot honour it -- proximity reaches Cypress as
    /// a synthetic weighted net, and a net can only pull -- so a design
    /// carrying separation rules is an anneal-placer design until that
    /// changes. The gate fails either way rather than ignoring the rule.
    Separation {
        a: String,
        b: String,
        min_mm: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    Keepout { zone: String, refs: Vec<String> },
    ThermalGroup { refs: Vec<String> },
    /// A named functional block: these parts belong together, and `name`
    /// is what the block is called -- the schematic sheet it is drawn on and
    /// the placement module it becomes. Without one a block is named after
    /// its part with the most pads.
    Module { name: String, refs: Vec<String> },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stackup {
    pub layers: Vec<StackupLayer>,
    /// `(copper_finish ..)`: "ENIG", "HASL", ... ; `None` = not specified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copper_finish: Option<String>,
    /// `(dielectric_constraints yes)`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub dielectric_constraints: bool,
    /// `(edge_connector yes|bevelled)`: 0 none, 1 yes, 2 bevelled.
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    pub edge_connector: u8,
    /// `(edge_plating yes)`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub edge_plating: bool,
}

fn is_zero_u8(v: &u8) -> bool {
    *v == 0
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StackupLayer {
    pub name: String,
    #[serde(default)]
    pub material: Option<String>,
    #[serde(default)]
    pub thickness_mm: Option<f64>,
    /// KiCad's stackup item type, as the file names it: `copper`, `core`, `prepreg`, `Top Silk Screen`,
    /// `Top Solder Paste`, `Top Solder Mask` and their bottom counterparts. `None` = a layer written before
    /// the stackup was editable: `copper` when the name is a copper layer, else not written to the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// `(epsilon_r ..)`, the dielectric constant of the material.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epsilon_r: Option<f64>,
    /// `(loss_tangent ..)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loss_tangent: Option<f64>,
    /// `(color "Green")`: the colour of a solder mask, a silkscreen or a dielectric (`BOARD_STACKUP_ITEM::IsColorEditable`), as KiCad names it
    /// (`Green`, `Red`, `Blue`, `Purple`, `Black`, `White`, `Yellow` for a mask or a silkscreen; `FR4 natural`, `PTFE natural`, `Polyimide`, `Phenolic natural`,
    /// `Aluminum` for a dielectric) or `#RRGGBB[AA]` for a user-defined one. `None` = not specified. The 3D viewer paints the board with it
    /// (`BOARD_ADAPTER::GetLayerColors`, "Use board stackup colors").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// `(thickness .. locked)` of the layer's first sublayer (`DIELECTRIC_PRMS::m_ThicknessLocked`): a dielectric whose thickness is fixed, for impedance control.
    /// "Adjust Dielectric Thickness" leaves it as it is. Only a dielectric writes and reads it (`parseBoardStackup`: `if( type == BS_ITEM_TYPE_DIELECTRIC )`).
    /// Additive: absent reads as unlocked.
    #[serde(default, skip_serializing_if = "is_false")]
    pub thickness_locked: bool,
    /// The sublayers of a dielectric after its first (`BOARD_STACKUP_ITEM::m_DielectricPrmsList[1..]`, each written after an `addsublayer` in the file): the layer's
    /// own `material`, `thickness_mm`, `thickness_locked`, `epsilon_r`, `loss_tangent` and `color` are sublayer 0, as `GetThickness()` is `GetThickness( 0 )`.
    /// Board Setup's "Add Dielectric Layer..." and "Remove Dielectric Layer..." add and remove them. Additive: absent reads as a layer of one sublayer.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sublayers: Vec<StackupSublayer>,
}

/// One sublayer of a dielectric after its first (`DIELECTRIC_PRMS`): what follows an `addsublayer` in the file (`BOARD_STACKUP::FormatBoardStackup`). `None` is "not
/// written": the reader leaves it out where the file has none, and the writer writes only what the layer's type has (`IsColorEditable`, `HasMaterialValue`, ..).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StackupSublayer {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub material: Option<String>,
    /// mm. `None` reads as 0 (`DIELECTRIC_PRMS`: `m_Thickness( 0 )`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thickness_mm: Option<f64>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub thickness_locked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epsilon_r: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loss_tangent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
}

impl StackupSublayer {
    /// `BOARD_STACKUP_ITEM::AddDielectricPrms`: a new `DIELECTRIC_PRMS` -- no material, colour or thickness (0), unlocked, epsilon R 1 and loss tangent 0
    /// (`DIELECTRIC_PRMS()`: `m_Thickness(0), m_ThicknessLocked( false ), m_EpsilonR( 1.0 ), m_LossTangent( 0.0 )`).
    pub fn added() -> StackupSublayer {
        StackupSublayer { material: None, thickness_mm: Some(0.0), thickness_locked: false, epsilon_r: Some(1.0), loss_tangent: Some(0.0), color: None }
    }
}

/// `BOARD_STACKUP_ITEM_TYPE`, as `PCB_IO_KICAD_SEXPR_PARSER::parseBoardStackup` gives it a stackup layer from the layer's name: a silkscreen, a mask or a paste layer
/// by its board layer, a copper layer, and a dielectric for a name that is no board layer ("dielectric 1").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StackupItemType {
    Copper,
    Dielectric,
    SolderPaste,
    SolderMask,
    Silkscreen,
}

/// `IsPrmSpecified`: a value that is not empty and not "Not specified".
pub fn stackup_prm_specified(value: Option<&str>) -> bool {
    value.is_some_and(|v| !v.is_empty() && !v.eq_ignore_ascii_case("Not specified"))
}

impl StackupLayer {
    /// See [`StackupItemType`]. The file names a silkscreen `F.SilkS` (older) or `F.Silkscreen` (`LSET::Name`).
    pub fn item_type(&self) -> StackupItemType {
        match self.name.as_str() {
            "F.SilkS" | "B.SilkS" | "F.Silkscreen" | "B.Silkscreen" => StackupItemType::Silkscreen,
            "F.Mask" | "B.Mask" => StackupItemType::SolderMask,
            "F.Paste" | "B.Paste" => StackupItemType::SolderPaste,
            n if crate::layers::is_copper_layer_name(n) => StackupItemType::Copper,
            _ => StackupItemType::Dielectric,
        }
    }

    /// `BOARD_STACKUP_ITEM::IsThicknessEditable`: copper, a dielectric and a solder mask.
    pub fn is_thickness_editable(&self) -> bool {
        matches!(self.item_type(), StackupItemType::Copper | StackupItemType::Dielectric | StackupItemType::SolderMask)
    }

    /// `IsMaterialEditable` (and `IsColorEditable`, the same three): a dielectric, a solder mask and a silkscreen.
    pub fn is_material_editable(&self) -> bool {
        matches!(self.item_type(), StackupItemType::Dielectric | StackupItemType::SolderMask | StackupItemType::Silkscreen)
    }

    /// `HasEpsilonRValue` (and `HasLossTangentValue`): a dielectric and a solder mask.
    pub fn has_epsilon_r_value(&self) -> bool {
        matches!(self.item_type(), StackupItemType::Dielectric | StackupItemType::SolderMask)
    }

    /// `GetSublayersCount()`: the layer's own and those of [`Self::sublayers`].
    pub fn sublayer_count(&self) -> usize {
        1 + self.sublayers.len()
    }

    /// Sublayer `i` (`DIELECTRIC_PRMS` of `m_DielectricPrmsList[i]`): 0 is the layer's own fields.
    pub fn sublayer(&self, i: usize) -> Option<StackupSublayer> {
        if i == 0 {
            return Some(StackupSublayer {
                material: self.material.clone(),
                thickness_mm: self.thickness_mm,
                thickness_locked: self.thickness_locked,
                epsilon_r: self.epsilon_r,
                loss_tangent: self.loss_tangent,
                color: self.color.clone(),
            });
        }
        self.sublayers.get(i - 1).cloned()
    }

    /// Every sublayer's thickness, mm, the first being the layer's own (`GetThickness( idx )` for `idx` in `0..GetSublayersCount()`); a sublayer that has none is 0.
    pub fn sublayer_thicknesses_mm(&self) -> impl Iterator<Item = f64> + '_ {
        std::iter::once(self.thickness_mm.unwrap_or(0.0)).chain(self.sublayers.iter().map(|s| s.thickness_mm.unwrap_or(0.0)))
    }

    /// The layer's thickness with its sublayers' (what `BuildBoardThicknessFromStackup` adds for it), mm; `None` for a layer that has none of its own and no sublayers.
    pub fn total_thickness_mm(&self) -> Option<f64> {
        if self.thickness_mm.is_none() && self.sublayers.is_empty() {
            return None;
        }
        Some(self.sublayer_thicknesses_mm().sum())
    }
}

/// A group of nets that route alike. Matched by glob over the net name.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetClass {
    pub name: String,
    /// Globs over net names: `["GND", "VBAT*", "3V3"]`. First class whose
    /// pattern matches a net owns it, so order the list most-specific first.
    pub nets: Vec<String>,
    /// Track width for this class. Absent = the board default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "crate::units::de")]
    pub track_width: Option<ir::Nm>,
    /// Clearance this class's copper keeps -- to itself and to every other
    /// class's copper alike, not only to its own nets. Absent = the board
    /// default. An "escape" class asking for less room than the rest of
    /// the board (a fine-pitch connector row a wider default clearance
    /// cannot thread) is the reason this is a class-level override rather
    /// than only a board-wide number: it narrows the gap where one net
    /// needs it narrowed, and leaves every other net at the board's own
    /// clearance. See `crates/freeroute/src/design.rs` for how this
    /// reaches the router's clearance matrix.
    ///
    /// DRC (`eda_drc`) resolves the clearance between two items as the
    /// *larger* of their two nets' resolved class clearance -- the same
    /// rule KiCad's own `DRC_ENGINE::EvalRules` netclass fast path uses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "crate::units::de")]
    pub clearance: Option<ir::Nm>,
    /// Via *copper* diameter for this class (KiCad `net_settings.classes[].
    /// via_diameter`). Absent = the board default (`BoardRules::
    /// via_diameter`). Additive field: every existing `NetClass` literal
    /// predates this and compiles unchanged as `None` (serde default too,
    /// for a `.kicad_pro`/older intent file with no such key).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "crate::units::de")]
    pub via_diameter: Option<ir::Nm>,
    /// Via drill diameter for this class. Absent = the board default
    /// (`BoardRules::via_drill`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "crate::units::de")]
    pub via_drill: Option<ir::Nm>,
    /// Microvia copper diameter for this class. This workspace's router and
    /// DRC don't model microvias as a distinct item (see `crates/drc`'s own
    /// fidelity notes), so this is carried for round-tripping a `.kicad_pro`
    /// faithfully but not yet read by any constraint resolution here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "crate::units::de")]
    pub microvia_diameter: Option<ir::Nm>,
    /// Microvia drill diameter for this class (see `microvia_diameter`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "crate::units::de")]
    pub microvia_drill: Option<ir::Nm>,
    /// Differential-pair trace width for this class. Not yet read by any
    /// provider (this workspace has no diff-pair concept in routing/DRC
    /// yet -- `docs/parity/GAPS.md` #22), carried additively so a
    /// `.kicad_pro` import doesn't silently drop it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "crate::units::de")]
    pub diff_pair_width: Option<ir::Nm>,
    /// Differential-pair gap for this class (see `diff_pair_width`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "crate::units::de")]
    pub diff_pair_gap: Option<ir::Nm>,
    /// Differential-pair via gap for this class (see `diff_pair_width`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "crate::units::de")]
    pub diff_pair_via_gap: Option<ir::Nm>,
    /// Routed before lower numbers. Power belongs first: it needs copper,
    /// it sets the return paths, and it is the hardest thing to squeeze in
    /// once signal nets have taken the channels. Default 0; signals sit at
    /// 0 and power is given a higher number in the intent.
    #[serde(default)]
    pub priority: i32,
}

/// `NET_SETTINGS::GetEffectiveNetClass`' answer for a net: the classes whose settings it has, highest priority first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveClass {
    /// The class names joined by a comma, as `NETCLASS::GetName()` names a composite class; one name when the net is in one class alone.
    pub name: String,
    pub constituents: Vec<String>,
}

impl EffectiveClass {
    /// Whether the net is in more than one class (a composite class in KiCad's words).
    pub fn is_composite(&self) -> bool {
        self.constituents.len() > 1
    }
}

impl NetClass {
    /// Whether `net` belongs to this class: one of its patterns matches the whole name, read as a wildcard pattern (`*` any run of characters, `?` any one character: the way
    /// power nets are actually named, `VBAT_RAW`, `VBAT_FUSED`) or as a regular expression (`USB_D[PM]`), as KiCad reads a net class pattern
    /// (`EDA_COMBINED_MATCHER( pattern, CTX_NETCLASS )`, [`net_pattern::pattern_matches`]).
    pub fn matches(&self, net: &str) -> bool {
        self.nets.iter().any(|pat| net_pattern::pattern_matches(pat, net))
    }
}


#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImpedanceTarget {
    /// Glob over net names, e.g. "USB_D*".
    pub net_pattern: String,
    pub ohms: f64,
    #[serde(default)]
    pub tolerance_pct: Option<f64>,
}

// ---------------------------------------------------------------- check shape
/// Every checker — schema, ERC, metrics, critic — returns this one shape.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckResult {
    pub check: String,
    pub status: CheckStatus,
    #[serde(default)]
    pub location: Option<String>,
    #[serde(default)]
    pub hint: Option<String>,
    /// Machine-readable failure detail (what blocks, where, which knob
    /// would change it). Absent for passes and for checks that have not
    /// been upgraded yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Pass,
    Fail,
    Warn,
    /// A finding a human has reviewed and waived -- KiCad's own ERC/DRC
    /// "Exclude" action: the violation still shows up in the report (its
    /// `hint` and `location` are untouched) so the review isn't silently
    /// lost, but it counts as neither a failure nor a warning. See
    /// `ErcExclusion` -- the studio applies the schematic's exclusions to
    /// kicad-cli's ERC report.
    Excluded,
}

impl CheckResult {
    pub fn fail(check: &str, location: impl Into<String>, hint: impl Into<String>) -> Self {
        Self { check: check.into(), status: CheckStatus::Fail,
               location: Some(location.into()), hint: Some(hint.into()), detail: None }
    }
    pub fn pass(check: &str) -> Self {
        Self { check: check.into(), status: CheckStatus::Pass, location: None, hint: None, detail: None }
    }
    pub fn with_detail(mut self, detail: serde_json::Value) -> Self {
        self.detail = Some(detail);
        self
    }
}

impl ConstraintModel {
    pub fn part(&self, reference: &str) -> Option<&Part> {
        self.parts.iter().find(|p| p.reference == reference)
    }
    /// Resolve the physical footprint for a part: explicit model
    /// definitions first (by `Part::footprint` name, then by `package`),
    /// then the built-in library. `None` means the part is not physically
    /// realisable and every physical stage must fail on it.
    pub fn footprint_of(&self, part: &Part) -> Option<Footprint> {
        if let Some(own) = self.instance_footprints.get(&part.reference) {
            return Some(own.clone());
        }
        self.library_footprint_of(part)
    }
    /// [`ConstraintModel::footprint_of`] without the instance's own edits: the footprint as the library (or the intent) defines it.
    pub fn library_footprint_of(&self, part: &Part) -> Option<Footprint> {
        for key in [part.footprint.as_deref(), part.package.as_deref()].into_iter().flatten() {
            if let Some(fp) = self.footprints.iter().find(|f| f.name == key) {
                return Some(fp.clone());
            }
            let norm = footprint::normalize_name(key);
            if let Some(fp) = self.footprints.iter().find(|f| footprint::normalize_name(&f.name) == norm) {
                return Some(fp.clone());
            }
        }
        if let Some(installed) = self.installed_footprints.get(&part.reference) {
            return Some(installed.clone());
        }
        for key in [part.footprint.as_deref(), part.package.as_deref()].into_iter().flatten() {
            if let Some(mut fp) = footprint::builtin(key) {
                fp.model = footprint::kicad_footprint_for(&footprint::normalize_name(key), &part.reference, part.value.as_deref()).map(|f| f.model_path());
                if let Some(art) = self.installed_art.get(&part.reference) {
                    fp.art = art.clone();
                }
                return Some(fp);
            }
        }
        None
    }
    /// Resolve a `lib_id` (`"Device:R"`, `"power:GND"`, ...) to its
    /// `LibSymbol`: an explicit entry in `self.symbols` first (however it
    /// got there -- the real-library loader or a hand-written intent),
    /// then [`symbol::builtin`]. `None` means "no real or built-in
    /// definition" -- the exporter's cue to synthesize a generic box from
    /// the part's own pins, exactly as it always has.
    pub fn symbol_of(&self, lib_id: &str) -> Option<LibSymbol> {
        if let Some(s) = self.symbols.iter().find(|s| s.lib_id == lib_id) {
            return Some(s.clone());
        }
        symbol::builtin(lib_id)
    }
    /// [`Self::symbol_of`] for a placed symbol's `lib_id`. A synthetic id (`eda:<reference>`, the box drawn for a part with no symbol) resolves to
    /// nothing -- except an entry the model holds under that very id: the project's symbol library is called `eda` too (New Symbol's `eda:Untitled`),
    /// and a published entry of it is a real symbol (UI-LEFT-2 YY8's click-through: a symbol made in the Symbol Editor and placed had no pins on the sheet).
    pub fn placed_symbol_of(&self, lib_id: &str) -> Option<LibSymbol> {
        if lib_id.is_empty() {
            return None;
        }
        if symbol::is_synthetic_lib_id(lib_id) {
            return self.symbols.iter().find(|s| s.lib_id == lib_id).cloned();
        }
        self.symbol_of(lib_id)
    }
    /// The library id a derivation draws `part` with: what [`resolve_lib_id`] names, unless that is a library symbol the model holds that
    /// does not take all of the part's pins (an `nc` pin the library's symbol has no pin for): drawing it under the library's name would be a
    /// box of our own passing for the library's, so the part gets a generated symbol.
    pub fn lib_id_of(&self, part: &Part) -> String {
        self.fitting_lib_id(part, resolve_lib_id(part))
    }
    /// `lib_id` as it is, or the generated symbol's id when `lib_id` is a library symbol the model holds that does not take all of
    /// `part`'s pins.
    pub fn fitting_lib_id(&self, part: &Part, lib_id: String) -> String {
        if !lib_id.is_empty() && !symbol::is_synthetic_lib_id(&lib_id) {
            if let Some(sym) = self.symbol_of(&lib_id) {
                if !part.pins.iter().all(|p| sym.pin_by_number(&p.number).is_some()) {
                    return format!("{}{}", gensym::GENERATED_PREFIX, part.reference);
                }
            }
        }
        lib_id
    }
    /// [`Self::symbol_of`], but `None` outright for an empty or synthetic
    /// (`"eda:..."`) lib_id, without even trying `self.symbols`/`builtin` --
    /// and `None` too when the symbol that *did* resolve doesn't actually
    /// speak for `part`'s own pins. The common "does this instance have a
    /// real symbol to place real geometry from" question
    /// `eda_engine::geometry`'s real-symbol-aware
    /// `node_size`/`build_ports`/`nc_pin_local_points`, the ERC port, and
    /// the `.kicad_sch` writer all ask before falling back to the
    /// synthetic box.
    ///
    /// `resolve_lib_id` matches a connector-shaped part to
    /// `Connector_Generic:Conn_01x<N>` by pin *count* alone, whose pins are
    /// numbered "1".."N" sequentially -- fine for a part whose own pins are
    /// numbered the same way (`examples/nc_pins.yaml`'s J1), but a real-world
    /// connector's own pad names rarely are
    /// (`examples/ladder/l1_usb_mcu.yaml`'s J1, a USB-C receptacle, numbers
    /// its pins `"A1".."B12"`/`"SH"`). Using that symbol's geometry anyway
    /// would silently drop every pin `build_ports_from_real_symbol` can't
    /// find by number -- not just mis-drawing the part, but crashing the
    /// layout engine the first time it tries to wire one of those "missing"
    /// pins (`"NC pin cannot be wired"`), since nothing downstream expects a
    /// non-`Nc` pin to come back with no port. Requiring every one of
    /// `part`'s own pins (`Nc`-kind ones too, so a part's full pin count is
    /// always drawn) to resolve by number -- or none of them to, falling
    /// back to the honest synthetic box exactly as if nothing had resolved
    /// -- keeps that guarantee without each of this method's many call
    /// sites having to re-derive it.
    pub fn real_symbol_of(&self, lib_id: &str, part: &Part) -> Option<LibSymbol> {
        if lib_id.is_empty() {
            return None;
        }
        // a generated symbol is made from the part (`gensym`), unless the Symbol Editor has published one of its own under the same id
        if gensym::is_generated_lib_id(lib_id) {
            if let Some(s) = self.symbols.iter().find(|s| s.lib_id == lib_id) {
                if part.pins.iter().all(|p| s.pin_by_number(&p.number).is_some()) {
                    return Some(s.clone());
                }
            }
            return Some(gensym::generate(part, lib_id));
        }
        // a synthetic id is the generic box, unless it names a published entry of the project library (`placed_symbol_of`)
        let sym = self.placed_symbol_of(lib_id)?;
        if part.pins.iter().all(|p| sym.pin_by_number(&p.number).is_some()) { Some(sym) } else { None }
    }
    /// [`Self::real_symbol_of`], as a placed symbol in body `style` draws it (`SCH_SYMBOL::GetBodyStyle`): style 2 of a library symbol that has an alternate
    /// body is that body's graphics and pins ([`LibSymbol::in_style`]); any other style is the symbol itself.
    pub fn real_symbol_in_style(&self, lib_id: &str, part: &Part, style: u32) -> Option<LibSymbol> {
        let sym = self.real_symbol_of(lib_id, part)?;
        Some(if style > 1 && sym.has_alternate_body() { sym.in_style(style).into_owned() } else { sym })
    }

    /// The library symbol a placed symbol of `lib_id` drawing `part` is cached as, whole ([`Self::library_symbols`]): when the model has it and the part is
    /// drawn with it ([`Self::real_symbol_of`]). The schematic writer embeds it as it is, so its pins' names are the names the sheet shows.
    pub fn cached_whole(&self, lib_id: &str, part: &Part) -> Option<LibSymbol> {
        self.library_symbols.contains_key(lib_id).then(|| self.real_symbol_of(lib_id, part)).flatten()
    }

    /// The name each of `part`'s pins shows on a placed symbol of `lib_id` (`SCH_PIN::GetShownName`), `None` for none: the library pin's when the symbol is
    /// cached whole ([`Self::cached_whole`]: KiCad's pins are the library's), else the part's own, which the writer draws the symbol with.
    pub fn drawn_pin_names(&self, lib_id: &str, part: &Part) -> Vec<Option<String>> {
        let whole = self.cached_whole(lib_id, part);
        part.pins
            .iter()
            .enumerate()
            .map(|(i, pin)| {
                let name = match &whole {
                    Some(lib) => {
                        let nth = part.pins[..i].iter().filter(|p| p.number == pin.number).count();
                        lib.nth_pin_by_number(&pin.number, nth).map(|p| p.name.clone())
                    }
                    None => pin.name.clone(),
                };
                name.filter(|n| !n.is_empty())
            })
            .collect()
    }

    /// [`Self::real_symbol_of`] for the placed symbol `sym` of `sch`: in the body style it is drawn in.
    pub fn real_symbol_of_instance(&self, sch: &ir::SchematicSection, sym: &ir::SymbolInstance, part: &Part) -> Option<LibSymbol> {
        self.real_symbol_in_style(&sym.lib_id, part, sch.body_style_of(sym))
    }

    /// Simple glob match ('*' wildcard) over net names.
    pub fn nets_matching(&self, pattern: &str) -> Vec<&Net> {
        self.nets.iter().filter(|n| glob_match(pattern, &n.name)).collect()
    }
}

pub fn glob_match(pattern: &str, s: &str) -> bool {
    // '*' matches any run (incl. empty) and '?' any one character -- the wildcards
    // `EDA_PATTERN_MATCH_WILDCARD_ANCHORED` reads in a net class pattern; everything else literal.
    fn rec(p: &[char], s: &[char]) -> bool {
        match (p.first(), s.first()) {
            (None, None) => true,
            (Some('*'), _) => rec(&p[1..], s) || (!s.is_empty() && rec(p, &s[1..])),
            (Some('?'), Some(_)) => rec(&p[1..], &s[1..]),
            (Some(a), Some(b)) if a == b => rec(&p[1..], &s[1..]),
            _ => false,
        }
    }
    let (p, s): (Vec<char>, Vec<char>) = (pattern.chars().collect(), s.chars().collect());
    rec(&p, &s)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn glob() {
        assert!(glob_match("SPI_*", "SPI_MOSI"));
        assert!(glob_match("VBUS", "VBUS"));
        assert!(!glob_match("SPI_*", "I2C_SCL"));
        assert!(glob_match("*", "anything"));
    }
    #[test]
    fn roundtrip() {
        let m = ConstraintModel::default();
        let j = serde_json::to_string(&m).unwrap();
        let _: ConstraintModel = serde_json::from_str(&j).unwrap();
    }

    #[test]
    fn net_class_clearance_overrides_the_board_default_only_for_its_own_nets() {
        let mut rules = BoardRules { clearance: Nm::new(200_000), ..BoardRules::default() };
        rules.net_classes.push(NetClass { name: "cc_escape".into(), nets: vec!["CC1".into(), "CC2".into()], track_width: Some(Nm::new(150_000)), clearance: Some(Nm::new(150_000)), via_diameter: None, via_drill: None, microvia_diameter: None, microvia_drill: None, diff_pair_width: None, diff_pair_gap: None, diff_pair_via_gap: None, priority: 0 });
        assert_eq!(rules.clearance_of("CC1"), Nm::new(150_000));
        assert_eq!(rules.clearance_of("CC2"), Nm::new(150_000));
        assert_eq!(rules.clearance_of("GND"), Nm::new(200_000), "a net outside the class keeps the board default");
        assert!(rules.validate().is_empty(), "{:?}", rules.validate());
    }

    fn class_with(name: &str, nets: &[&str], clearance: Option<ir::Nm>, track: Option<ir::Nm>) -> NetClass {
        NetClass { name: name.into(), nets: nets.iter().map(|s| s.to_string()).collect(), track_width: track, clearance, via_diameter: None, via_drill: None, microvia_diameter: None, microvia_drill: None, diff_pair_width: None, diff_pair_gap: None, diff_pair_via_gap: None, priority: 0 }
    }

    /// `NET_SETTINGS::GetEffectiveNetClass`: a net several classes match has the settings of all of them, each from the class that takes precedence of those that set it; the Default
    /// class gives the rest and joins the name. Patterns are wildcard patterns or regular expressions.
    #[test]
    fn a_net_in_several_classes_has_the_settings_of_all_of_them_by_precedence() {
        let mut rules = BoardRules { clearance: Nm::new(200_000), track_width: Nm::new(250_000), via_diameter: Nm::new(600_000), via_drill: Nm::new(300_000), ..BoardRules::default() };
        rules.net_classes = vec![
            class_with("power", &["VBUS", "V[0-9]+"], Some(Nm::new(400_000)), None),
            class_with("fast", &["USB_*", "VBUS"], Some(Nm::new(100_000)), Some(Nm::new(500_000))),
            class_with("misc", &["MISO"], Some(Nm::new(300_000)), Some(Nm::new(150_000))),
        ];
        // VBUS is in power (first, so it takes precedence) and fast
        assert_eq!(rules.matching_classes("VBUS").iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["power", "fast"]);
        assert_eq!(rules.class_of("VBUS").unwrap().name, "power", "the class it is listed under is the one that takes precedence");
        assert_eq!((rules.clearance_of("VBUS"), rules.width_of("VBUS")), (Nm::new(400_000), Nm::new(500_000)), "the clearance of power, which sets it first; the track width of fast, since power sets none");
        assert_eq!(rules.via_diameter_of("VBUS"), Nm::new(600_000), "nobody sets it: the Default class's");
        // a regex pattern
        assert_eq!(rules.class_of("V12").unwrap().name, "power");
        assert_eq!(rules.clearance_of("V12"), Nm::new(400_000));
        // one class alone
        assert_eq!((rules.clearance_of("MISO"), rules.width_of("MISO")), (Nm::new(300_000), Nm::new(150_000)));
        assert_eq!(rules.matching_classes("MISO").len(), 1);
        // none: the Default class
        assert_eq!((rules.clearance_of("GND"), rules.width_of("GND")), (Nm::new(200_000), Nm::new(250_000)));
        assert!(rules.matching_classes("GND").is_empty() && rules.class_of("GND").is_none());
        // the names KiCad gives them
        assert_eq!(rules.effective_class("VBUS").name, "power,fast,Default");
        assert_eq!(rules.effective_class("MISO").name, "misc,Default", "a class that sets only some of the settings is joined by Default, as in KiCad");
        assert_eq!(rules.effective_class("GND").name, "Default");
        assert!(rules.effective_class("VBUS").is_composite() && !rules.effective_class("GND").is_composite());
        // a class that sets everything stands alone
        let mut full = class_with("full", &["FULL"], Some(Nm::new(1000)), Some(Nm::new(2000)));
        full.via_diameter = Some(Nm::new(3000));
        full.via_drill = Some(Nm::new(1000));
        full.microvia_diameter = Some(Nm::new(2000));
        full.microvia_drill = Some(Nm::new(1000));
        full.diff_pair_width = Some(Nm::new(2000));
        full.diff_pair_gap = Some(Nm::new(2000));
        rules.net_classes.push(full);
        assert_eq!(rules.effective_class("FULL").name, "full");
        assert!(!rules.effective_class("FULL").is_composite());
    }

    /// The Default class's own differential-pair sizes are the fallback of a net no class sets them for (`addMissingDefaults`), ahead of the router's own.
    #[test]
    fn the_default_class_gives_a_net_the_settings_no_class_of_its_own_gives() {
        let mut rules = BoardRules::default();
        rules.default_class = Some(NetClass { diff_pair_width: Some(Nm::new(200_000)), diff_pair_gap: Some(Nm::new(220_000)), ..class_with("Default", &[], None, None) });
        assert_eq!((rules.diff_pair_width_of("ANY"), rules.diff_pair_gap_of("ANY"), rules.diff_pair_via_gap_of("ANY")), (Nm::new(200_000), Nm::new(220_000), Nm::new(220_000)));
        rules.net_classes.push(NetClass { diff_pair_gap: Some(Nm::new(150_000)), ..class_with("tight", &["T*"], None, None) });
        assert_eq!((rules.diff_pair_width_of("T1"), rules.diff_pair_gap_of("T1")), (Nm::new(200_000), Nm::new(150_000)), "the gap from the class, the width from Default");
        assert_eq!(BoardRules::default().diff_pair_width_of("X"), Nm::new(200_000), "with no Default class either: what KiCad's Default class has");
    }

    #[test]
    fn diff_pair_resolvers_fall_back_to_kicads_default_class() {
        let rules = BoardRules::default();
        // No net class at all -- what KiCad's Default class always has
        // (`NETCLASS::NETCLASS( .., aInitWithDefaults )`): 0.2 mm width,
        // 0.25 mm gap, 0.25 mm via gap.
        assert_eq!(rules.diff_pair_width_of("USB_DP"), Nm::new(200_000));
        assert_eq!(rules.diff_pair_gap_of("USB_DP"), Nm::new(250_000));
        assert_eq!(rules.diff_pair_via_gap_of("USB_DP"), Nm::new(250_000));
    }

    #[test]
    fn a_net_classs_own_diff_pair_fields_override_the_defaults() {
        let mut rules = BoardRules::default();
        rules.net_classes.push(NetClass { name: "usb".into(), nets: vec!["USB_*".into()], track_width: None, clearance: None, via_diameter: None, via_drill: None, microvia_diameter: None, microvia_drill: None, diff_pair_width: Some(Nm::new(200_000)), diff_pair_gap: Some(Nm::new(150_000)), diff_pair_via_gap: Some(Nm::new(300_000)), priority: 0 });
        assert_eq!(rules.diff_pair_width_of("USB_DP"), Nm::new(200_000));
        assert_eq!(rules.diff_pair_gap_of("USB_DP"), Nm::new(150_000));
        assert_eq!(rules.diff_pair_via_gap_of("USB_DP"), Nm::new(300_000));
        // A net outside the class keeps the upstream defaults, same as
        // every other per-class resolver.
        assert_eq!(rules.diff_pair_width_of("GND"), Nm::new(200_000));
    }

    #[test]
    fn diff_pair_via_gap_falls_back_to_the_classs_own_trace_gap_not_the_default_literal() {
        let mut rules = BoardRules::default();
        rules.net_classes.push(NetClass { name: "usb".into(), nets: vec!["USB_*".into()], track_width: None, clearance: None, via_diameter: None, via_drill: None, microvia_diameter: None, microvia_drill: None, diff_pair_width: None, diff_pair_gap: Some(Nm::new(150_000)), diff_pair_via_gap: None, priority: 0 });
        assert_eq!(rules.diff_pair_via_gap_of("USB_DP"), Nm::new(150_000), "SIZES_SETTINGS::DiffPairViaGap()'s own \"same as trace gap\" default");
    }

    #[test]
    fn a_negative_net_class_clearance_fails_validation() {
        let mut rules = BoardRules::default();
        rules.net_classes.push(NetClass { name: "bad".into(), nets: vec!["X".into()], track_width: None, clearance: Some(Nm::new(-1)), via_diameter: None, via_drill: None, microvia_diameter: None, microvia_drill: None, diff_pair_width: None, diff_pair_gap: None, diff_pair_via_gap: None, priority: 0 });
        let fails = rules.validate();
        assert!(fails.iter().any(|c| c.location.as_deref() == Some("board.net_classes")), "{fails:?}");
    }
}
